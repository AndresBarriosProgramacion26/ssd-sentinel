//! Zero-dependency Prometheus v0.0.4 `/metrics` and `/healthz` loopback HTTP exporter
//! (`--cli exporter`) serving drive health, temperature, wear counters, and build metadata.

use crate::{
    cli::{self, CliCommon},
    core::Core,
    monitor,
};
mod config;
mod metrics;

pub use config::{parse_exporter_config, ExporterConfig, ExporterSnapshot};
pub use metrics::{escape_label_value, render_prometheus_metrics};
#[cfg(test)]
use serde_json::{json, Value};
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc, RwLock,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

fn unix_now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

const MAX_HTTP_HEADER_BYTES: usize = 16 * 1024;

fn handle_http_connection(mut stream: TcpStream, snapshot: &Arc<RwLock<ExporterSnapshot>>) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));

    let mut request_line = String::new();
    let mut header_too_large = false;
    {
        let mut reader = BufReader::new((&stream).take((MAX_HTTP_HEADER_BYTES + 1) as u64));
        let Ok(first_n) = reader.read_line(&mut request_line) else {
            return;
        };
        if first_n == 0 {
            return;
        }
        let mut total_hdr_bytes = first_n;
        if total_hdr_bytes > MAX_HTTP_HEADER_BYTES {
            header_too_large = true;
        } else {
            loop {
                let mut line = String::new();
                match reader.read_line(&mut line) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        total_hdr_bytes = total_hdr_bytes.saturating_add(n);
                        if total_hdr_bytes > MAX_HTTP_HEADER_BYTES {
                            header_too_large = true;
                            break;
                        }
                        if line == "\r\n" || line == "\n" {
                            break;
                        }
                    }
                }
            }
        }
    }

    if header_too_large {
        let _ = write_http_response(
            &mut stream,
            "431 Request Header Fields Too Large",
            "text/plain; charset=utf-8",
            b"request header fields too large\n",
            false,
        );
        // Closing a socket with unread request data can reset the connection on
        // Windows before the peer receives the 431. Finish sending first, then
        // discard only already buffered bytes, without waiting for more input.
        let _ = stream.shutdown(std::net::Shutdown::Write);
        if stream.set_nonblocking(true).is_ok() {
            let _ = std::io::copy(
                &mut stream.take(MAX_HTTP_HEADER_BYTES as u64),
                &mut std::io::sink(),
            );
        }
        return;
    }

    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let raw_target = parts.next().unwrap_or("");
    let path = raw_target.split(['?', '#']).next().unwrap_or("/");

    if method.is_empty() || raw_target.is_empty() {
        let _ = write_http_response(
            &mut stream,
            "400 Bad Request",
            "text/plain; charset=utf-8",
            b"bad request\n",
            false,
        );
        return;
    }
    if !matches!(method, "GET" | "HEAD") {
        let _ = write_http_response(
            &mut stream,
            "405 Method Not Allowed",
            "text/plain; charset=utf-8",
            b"method not allowed\n",
            false,
        );
        return;
    }

    let head_only = method == "HEAD";
    let snap = match snapshot.read() {
        Ok(guard) => guard.clone(),
        Err(poisoned) => poisoned.into_inner().clone(),
    };

    match path {
        "/metrics" => {
            let _ = write_http_response(
                &mut stream,
                "200 OK",
                "text/plain; version=0.0.4; charset=utf-8",
                snap.metrics_text.as_bytes(),
                head_only,
            );
        }
        "/healthz" => {
            let _ = write_http_response(
                &mut stream,
                "200 OK",
                "application/json; charset=utf-8",
                snap.healthz_json.as_bytes(),
                head_only,
            );
        }
        "/" => {
            let body = "<html><body><h1>SSD Sentinel Exporter</h1><ul><li><a href=\"/metrics\">/metrics</a></li><li><a href=\"/healthz\">/healthz</a></li></ul></body></html>\n";
            let _ = write_http_response(
                &mut stream,
                "200 OK",
                "text/html; charset=utf-8",
                body.as_bytes(),
                head_only,
            );
        }
        _ => {
            let _ = write_http_response(
                &mut stream,
                "404 Not Found",
                "text/plain; charset=utf-8",
                b"not found\n",
                head_only,
            );
        }
    }
}

fn write_http_response(
    stream: &mut TcpStream,
    status: &str,
    content_type: &str,
    body: &[u8],
    head_only: bool,
) -> std::io::Result<()> {
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes())?;
    if !head_only && !body.is_empty() {
        stream.write_all(body)?;
    }
    stream.flush()
}

