//! Loopback HTTP/1.1 request handler (`/metrics`, `/healthz`, `/`) and bounded connection permit.

use super::ExporterSnapshot;
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpStream,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, RwLock,
    },
    time::Duration,
};

const MAX_HTTP_HEADER_BYTES: usize = 16 * 1024;
pub(super) const MAX_CONCURRENT_CONNECTIONS: usize = 32;

pub(super) fn handle_http_connection(
    mut stream: TcpStream,
    snapshot: &Arc<RwLock<ExporterSnapshot>>,
) {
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

pub(super) fn write_http_response(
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

pub(super) struct ConnectionPermit {
    active: Arc<AtomicUsize>,
}

impl ConnectionPermit {
    pub(super) fn try_acquire(active: &Arc<AtomicUsize>, max: usize) -> Option<Self> {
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
