//! Headless drive health watcher (`--cli watch`) with per-drive alert deduplication,
//! cooldown suppression, and multi-target HTTP/HTTPS webhook notifications.

mod tracker;
mod webhook;

use crate::cli::{self, CliCommon};
use serde_json::json;
#[cfg(test)]
use serde_json::Value;
use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        OnceLock,
    },
    time::{Duration, Instant},
};
pub use tracker::{AlertTracker, DriveAlertSummary, NotificationKind, Severity, WatchNotification};
pub use webhook::{
    build_webhook_payload, post_webhook_json, validate_webhook_url, ParsedWebhookUrl, WebhookFormat,
};

static SHUTDOWN_STOP: AtomicBool = AtomicBool::new(false);
static HANDLERS_INSTALLED: OnceLock<()> = OnceLock::new();

/// Installs OS interrupt/termination handlers once per process and resets the stop flag.
/// Safe to call from CLI entrypoints; returns the global shutdown atomic reference.
pub fn install_shutdown_handler() -> &'static AtomicBool {
    SHUTDOWN_STOP.store(false, Ordering::SeqCst);
    HANDLERS_INSTALLED.get_or_init(|| {
        #[cfg(target_os = "linux")]
        unsafe {
            extern "C" fn handle_sig(_sig: libc::c_int) {
                SHUTDOWN_STOP.store(true, Ordering::SeqCst);
            }
            let handler = handle_sig as *const () as libc::sighandler_t;
            libc::signal(libc::SIGINT, handler);
            libc::signal(libc::SIGTERM, handler);
        }
        #[cfg(windows)]
        unsafe {
            unsafe extern "system" fn console_ctrl_handler(
                ctrl_type: u32,
            ) -> windows_sys::core::BOOL {
                use windows_sys::Win32::System::Console::{
                    CTRL_BREAK_EVENT, CTRL_CLOSE_EVENT, CTRL_C_EVENT,
                };
                if matches!(
                    ctrl_type,
                    CTRL_C_EVENT | CTRL_BREAK_EVENT | CTRL_CLOSE_EVENT
                ) {
                    SHUTDOWN_STOP.store(true, Ordering::SeqCst);
                    return 1;
                }
                0
            }
            let _ = windows_sys::Win32::System::Console::SetConsoleCtrlHandler(
                Some(console_ctrl_handler),
                1,
            );
        }
    });
    &SHUTDOWN_STOP
}

/// Sleeps up to `total`, waking promptly when `stop` becomes `true`.
pub fn sleep_interruptible(total: Duration, stop: &AtomicBool) {
    let slice = Duration::from_millis(200);
    let start = Instant::now();
    while !stop.load(Ordering::Relaxed) {
        let elapsed = start.elapsed();
        if elapsed >= total {
            break;
        }
        std::thread::sleep((total - elapsed).min(slice));
    }
}

#[derive(Clone, Debug)]
pub struct WatchConfig {
    pub interval_secs: u64,
    pub warn_temp: f64,
    pub crit_temp: f64,
    pub min_health: f64,
    pub webhook: Option<ParsedWebhookUrl>,
    pub webhook_format: WebhookFormat,
    pub telegram_chat_id: Option<String>,
    pub cooldown_secs: u64,
    pub notify_recovery: bool,
    pub once: bool,
    pub json: bool,
}