const MAX_CONCURRENT_CONNECTIONS: usize = 32;

struct ConnectionPermit {
    active: Arc<AtomicUsize>,
}

impl ConnectionPermit {
    fn try_acquire(active: &Arc<AtomicUsize>, max: usize) -> Option<Self> {
        let mut cur = active.load(Ordering::Acquire);
        loop {
            if cur >= max {
                return None;
            }
            match active.compare_exchange_weak(cur, cur + 1, Ordering::AcqRel, Ordering::Acquire) {
                Ok(_) => {
                    return Some(Self {
                        active: Arc::clone(active),
                    });
                }
                Err(next) => cur = next,
            }
        }
    }
}

impl Drop for ConnectionPermit {
    fn drop(&mut self) {
        self.active.fetch_sub(1, Ordering::AcqRel);
    }
}

pub struct ExporterServer {
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    refresh_handle: Option<JoinHandle<()>>,
    accept_handle: Option<JoinHandle<()>>,
}

impl ExporterServer {
    pub fn start(
        core: Arc<Core>,
        cfg: ExporterConfig,
        stop: Arc<AtomicBool>,
    ) -> Result<Self, String> {
        let initial_t0 = Instant::now();
        let initial_state = core.state();
        let initial_snap = render_prometheus_metrics(
            &initial_state,
            cfg.warn_temp,
            cfg.crit_temp,
            cfg.min_health,
            initial_t0.elapsed().as_secs_f64(),
            unix_now_secs(),
        );
        let shared = Arc::new(RwLock::new(initial_snap));

        let listener = TcpListener::bind(cfg.bind)
            .map_err(|e| format!("Failed to bind exporter on {}: {e}", cfg.bind))?;
        listener
            .set_nonblocking(true)
            .map_err(|e| format!("Failed to configure nonblocking listener: {e}"))?;
        let bound_addr = listener
            .local_addr()
            .map_err(|e| format!("Failed to read bound socket address: {e}"))?;

        let refresh_stop = Arc::clone(&stop);
        let refresh_shared = Arc::clone(&shared);
        let refresh_core = Arc::clone(&core);
        let refresh_cfg = cfg.clone();
        let refresh_handle = thread::spawn(move || {
            while !refresh_stop.load(Ordering::Relaxed) {
                monitor::sleep_interruptible(
                    Duration::from_secs(refresh_cfg.interval_secs),
                    &refresh_stop,
                );
                if refresh_stop.load(Ordering::Relaxed) {
                    break;
                }
                let t0 = Instant::now();
                let _ = refresh_core.refresh_now();
                let state = refresh_core.state();
                let next_snap = render_prometheus_metrics(
                    &state,
                    refresh_cfg.warn_temp,
                    refresh_cfg.crit_temp,
                    refresh_cfg.min_health,
                    t0.elapsed().as_secs_f64(),
                    unix_now_secs(),
                );
                if let Ok(mut guard) = refresh_shared.write() {
                    *guard = next_snap;
                }
            }
        });

        let accept_stop = Arc::clone(&stop);
        let accept_shared = Arc::clone(&shared);
        let active_conns = Arc::new(AtomicUsize::new(0));
        let accept_handle = thread::spawn(move || {
            while !accept_stop.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut stream, _peer)) => {
                        let Some(permit) = ConnectionPermit::try_acquire(
                            &active_conns,
                            MAX_CONCURRENT_CONNECTIONS,
                        ) else {
                            let _ = write_http_response(
                                &mut stream,
                                "503 Service Unavailable",
                                "text/plain; charset=utf-8",
                                b"too many concurrent exporter connections\n",
                                false,
                            );
                            continue;
                        };
                        let snap_ref = Arc::clone(&accept_shared);
                        thread::spawn(move || {
                            let _permit = permit;
                            handle_http_connection(stream, &snap_ref);
                        });
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(50));
                    }
                    Err(_) => {
                        if accept_stop.load(Ordering::Relaxed) {
                            break;
                        }
                        thread::sleep(Duration::from_millis(50));
                    }
                }
            }
        });

        Ok(Self {
            addr: bound_addr,
            stop,
            refresh_handle: Some(refresh_handle),
            accept_handle: Some(accept_handle),
        })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.addr
    }

    pub fn shutdown(mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(h) = self.accept_handle.take() {
            let _ = h.join();
        }
        if let Some(h) = self.refresh_handle.take() {
            let _ = h.join();
        }
    }
}

