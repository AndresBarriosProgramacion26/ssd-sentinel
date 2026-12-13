//! Prometheus exporter runtime snapshot, socket/interval configuration, and CLI flag parsing.

use crate::cli;
use std::net::SocketAddr;

#[derive(Clone, Debug)]
pub struct ExporterSnapshot {
    pub metrics_text: String,
    pub healthz_json: String,
    pub drives_count: usize,
    pub stale: bool,
    pub last_refresh_unix: u64,
}

#[derive(Clone, Debug)]
pub struct ExporterConfig {
    pub bind: SocketAddr,
    pub interval_secs: u64,
    pub warn_temp: f64,
    pub crit_temp: f64,
    pub min_health: f64,
    pub once: bool,
}

pub fn parse_exporter_config(args: &[String]) -> Result<ExporterConfig, String> {
    let bind_raw = cli::find_flag_value(args, "--bind")?.unwrap_or_else(|| "127.0.0.1:9477".into());
    let bind: SocketAddr = bind_raw
        .parse()
        .map_err(|_| format!("Invalid --bind socket address '{bind_raw}' (expected IP:PORT)"))?;
    let interval_secs = cli::parse_u64_flag(args, "--interval", 30)?;
    if interval_secs == 0 {
        return Err("--interval must be >= 1 second".into());
    }
    let (warn_temp, crit_temp, min_health) = cli::parse_check_thresholds(args)?;
    let once = cli::has_flag(args, "--once");

    Ok(ExporterConfig {
        bind,
        interval_secs,
        warn_temp,
        crit_temp,
        min_health,
        once,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vecs(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn parse_exporter_config_handles_defaults_ipv6_and_validation_errors() {
        let def = parse_exporter_config(&[]).unwrap();
        assert_eq!(def.bind, "127.0.0.1:9477".parse::<SocketAddr>().unwrap());
        assert_eq!(def.interval_secs, 30);
        assert!(!def.once);

        let v6 = parse_exporter_config(&vecs(&[
            "--bind",
            "[::1]:9900",
            "--interval",
            "15",
            "--once",
        ]))
        .unwrap();
        assert_eq!(v6.bind, "[::1]:9900".parse::<SocketAddr>().unwrap());
        assert_eq!(v6.interval_secs, 15);
        assert!(v6.once);

        assert!(parse_exporter_config(&vecs(&["--bind", "not-an-addr"])).is_err());
        assert!(parse_exporter_config(&vecs(&["--interval", "0"])).is_err());
    }
}