pub fn parse_watch_config(args: &[String], json: bool) -> Result<WatchConfig, String> {
    let interval_secs = cli::parse_u64_flag(args, "--interval", 60)?;
    if interval_secs == 0 {
        return Err("--interval must be >= 1 second".into());
    }
    let (warn_temp, crit_temp, min_health) = cli::parse_check_thresholds(args)?;
    let webhook = match cli::find_flag_value(args, "--webhook")? {
        Some(raw) => Some(validate_webhook_url(&raw)?),
        None => None,
    };
    let webhook_format = match cli::find_flag_value(args, "--webhook-format")? {
        Some(raw) => WebhookFormat::parse(&raw)?,
        None => WebhookFormat::Generic,
    };
    let telegram_chat_id = cli::find_flag_value(args, "--telegram-chat-id")?;
    if webhook_format == WebhookFormat::Telegram
        && telegram_chat_id
            .as_deref()
            .is_none_or(|id| id.trim().is_empty())
    {
        return Err("--telegram-chat-id is required when --webhook-format=telegram".into());
    }
    let cooldown_secs = cli::parse_u64_flag(args, "--cooldown", 900)?;
    let notify_recovery = cli::has_flag(args, "--notify-recovery");
    let once = cli::has_flag(args, "--once");

    Ok(WatchConfig {
        interval_secs,
        warn_temp,
        crit_temp,
        min_health,
        webhook,
        webhook_format,
        telegram_chat_id,
        cooldown_secs,
        notify_recovery,
        once,
        json,
    })
}

