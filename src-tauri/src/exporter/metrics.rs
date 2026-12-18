use super::ExporterSnapshot;
use crate::cli;
use serde_json::{json, Value};
use std::fmt::Write as _;

/// Escapes Prometheus label values according to the Prometheus text exposition specification
/// (`\` -> `\\`, `"` -> `\"`, newline -> `\n`, carriage return -> `\r`).
pub fn escape_label_value(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            _ => out.push(ch),
        }
    }
    out
}

fn format_labels(pairs: &[(&str, &str)]) -> String {
    let mut out = String::from("{");
    for (idx, (k, v)) in pairs.iter().enumerate() {
        if idx > 0 {
            out.push(',');
        }
        let _ = write!(out, "{k}=\"{}\"", escape_label_value(v));
    }
    out.push('}');
    out
}

fn json_num(v: &Value) -> Option<f64> {
    v.as_f64()
        .or_else(|| v.as_str().and_then(|s| s.trim().parse::<f64>().ok()))
        .filter(|n| n.is_finite())
}

pub fn render_prometheus_metrics(
    state: &Value,
    warn_temp: f64,
    crit_temp: f64,
    min_health: f64,
    scrape_duration_secs: f64,
    last_refresh_unix: u64,
) -> ExporterSnapshot {
    let stale = state["stale"].as_bool().unwrap_or(false);
    let disks = state["disks"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    let (overall_code, check_report) =
        cli::evaluate_health_check(state, warn_temp, crit_temp, min_health);
    let check_drives = check_report["drives"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    let up = i32::from(!stale && !disks.is_empty());

    let mut out = String::with_capacity(4096);
    let _ = writeln!(
        out,
        "# HELP ssd_sentinel_up 1 if SSD Sentinel telemetry is fresh and at least one drive was read."
    );
    let _ = writeln!(out, "# TYPE ssd_sentinel_up gauge");
    let _ = writeln!(out, "ssd_sentinel_up {up}");

    let build_labels = format_labels(&[("version", env!("CARGO_PKG_VERSION"))]);
    let _ = writeln!(
        out,
        "# HELP ssd_sentinel_build_info Build metadata for SSD Sentinel exporter (constant 1)."
    );
    let _ = writeln!(out, "# TYPE ssd_sentinel_build_info gauge");
    let _ = writeln!(out, "ssd_sentinel_build_info{build_labels} 1");

    let _ = writeln!(
        out,
        "# HELP ssd_sentinel_stale 1 if the latest telemetry collection reported stale data."
    );
    let _ = writeln!(out, "# TYPE ssd_sentinel_stale gauge");
    let _ = writeln!(out, "ssd_sentinel_stale {}", i32::from(stale));

    let _ = writeln!(
        out,
        "# HELP ssd_sentinel_drives_total Number of detected physical storage drives."
    );
    let _ = writeln!(out, "# TYPE ssd_sentinel_drives_total gauge");
    let _ = writeln!(out, "ssd_sentinel_drives_total {}", disks.len());

    let _ = writeln!(
        out,
        "# HELP ssd_sentinel_last_refresh_timestamp_seconds Unix epoch timestamp of last telemetry refresh."
    );
    let _ = writeln!(
        out,
        "# TYPE ssd_sentinel_last_refresh_timestamp_seconds gauge"
    );
    let _ = writeln!(
        out,
        "ssd_sentinel_last_refresh_timestamp_seconds {last_refresh_unix}"
    );

    let safe_duration = if scrape_duration_secs.is_finite() && scrape_duration_secs >= 0.0 {
        scrape_duration_secs
    } else {
        0.0
    };
    let _ = writeln!(
        out,
        "# HELP ssd_sentinel_scrape_duration_seconds Duration in seconds of the latest telemetry collection."
    );
    let _ = writeln!(out, "# TYPE ssd_sentinel_scrape_duration_seconds gauge");
    let _ = writeln!(
        out,
        "ssd_sentinel_scrape_duration_seconds {safe_duration:.6}"
    );

    let _ = writeln!(
        out,
        "# HELP ssd_sentinel_warning_temp_threshold_celsius Configured warning temperature threshold in Celsius."
    );
    let _ = writeln!(
        out,
        "# TYPE ssd_sentinel_warning_temp_threshold_celsius gauge"
    );
    let _ = writeln!(
        out,
        "ssd_sentinel_warning_temp_threshold_celsius {warn_temp}"
    );

    let _ = writeln!(
        out,
        "# HELP ssd_sentinel_critical_temp_threshold_celsius Configured critical temperature threshold in Celsius."
    );
    let _ = writeln!(
        out,
        "# TYPE ssd_sentinel_critical_temp_threshold_celsius gauge"
    );
    let _ = writeln!(
        out,
        "ssd_sentinel_critical_temp_threshold_celsius {crit_temp}"
    );

    let _ = writeln!(
        out,
        "# HELP ssd_sentinel_min_health_threshold_percent Configured minimum health warning threshold percentage."
    );
    let _ = writeln!(
        out,
        "# TYPE ssd_sentinel_min_health_threshold_percent gauge"
    );
    let _ = writeln!(
        out,
        "ssd_sentinel_min_health_threshold_percent {min_health}"
    );

    let drive_labels: Vec<String> = disks
        .iter()
        .map(|d| {
            let id = d["id"].as_str().unwrap_or("");
            let device = d["device"].as_str().unwrap_or("");
            let model = d["model"].as_str().unwrap_or("Unknown");
            let kind = d["type"].as_str().unwrap_or("Unknown");
            format_labels(&[
                ("id", id),
                ("device", device),
                ("model", model),
                ("type", kind),
            ])
        })
        .collect();

    if !disks.is_empty() {
        let _ = writeln!(
            out,
            "# HELP ssd_sentinel_drive_check_severity Threshold check severity per drive (0=ok, 1=warning, 2=critical)."
        );
        let _ = writeln!(out, "# TYPE ssd_sentinel_drive_check_severity gauge");
        for (idx, dl) in drive_labels.iter().enumerate() {
            let sev = check_drives
                .get(idx)
                .and_then(|c| c["status"].as_str())
                .map_or(0, |s| match s {
                    "critical" | "failing" => 2,
                    "warning" => 1,
                    _ => 0,
                });
            let _ = writeln!(out, "ssd_sentinel_drive_check_severity{dl} {sev}");
        }

        let _ = writeln!(
            out,
            "# HELP ssd_sentinel_drive_read_incomplete 1 if SMART telemetry for the drive was incomplete."
        );
        let _ = writeln!(out, "# TYPE ssd_sentinel_drive_read_incomplete gauge");
        for (d, dl) in disks.iter().zip(&drive_labels) {
            let inc = i32::from(d["read_incomplete"].as_bool().unwrap_or(false));
            let _ = writeln!(out, "ssd_sentinel_drive_read_incomplete{dl} {inc}");
        }
    }

    emit_optional_family(
        &mut out,
        "ssd_sentinel_drive_health_percent",
        "gauge",
        "Estimated remaining drive health/endurance percentage (0-100).",
        disks,
        &drive_labels,
        |d| json_num(&d["health"]["percent"]),
    );
    emit_optional_family(
        &mut out,
        "ssd_sentinel_drive_temperature_celsius",
        "gauge",
        "Current drive temperature in degrees Celsius.",
        disks,
        &drive_labels,
        |d| json_num(&d["metrics"]["temperature_c"]),
    );
    emit_optional_family(
        &mut out,
        "ssd_sentinel_drive_temperature_limit_celsius",
        "gauge",
        "Drive-reported maximum operating temperature in degrees Celsius.",
        disks,
        &drive_labels,
        |d| json_num(&d["metrics"]["temperature_limit_c"]),
    );
    emit_optional_family(
        &mut out,
        "ssd_sentinel_drive_capacity_bytes",
        "gauge",
        "Reported physical drive capacity in bytes.",
        disks,
        &drive_labels,
        |d| json_num(&d["metrics"]["capacity_bytes"]),
    );
    emit_optional_family(
        &mut out,
        "ssd_sentinel_drive_power_on_hours",
        "gauge",
        "Cumulative drive power-on hours.",
        disks,
        &drive_labels,
        |d| json_num(&d["metrics"]["power_on_hours"]),
    );
    emit_optional_family(
        &mut out,
        "ssd_sentinel_drive_power_cycles_total",
        "counter",
        "Cumulative drive power cycle count.",
        disks,
        &drive_labels,
        |d| json_num(&d["metrics"]["power_cycles"]),
    );
    emit_optional_family(
        &mut out,
        "ssd_sentinel_drive_written_bytes_total",
        "counter",
        "Cumulative host bytes written reported by SMART.",
        disks,
        &drive_labels,
        |d| json_num(&d["metrics"]["written_bytes"]),
    );
    emit_optional_family(
        &mut out,
        "ssd_sentinel_drive_read_bytes_total",
        "counter",
        "Cumulative host bytes read reported by SMART.",
        disks,
        &drive_labels,
        |d| json_num(&d["metrics"]["read_bytes"]),
    );
    emit_optional_family(
        &mut out,
        "ssd_sentinel_drive_percentage_used",
        "gauge",
        "NVMe SMART percentage_used endurance counter.",
        disks,
        &drive_labels,
        |d| json_num(&d["metrics"]["percentage_used"]),
    );
    emit_optional_family(
        &mut out,
        "ssd_sentinel_drive_media_errors_total",
        "counter",
        "Cumulative NVMe media and data integrity errors.",
        disks,
        &drive_labels,
        |d| json_num(&d["metrics"]["media_errors"]),
    );
    emit_optional_family(
        &mut out,
        "ssd_sentinel_drive_unsafe_shutdowns_total",
        "counter",
        "Cumulative unsafe shutdown count.",
        disks,
        &drive_labels,
        |d| json_num(&d["metrics"]["unsafe_shutdowns"]),
    );

    let healthz_json = serde_json::to_string(&json!({
        "status": if stale { "degraded" } else { "ok" },
        "check_status": check_report["status"],
        "check_exit_code": overall_code,
        "stale": stale,
        "drives": disks.len(),
        "last_refresh_unix": last_refresh_unix,
    }))
    .unwrap_or_else(|_| "{\"status\":\"ok\"}".into());

    ExporterSnapshot {
        metrics_text: out,
        healthz_json,
        drives_count: disks.len(),
        stale,
        last_refresh_unix,
    }
}

fn emit_optional_family<F>(
    out: &mut String,
    name: &str,
    metric_type: &str,
    help: &str,
    disks: &[Value],
    labels: &[String],
    extract: F,
) where
    F: Fn(&Value) -> Option<f64>,
{
    let mut samples = disks
        .iter()
        .zip(labels)
        .filter_map(|(d, label)| extract(d).map(|value| (label, value)))
        .peekable();
    if samples.peek().is_none() {
        return;
    }
    let _ = writeln!(out, "# HELP {name} {help}");
    let _ = writeln!(out, "# TYPE {name} {metric_type}");
    for (label, value) in samples {
        let _ = writeln!(out, "{name}{label} {value}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn optional_metric_families_only_include_present_samples_in_drive_order() {
        let state = json!({ "disks": [
            {"id": "first"},
            {"id": "second", "metrics": {"temperature_c": 0}},
            {"id": "third", "metrics": {"temperature_c": 41}}
        ] });
        let snap = render_prometheus_metrics(&state, 55.0, 65.0, 50.0, 0.0, 100);
        let temperatures: Vec<_> = snap
            .metrics_text
            .lines()
            .filter(|line| line.contains("ssd_sentinel_drive_temperature_celsius"))
            .collect();
        assert_eq!(temperatures, [
            "# HELP ssd_sentinel_drive_temperature_celsius Current drive temperature in degrees Celsius.",
            "# TYPE ssd_sentinel_drive_temperature_celsius gauge",
            r#"ssd_sentinel_drive_temperature_celsius{id="second",device="",model="Unknown",type="Unknown"} 0"#,
            r#"ssd_sentinel_drive_temperature_celsius{id="third",device="",model="Unknown",type="Unknown"} 41"#,
        ]);
        assert!(!snap
            .metrics_text
            .contains("ssd_sentinel_drive_media_errors_total"));
        assert!(!snap
            .metrics_text
            .contains("ssd_sentinel_drive_temperature_limit_celsius"));
    }

    #[test]
    fn exports_drive_reported_temperature_limit_independently_of_cli_thresholds() {
        let state = json!({ "disks": [
            {
                "id": "with-limit",
                "device": "fixture-a",
                "model": "Example SSD",
                "type": "NVMe SSD",
                "health": { "status": "ok" },
                "metrics": { "temperature_c": 58, "temperature_limit_c": 72 }
            },
            {
                "id": "without-limit",
                "device": "fixture-b",
                "model": "Example HDD",
                "type": "HDD",
                "health": { "status": "ok" },
                "metrics": { "temperature_c": 42 }
            }
        ] });
        let snap = render_prometheus_metrics(&state, 55.0, 65.0, 50.0, 0.0, 100);
        let limit_lines: Vec<_> = snap
            .metrics_text
            .lines()
            .filter(|line| line.contains("ssd_sentinel_drive_temperature_limit_celsius"))
            .collect();
        assert_eq!(limit_lines, [
            "# HELP ssd_sentinel_drive_temperature_limit_celsius Drive-reported maximum operating temperature in degrees Celsius.",
            "# TYPE ssd_sentinel_drive_temperature_limit_celsius gauge",
            r#"ssd_sentinel_drive_temperature_limit_celsius{id="with-limit",device="fixture-a",model="Example SSD",type="NVMe SSD"} 72"#,
        ]);
        assert!(snap.metrics_text.lines().any(|line| line ==
            r#"ssd_sentinel_drive_temperature_celsius{id="with-limit",device="fixture-a",model="Example SSD",type="NVMe SSD"} 58"#));
        assert!(snap.metrics_text.lines().any(|line| line ==
            r#"ssd_sentinel_drive_temperature_celsius{id="without-limit",device="fixture-b",model="Example HDD",type="HDD"} 42"#));
        assert!(snap
            .metrics_text
            .contains("ssd_sentinel_warning_temp_threshold_celsius 55\n"));
        assert!(snap
            .metrics_text
            .contains("ssd_sentinel_critical_temp_threshold_celsius 65\n"));
        assert!(snap.metrics_text.lines().any(|line| line ==
            r#"ssd_sentinel_drive_check_severity{id="with-limit",device="fixture-a",model="Example SSD",type="NVMe SSD"} 1"#));
    }

    #[test]
    fn render_prometheus_metrics_sanitizes_non_finite_and_negative_scrape_duration() {
        let state = json!({ "stale": false, "disks": [] });
        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, -2.5] {
            let snap = render_prometheus_metrics(&state, 55.0, 65.0, 50.0, bad, 100);
            assert!(
                snap.metrics_text
                    .contains("ssd_sentinel_scrape_duration_seconds 0.000000\n"),
                "failed for {bad}: {}",
                snap.metrics_text
            );
        }
    }
}