pub fn run_exporter(common: &CliCommon, args: &[String]) -> i32 {
    let cfg = match parse_exporter_config(args) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("ERROR: {e}");
            return 2;
        }
    };

    let t0 = Instant::now();
    let (core, cleanup) = match cli::build_core(
        common.snapshot_dir.clone(),
        common.data_dir.clone(),
        common.smartctl.clone(),
        common.portable,
    ) {
        Ok(pair) => pair,
        Err(e) => {
            eprintln!("exporter init failed: {e}");
            return 1;
        }
    };

    if cfg.once {
        let state = core.state();
        let snap = render_prometheus_metrics(
            &state,
            cfg.warn_temp,
            cfg.crit_temp,
            cfg.min_health,
            t0.elapsed().as_secs_f64(),
            unix_now_secs(),
        );
        print!("{}", snap.metrics_text);
        core.shutdown();
        drop(core);
        drop(cleanup);
        return 0;
    }

    let global_stop = monitor::install_shutdown_handler();
    let stop = Arc::new(AtomicBool::new(false));
    let server = match ExporterServer::start(Arc::clone(&core), cfg.clone(), Arc::clone(&stop)) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("{e}");
            core.shutdown();
            drop(core);
            drop(cleanup);
            return 1;
        }
    };

    eprintln!(
        "SSD Sentinel Prometheus exporter listening on http://{}/metrics (interval={}s)",
        server.local_addr(),
        cfg.interval_secs
    );

    while !global_stop.load(Ordering::Relaxed) {
        thread::sleep(Duration::from_millis(150));
    }
    server.shutdown();
    core.shutdown();
    drop(core);
    drop(cleanup);
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::{Config, Core};
    use std::path::PathBuf;

    fn http_get(addr: SocketAddr, path: &str) -> (String, String) {
        let mut stream = TcpStream::connect(addr).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        write!(
            stream,
            "GET {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n"
        )
        .unwrap();
        stream.flush().unwrap();
        let mut raw = Vec::new();
        std::io::Read::read_to_end(&mut stream, &mut raw).unwrap();
        let text = String::from_utf8_lossy(&raw).into_owned();
        let (head, body) = text.split_once("\r\n\r\n").unwrap();
        (head.to_owned(), body.to_owned())
    }

    #[test]
    fn prometheus_label_escaping_handles_backslashes_quotes_and_newlines() {
        let escaped = escape_label_value("ACME \"Pro\" \\ Drive\nLine2\r\n");
        assert_eq!(escaped, "ACME \\\"Pro\\\" \\\\ Drive\\nLine2\\r\\n");
    }

    #[test]
    fn prometheus_rendering_escapes_labels_and_parses_string_byte_counters() {
        let state = json!({
            "stale": false,
            "disks": [{
                "id": "disk\\01",
                "device": "/dev/nvme0n1",
                "model": "Fast \"NVMe\"\nGen4",
                "type": "NVMe SSD",
                "read_incomplete": false,
                "health": { "status": "ok", "percent": 97 },
                "metrics": {
                    "temperature_c": 42,
                    "capacity_bytes": 1000204886016_u64,
                    "power_on_hours": 1234,
                    "power_cycles": 55,
                    "written_bytes": "512000000000",
                    "read_bytes": "256000000000",
                    "percentage_used": 3,
                    "media_errors": 0,
                    "unsafe_shutdowns": 2
                }
            }]
        });
        let snap = render_prometheus_metrics(&state, 55.0, 65.0, 50.0, 0.125, 1792553925);
        assert!(snap.metrics_text.contains("# HELP ssd_sentinel_up "));
        assert!(snap.metrics_text.contains("# TYPE ssd_sentinel_up gauge"));
        assert!(snap.metrics_text.contains("ssd_sentinel_up 1\n"));
        assert!(snap
            .metrics_text
            .contains("# TYPE ssd_sentinel_build_info gauge"));
        assert!(snap.metrics_text.contains(&format!(
            "ssd_sentinel_build_info{{version=\"{}\"}} 1\n",
            env!("CARGO_PKG_VERSION")
        )));
        assert!(snap.metrics_text.contains(
            r#"id="disk\\01",device="/dev/nvme0n1",model="Fast \"NVMe\"\nGen4",type="NVMe SSD""#
        ));
        assert!(snap
            .metrics_text
            .contains("ssd_sentinel_drive_written_bytes_total{"));
        assert!(snap.metrics_text.contains(" 512000000000\n"));
        assert!(snap
            .metrics_text
            .contains("ssd_sentinel_drive_temperature_celsius{"));
        assert!(snap.metrics_text.contains(" 42\n"));
    }

    #[test]
    fn exporter_http_server_serves_metrics_healthz_and_404_over_loopback() {
        let tmp = tempfile::tempdir().unwrap();
        let fixtures = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
        let core = Arc::new(
            Core::new(Config {
                smartctl: PathBuf::from("smartctl"),
                data_dir: tmp.path().to_path_buf(),
                snapshot_dir: Some(fixtures),
            })
            .unwrap(),
        );
        let _ = core.refresh_now();

        let cfg = ExporterConfig {
            bind: "127.0.0.1:0".parse().unwrap(),
            interval_secs: 60,
            warn_temp: 55.0,
            crit_temp: 65.0,
            min_health: 50.0,
            once: false,
        };
        let stop = Arc::new(AtomicBool::new(false));
        let server = ExporterServer::start(Arc::clone(&core), cfg, Arc::clone(&stop)).unwrap();
        let addr = server.local_addr();

        let (m_head, m_body) = http_get(addr, "/metrics");
        assert!(m_head.starts_with("HTTP/1.1 200 OK"));
        assert!(m_head.contains("text/plain; version=0.0.4"));
        assert!(m_body.contains("ssd_sentinel_up 1"));
        assert!(m_body.contains("ssd_sentinel_drives_total 3"));
        assert!(m_body.contains("ssd_sentinel_drive_temperature_celsius{"));

        let (h_head, h_body) = http_get(addr, "/healthz");
        assert!(h_head.starts_with("HTTP/1.1 200 OK"));
        let h_json: Value = serde_json::from_str(&h_body).unwrap();
        assert_eq!(h_json["status"], "ok");
        assert_eq!(h_json["drives"], 3);
        assert_eq!(h_json["stale"], false);

        let (nf_head, _) = http_get(addr, "/unknown");
        assert!(nf_head.starts_with("HTTP/1.1 404 Not Found"));

        let (frag_head, _) = http_get(addr, "/metrics#frag");
        assert!(frag_head.starts_with("HTTP/1.1 200 OK"));

        let mut oversized = TcpStream::connect(addr).unwrap();
        oversized
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let huge = format!(
            "GET /{} HTTP/1.1\r\nHost: {addr}\r\n\r\n",
            "a".repeat(20_000)
        );
        oversized.write_all(huge.as_bytes()).unwrap();
        oversized.shutdown(std::net::Shutdown::Write).unwrap();
        let mut raw_resp = Vec::new();
        oversized.read_to_end(&mut raw_resp).unwrap();
        let resp_text = String::from_utf8_lossy(&raw_resp);
        assert!(
            resp_text.starts_with("HTTP/1.1 431 Request Header Fields Too Large\r\n")
                && resp_text.ends_with("\r\n\r\nrequest header fields too large\n"),
            "unexpected response: {resp_text:?}"
        );

        server.shutdown();
        core.shutdown();
    }

    #[test]
    fn run_exporter_once_cli_and_invalid_flags_return_expected_exit_codes() {
        let fixtures = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
        let tmp_data = tempfile::tempdir().unwrap();
        let once_args: Vec<String> = [
            "exporter",
            &format!("--snapshot-dir={}", fixtures.to_string_lossy()),
            &format!("--data-dir={}", tmp_data.path().to_string_lossy()),
            "--once",
            "--interval",
            "15",
            "--bind",
            "127.0.0.1:9477",
        ]
        .iter()
        .map(|s| (*s).to_owned())
        .collect();
        assert_eq!(cli::run(&once_args), 0);

        for bad in [
            vec!["exporter", "--bind=not-an-ip"],
            vec!["exporter", "--interval=0"],
            vec!["exporter", "--warn-temp=60", "--crit-temp=50"],
        ] {
            let owned: Vec<String> = bad.iter().map(|s| (*s).to_owned()).collect();
            assert_eq!(cli::run(&owned), 2, "expected exit 2 for {bad:?}");
        }
    }

    #[test]
    fn connection_permit_caps_concurrency_and_decrements_on_drop() {
        let active = Arc::new(AtomicUsize::new(0));
        let p1 = ConnectionPermit::try_acquire(&active, 2).expect("first permit");
        let p2 = ConnectionPermit::try_acquire(&active, 2).expect("second permit");
        assert_eq!(active.load(Ordering::Acquire), 2);
        assert!(ConnectionPermit::try_acquire(&active, 2).is_none());
        drop(p1);
        assert_eq!(active.load(Ordering::Acquire), 1);
        let p3 = ConnectionPermit::try_acquire(&active, 2).expect("re-acquired after drop");
        drop((p2, p3));
        assert_eq!(active.load(Ordering::Acquire), 0);
    }
}