pub fn run_watch(common: &CliCommon, args: &[String]) -> i32 {
    let cfg = match parse_watch_config(args, common.json) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("ERROR: {e}");
            return 2;
        }
    };

    let (core, cleanup) = match cli::build_core(
        common.snapshot_dir.clone(),
        common.data_dir.clone(),
        common.smartctl.clone(),
        common.portable,
    ) {
        Ok(pair) => pair,
        Err(e) => {
            eprintln!("watch init failed: {e}");
            return 1;
        }
    };

    let stop = install_shutdown_handler();
    let mut tracker =
        AlertTracker::new(Duration::from_secs(cfg.cooldown_secs), cfg.notify_recovery);
    let mut exit_code = 0;

    loop {
        let state = core.state();
        let (check_code, report) =
            cli::evaluate_health_check(&state, cfg.warn_temp, cfg.crit_temp, cfg.min_health);
        let notifications = tracker.evaluate(&report, Instant::now());

        let mut deliveries = Vec::new();
        for note in &notifications {
            if let Some(url) = &cfg.webhook {
                let res = build_webhook_payload(
                    cfg.webhook_format,
                    note,
                    url,
                    cfg.telegram_chat_id.as_deref(),
                )
                .and_then(|payload| post_webhook_json(url, &payload));
                match res {
                    Ok(()) => {
                        deliveries.push(json!({
                            "event": note.kind.as_str(),
                            "severity": note.severity.as_str(),
                            "format": cfg.webhook_format.as_str(),
                            "delivered": true,
                        }));
                    }
                    Err(err) => {
                        eprintln!("Webhook delivery error: {err}");
                        if cfg.once {
                            exit_code = 1;
                        }
                        deliveries.push(json!({
                            "event": note.kind.as_str(),
                            "severity": note.severity.as_str(),
                            "format": cfg.webhook_format.as_str(),
                            "delivered": false,
                            "error": err,
                        }));
                    }
                }
            }
        }

        if cfg.json {
            let line = json!({
                "timestamp": chrono::Utc::now().to_rfc3339(),
                "status": report["status"],
                "exit_code": check_code,
                "stale": report["stale"],
                "drives": report["drives"],
                "notifications": notifications.iter().map(|n| json!({
                    "event": n.kind.as_str(),
                    "severity": n.severity.as_str(),
                    "summary": n.summary,
                    "drives": n.drives.len(),
                })).collect::<Vec<_>>(),
                "webhook_deliveries": deliveries,
            });
            println!("{}", serde_json::to_string(&line).unwrap_or_default());
        } else {
            let status_label = match check_code {
                2 => "CRITICAL",
                1 => "WARNING",
                _ => "OK",
            };
            let drive_count = report["drives"].as_array().map_or(0, Vec::len);
            println!(
                "[{}] {} · {} drive(s) · {} notification(s)",
                chrono::Utc::now().to_rfc3339(),
                status_label,
                drive_count,
                notifications.len(),
            );
            for note in &notifications {
                println!("  -> {}", note.summary);
            }
        }

        if cfg.once || stop.load(Ordering::Relaxed) {
            break;
        }
        sleep_interruptible(Duration::from_secs(cfg.interval_secs), stop);
        if stop.load(Ordering::Relaxed) {
            break;
        }
        let _ = core.refresh_now();
    }

    core.shutdown();
    drop(core);
    drop(cleanup);
    exit_code
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    #[test]
    fn webhook_url_validation_allows_http_https_and_rejects_unsafe_schemes() {
        let https = validate_webhook_url("HTTPS://discord.com/api/webhooks/123/abc").unwrap();
        assert!(https.is_https);
        assert_eq!(https.host, "discord.com");
        assert_eq!(https.port, 443);
        assert_eq!(https.path_and_query, "/api/webhooks/123/abc");
        assert_eq!(https.raw, "https://discord.com/api/webhooks/123/abc");

        let local = validate_webhook_url("http://127.0.0.1:8080/hook?token=xyz#frag").unwrap();
        assert!(!local.is_https);
        assert_eq!(local.host, "127.0.0.1");
        assert_eq!(local.port, 8080);
        assert_eq!(local.path_and_query, "/hook?token=xyz");
        assert!(local.is_loopback());

        let v6 = validate_webhook_url("http://[::1]:9090/ntfy-topic").unwrap();
        assert_eq!(v6.host, "[::1]");
        assert_eq!(v6.port, 9090);
        assert_eq!(v6.ntfy_topic(), "ntfy-topic");
        assert!(v6.is_loopback());

        for bad in [
            "",
            "   ",
            "ftp://example.com/hook",
            "file:///etc/passwd",
            "javascript:alert(1)",
            "discord.com/api/webhooks/123",
            "https://",
            "http://user:pass@example.com/hook",
            "http://example.com:0/hook",
            "http://example.com:70000/hook",
            "https://example.com/hook\r\nX-Evil: 1",
        ] {
            assert!(
                validate_webhook_url(bad).is_err(),
                "expected invalid webhook URL to be rejected: {bad:?}"
            );
        }
    }

    #[test]
    fn alert_tracker_deduplicates_within_cooldown_escalates_and_recovers() {
        let mut tracker = AlertTracker::new(Duration::from_secs(300), true);
        let t0 = Instant::now();

        let warn_report = json!({
            "stale": false,
            "drives": [{
                "id": "disk-nvme0",
                "model": "NVMe Pro",
                "device": "/dev/nvme0n1",
                "type": "NVMe SSD",
                "status": "warning",
                "health_percent": 92.0,
                "temperature_c": 57.0,
                "reasons": ["temp 57C >= warn 55C"]
            }]
        });
        let n1 = tracker.evaluate(&warn_report, t0);
        assert_eq!(n1.len(), 1);
        assert_eq!(n1[0].kind, NotificationKind::Alert);
        assert_eq!(n1[0].severity, Severity::Warning);

        // Repeated steady warning inside cooldown -> suppressed
        assert!(tracker
            .evaluate(&warn_report, t0 + Duration::from_secs(60))
            .is_empty());

        // Escalation to critical inside cooldown -> fires immediately
        let crit_report = json!({
            "stale": false,
            "drives": [{
                "id": "disk-nvme0",
                "model": "NVMe Pro",
                "device": "/dev/nvme0n1",
                "type": "NVMe SSD",
                "status": "critical",
                "health_percent": 92.0,
                "temperature_c": 68.0,
                "reasons": ["temp 68C >= crit 65C"]
            }]
        });
        let n2 = tracker.evaluate(&crit_report, t0 + Duration::from_secs(120));
        assert_eq!(n2.len(), 1);
        assert_eq!(n2[0].kind, NotificationKind::Alert);
        assert_eq!(n2[0].severity, Severity::Critical);

        // Steady critical inside cooldown -> suppressed
        assert!(tracker
            .evaluate(&crit_report, t0 + Duration::from_secs(200))
            .is_empty());

        // Steady critical after cooldown -> reminder fires
        let n3 = tracker.evaluate(&crit_report, t0 + Duration::from_secs(430));
        assert_eq!(n3.len(), 1);
        assert_eq!(n3[0].kind, NotificationKind::Alert);
        assert_eq!(n3[0].severity, Severity::Critical);

        // Recovery to OK -> emits recovery notification
        let ok_report = json!({
            "stale": false,
            "drives": [{
                "id": "disk-nvme0",
                "model": "NVMe Pro",
                "device": "/dev/nvme0n1",
                "type": "NVMe SSD",
                "status": "ok",
                "health_percent": 92.0,
                "temperature_c": 42.0,
                "reasons": []
            }]
        });
        let n4 = tracker.evaluate(&ok_report, t0 + Duration::from_secs(500));
        assert_eq!(n4.len(), 1);
        assert_eq!(n4[0].kind, NotificationKind::Recovery);
        assert_eq!(n4[0].severity, Severity::Ok);

        // Steady OK -> silent
        assert!(tracker
            .evaluate(&ok_report, t0 + Duration::from_secs(600))
            .is_empty());

        // Without --notify-recovery, recovery stays silent
        let mut quiet_tracker = AlertTracker::new(Duration::from_secs(300), false);
        assert_eq!(quiet_tracker.evaluate(&warn_report, t0).len(), 1);
        assert!(quiet_tracker
            .evaluate(&ok_report, t0 + Duration::from_secs(10))
            .is_empty());
    }

    #[test]
    fn webhook_payload_formats_and_loopback_delivery_work() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();

        let (tx, rx) = std::sync::mpsc::channel::<String>();
        let server = std::thread::spawn(move || {
            for _ in 0..6 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut raw = Vec::new();
                let mut buf = [0u8; 2048];
                let mut content_len = 0usize;
                let mut header_end = None;
                loop {
                    let n = stream.read(&mut buf).unwrap();
                    if n == 0 {
                        break;
                    }
                    raw.extend_from_slice(&buf[..n]);
                    if header_end.is_none() {
                        if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                            header_end = Some(pos + 4);
                            let head = String::from_utf8_lossy(&raw[..pos]);
                            for line in head.lines() {
                                if let Some((k, v)) = line.split_once(':') {
                                    if k.trim().eq_ignore_ascii_case("content-length") {
                                        content_len = v.trim().parse().unwrap_or(0);
                                    }
                                }
                            }
                        }
                    }
                    if let Some(end) = header_end {
                        if raw.len() >= end + content_len {
                            break;
                        }
                    }
                }
                let body = header_end
                    .map(|end| String::from_utf8_lossy(&raw[end..end + content_len]).into_owned())
                    .unwrap_or_default();
                tx.send(body).unwrap();
                stream
                    .write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                    )
                    .unwrap();
            }
        });

        let parsed_url = validate_webhook_url(&format!("http://{addr}/alerts/my-ssd")).unwrap();
        let note = WatchNotification {
            kind: NotificationKind::Alert,
            severity: Severity::Critical,
            summary: "SSD Sentinel [CRITICAL]: /dev/nvme0n1 hot".into(),
            drives: vec![DriveAlertSummary {
                key: "d1".into(),
                id: "d1".into(),
                model: "Test NVMe".into(),
                device: "/dev/nvme0n1".into(),
                kind: "NVMe SSD".into(),
                severity: Severity::Critical,
                health_percent: Some(88.0),
                temperature_c: Some(71.0),
                reasons: vec!["temp 71C >= crit 65C".into()],
            }],
        };

        for fmt in [
            WebhookFormat::Generic,
            WebhookFormat::Discord,
            WebhookFormat::Slack,
            WebhookFormat::Ntfy,
            WebhookFormat::Gotify,
            WebhookFormat::Telegram,
        ] {
            let payload =
                build_webhook_payload(fmt, &note, &parsed_url, Some("-100999888")).unwrap();
            post_webhook_json(&parsed_url, &payload).unwrap();
            let received: Value = serde_json::from_str(&rx.recv().unwrap()).unwrap();
            match fmt {
                WebhookFormat::Generic => {
                    assert_eq!(received["source"], "ssd-sentinel");
                    assert_eq!(received["event"], "alert");
                    assert_eq!(received["severity"], "critical");
                }
                WebhookFormat::Discord => {
                    assert!(received["embeds"].as_array().is_some_and(|a| !a.is_empty()));
                }
                WebhookFormat::Slack => {
                    assert!(received["attachments"]
                        .as_array()
                        .is_some_and(|a| !a.is_empty()));
                }
                WebhookFormat::Ntfy => {
                    assert_eq!(received["topic"], "my-ssd");
                    assert_eq!(received["priority"], 5);
                }
                WebhookFormat::Gotify => {
                    assert_eq!(received["priority"], 8);
                }
                WebhookFormat::Telegram => {
                    assert_eq!(received["chat_id"], "-100999888");
                    assert_eq!(received["disable_notification"], false);
                }
            }
        }
        server.join().unwrap();
    }

    #[test]
    fn run_watch_once_cli_dispatches_mock_webhook_and_rejects_bad_flags() {
        use std::path::PathBuf;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = std::sync::mpsc::channel::<String>();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut raw = Vec::new();
            let mut buf = [0u8; 4096];
            let mut content_len = 0usize;
            let mut header_end = None;
            loop {
                let n = stream.read(&mut buf).unwrap();
                if n == 0 {
                    break;
                }
                raw.extend_from_slice(&buf[..n]);
                if header_end.is_none() {
                    if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                        header_end = Some(pos + 4);
                        let head = String::from_utf8_lossy(&raw[..pos]);
                        for line in head.lines() {
                            if let Some((k, v)) = line.split_once(':') {
                                if k.trim().eq_ignore_ascii_case("content-length") {
                                    content_len = v.trim().parse().unwrap_or(0);
                                }
                            }
                        }
                    }
                }
                if let Some(end) = header_end {
                    if raw.len() >= end + content_len {
                        break;
                    }
                }
            }
            let body = header_end
                .map(|end| String::from_utf8_lossy(&raw[end..end + content_len]).into_owned())
                .unwrap_or_default();
            tx.send(body).unwrap();
            stream
                .write_all(b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n")
                .unwrap();
        });

        let fixtures = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
        let tmp_data = tempfile::tempdir().unwrap();
        let args: Vec<String> = [
            "watch",
            &format!("--snapshot-dir={}", fixtures.to_string_lossy()),
            &format!("--data-dir={}", tmp_data.path().to_string_lossy()),
            "--once",
            "--json",
            "--interval",
            "5",
            "--cooldown",
            "60",
            "--notify-recovery",
            "--webhook",
            &format!("http://{addr}/discord-hook"),
            "--webhook-format",
            "discord",
        ]
        .iter()
        .map(|s| (*s).to_owned())
        .collect();
        assert_eq!(cli::run(&args), 0);

        let received: Value = serde_json::from_str(&rx.recv().unwrap()).unwrap();
        assert!(received["embeds"].as_array().is_some_and(|a| !a.is_empty()));
        server.join().unwrap();

        for bad_args in [
            vec!["watch", "--webhook", "ftp://bad.example/hook"],
            vec!["watch", "--interval", "0"],
            vec!["watch", "--webhook-format", "telegram"],
            vec!["watch", "--webhook-format", "unknownfmt"],
            vec!["watch", "--warn-temp", "70", "--crit-temp", "60"],
        ] {
            let owned: Vec<String> = bad_args.iter().map(|s| (*s).to_owned()).collect();
            assert_eq!(cli::run(&owned), 2, "expected exit 2 for {bad_args:?}");
        }
    }
}
