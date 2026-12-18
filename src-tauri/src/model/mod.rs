//! Canonical drive telemetry model, SMART health scoring, and lifespan forecasting.
//!
//! Organizes normalised device snapshots into focused submodules:
//! - `types`: serializable structs (`Disk`, `Health`, `SmartRow`, `Alert`) and primitive formatters.
//! - `fields`: ATA/NVMe attribute descriptions and byte-counter extraction helpers.
//! - `health`: default and strict-mode HDD, SATA SSD, and NVMe endurance/penalty scoring.
//! - `forecast`: deterministic write-rate, counter-delta, and remaining-lifespan projections.
//! - `normalise` / `normalise_with_mode`: converts `smartctl -j` or native snapshots into [`Disk`].

use serde_json::{json, Value};
use sha2::{Digest, Sha256};

mod fields;
mod forecast;
mod health;
mod types;
use fields::{ata_field, nvme_field, sata_attr_bytes, sata_stat_sectors};
pub use forecast::compute_health_forecast;
use health::find_unique_attr;
pub use health::{health, health_with_mode};
use types::{format_nvme_interface, metric, text};
pub use types::{unsigned, Alert, Disk, Health, SmartRow};

pub fn normalise(s: &Value) -> Disk {
    normalise_with_mode(s, false)
}

pub fn normalise_with_mode(s: &Value, strict: bool) -> Disk {
    let model = text(&s["model_name"]);
    let serial = text(&s["serial_number"]);
    let stable = model.as_ref().is_some_and(|m| !m.trim().is_empty())
        && serial.as_ref().is_some_and(|m| !m.trim().is_empty());
    let protocol = text(&s["device"]["protocol"]);
    let mut identity = if stable {
        format!("[{}, {}]", json!(model), json!(serial))
    } else {
        format!("[\"unknown\", {}]", s["device"]["name"])
    };
    // Distinguish namespaces before alias detection and during live identity checks.
    // Keep the original history key for namespace 1 and ignore controller renumbering.
    if stable && protocol.as_deref() == Some("NVMe") {
        let ns = s["device"]["name"].as_str().and_then(|device| {
            let controller = crate::nvme_ioctl::nvme_controller_stem(device)?;
            device[controller.len() + 1..].parse::<u32>().ok()
        });
        if let Some(ns) = ns.filter(|&n| n > 1) {
            identity.push_str(&format!(":ns:{ns}"));
        }
    }
    let id = format!("{:x}", Sha256::digest(identity.as_bytes()))[..24].to_owned();
    let kind = if protocol.as_deref() == Some("NVMe") {
        "NVMe SSD"
    } else if s["rotation_rate"] == 0 {
        "SATA SSD"
    } else if s["rotation_rate"].as_u64().is_some_and(|r| r > 0) {
        "HDD"
    } else {
        "Bilinmiyor"
    };
    let h = health_with_mode(s, strict);
    let log = &s["nvme_smart_health_information_log"];
    let first_metric = |primary: &Value, backup: &Value| match metric(primary) {
        Value::Null => metric(backup),
        valid => valid,
    };
    let bytes = |v: &Value| {
        unsigned(v)
            .and_then(|v| v.parse::<u128>().ok())
            .and_then(|v| v.checked_mul(512000))
            .map(|v| v.to_string())
    };
    let written_bytes = bytes(&log["data_units_written"]).or_else(|| {
        (s["rotation_rate"] == 0).then(|| {
            sata_stat_sectors(s, "Logical Sectors Written").or_else(|| sata_attr_bytes(s, 241))
        })?
    });
    let read_bytes = bytes(&log["data_units_read"]).or_else(|| {
        (s["rotation_rate"] == 0).then(|| {
            sata_stat_sectors(s, "Logical Sectors Read").or_else(|| sata_attr_bytes(s, 242))
        })?
    });
    let metrics = json!({
        "temperature_c": first_metric(&s["temperature"]["current"], &log["temperature"]),
        "temperature_limit_c": metric(&s["temperature"]["op_limit_max"]),
        "capacity_bytes": first_metric(&s["user_capacity"]["bytes"], &s["nvme_total_capacity"]),
        "power_on_hours": first_metric(&s["power_on_time"]["hours"], &log["power_on_hours"]),
        "power_cycles": first_metric(&s["power_cycle_count"], &log["power_cycles"]),
        "written_bytes": written_bytes, "read_bytes": read_bytes,
        "percentage_used": metric(&log["percentage_used"]), "media_errors": metric(&log["media_errors"]),
        "unsafe_shutdowns": metric(&log["unsafe_shutdowns"])
    });
    let mut alerts = Vec::new();
    let mut add = |code: &str, level: &str, title: &str, detail: &str| {
        alerts.push(Alert {
            code: code.into(),
            level: level.into(),
            title: title.into(),
            detail: detail.into(),
        })
    };
    if h.status == "critical" {
        add(
            "critical",
            "critical",
            "Aygıt kritik durum bildiriyor",
            "Önemli verilerin yedeğini doğrulayın ve üretici tanısını inceleyin.",
        );
    }
    if h.percent.is_none() {
        add(
            "unknown-health",
            "warning",
            "Sağlık puanı doğrulanamadı",
            &h.explanation,
        );
    }
    if h.percent.is_some_and(|v| v <= 20) {
        add(
            "low-health",
            "critical",
            "Sağlık / dayanım düşük",
            "Güncel yedeği doğrulayın ve disk değişimini planlayın.",
        );
    }
    if metrics["temperature_c"]
        .as_f64()
        .is_some_and(|v| v >= metrics["temperature_limit_c"].as_f64().unwrap_or(65.0))
    {
        add(
            "temperature",
            "warning",
            "Disk sıcaklığı yüksek",
            "Soğutmayı, hava akışını ve iş yükünü kontrol edin.",
        );
    }
    let mut bus_link = Value::Null;
    if protocol.as_deref() != Some("NVMe") {
        if let (Some(cur_ups), Some(max_ups)) = (
            s.pointer("/interface_speed/current/units_per_second")
                .and_then(Value::as_u64),
            s.pointer("/interface_speed/max/units_per_second")
                .and_then(Value::as_u64),
        ) {
            let cur_str = s
                .pointer("/interface_speed/current/string")
                .and_then(Value::as_str)
                .unwrap_or("");
            let max_str = s
                .pointer("/interface_speed/max/string")
                .and_then(Value::as_str)
                .unwrap_or("");
            let bottleneck = cur_ups < max_ups;
            bus_link = json!({
                "kind": "SATA",
                "current": cur_str,
                "max": max_str,
                "current_units_per_sec": cur_ups,
                "max_units_per_sec": max_ups,
                "bottleneck": bottleneck
            });
            if bottleneck {
                add(
                    "sata-link-bottleneck",
                    "warning",
                    "SATA bağlantı hızı düşük",
                    &format!(
                        "Aygıt şu an {cur_str} hızında çalışıyor; desteklenen en yüksek hız {max_str}. Kablo veya SATA portunu kontrol edin."
                    ),
                );
            }
        }
    }
    let mut smart = Vec::new();
    if let Some(log) = log.as_object().filter(|m| !m.is_empty()) {
        for (key, val) in log {
            if key == "nsid" || val.is_array() || val.is_object() {
                continue;
            }
            let (name, description) = nvme_field(key);
            let nonzero = unsigned(val).is_some_and(|v| v != "0");
            let level = if key == "critical_warning" && nonzero {
                "critical"
            } else if key == "media_errors" && nonzero {
                "warning"
            } else if matches!(key.as_str(), "num_err_log_entries" | "unsafe_shutdowns") && nonzero
            {
                "info"
            } else {
                "ok"
            };
            let raw = val
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| val.to_string());
            if matches!(key.as_str(), "media_errors" | "num_err_log_entries") && nonzero {
                add(key, level, &format!("{raw} · {name}"), description);
            }
            smart.push(SmartRow {
                id: key.clone(),
                name: name.into(),
                original: key.clone(),
                raw,
                value: None,
                worst: None,
                threshold: None,
                description: description.into(),
                level: level.into(),
            });
        }
    } else if let Some(rows) = s
        .pointer("/ata_smart_attributes/table")
        .and_then(Value::as_array)
    {
        for row in rows.iter().filter(|r| r.is_object()) {
            let id = row["id"].as_u64().unwrap_or(0);
            let (title, description) = ata_field(id);
            let original = row["name"].as_str().unwrap_or("SMART alanı");
            let name = if title.is_empty() { original } else { title };
            let raw = unsigned(&row["raw"]["value"])
                .or_else(|| text(&row["raw"]["string"]))
                .unwrap_or_else(|| "Bilinmiyor".into());
            let nonzero = unsigned(&row["raw"]["value"]).is_some_and(|v| v != "0");
            let level = if row["when_failed"] == "now" {
                "critical"
            } else if matches!(id, 5 | 10 | 184 | 187 | 196 | 197 | 198) && nonzero {
                "warning"
            } else if id == 199 && nonzero {
                "info"
            } else {
                "ok"
            };
            if level != "ok" {
                add(
                    &format!("ata-{id}"),
                    level,
                    name,
                    &format!("Ham değer: {raw}. {description}"),
                );
            }
            smart.push(SmartRow {
                id: id.to_string(),
                name: name.into(),
                original: original.into(),
                raw,
                value: row["value"].as_f64(),
                worst: row["worst"].as_f64(),
                threshold: row["thresh"].as_f64(),
                description: description.into(),
                level: level.into(),
            });
        }
    }
    let nvme_eui64 = s["nvme_namespaces"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|n| {
            let oui = n["eui64"]["oui"].as_u64()?;
            let ext = n["eui64"]["ext_id"].as_u64()?;
            (oui < (1 << 24) && ext < (1 << 40)).then(|| format!("{oui:06x}{ext:010x}"))
        })
        .collect();
    let nvme_nguid = s["nvme_namespaces"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|n| {
            if let Some(raw) = n["nguid"].as_str() {
                let low = raw.trim().to_ascii_lowercase();
                let stripped = low
                    .strip_prefix("nguid.")
                    .or_else(|| low.strip_prefix("eui."))
                    .unwrap_or(&low);
                let hex: String = stripped
                    .chars()
                    .filter(|c| !matches!(c, '-' | '_' | '.') && !c.is_ascii_whitespace())
                    .collect();
                (hex.len() == 32
                    && hex.bytes().all(|b| b.is_ascii_hexdigit())
                    && hex.bytes().any(|b| b != b'0'))
                .then_some(hex)
            } else if let Some(arr) = n["nguid"].as_array().filter(|a| a.len() == 16) {
                let mut hex = String::with_capacity(32);
                for item in arr {
                    let b = item.as_u64().filter(|v| *v <= 255)? as u8;
                    hex.push_str(&format!("{b:02x}"));
                }
                hex.bytes().any(|b| b != b'0').then_some(hex)
            } else {
                None
            }
        })
        .collect();
    let wwn = if let (Some(naa), Some(oui), Some(wid)) = (
        s["wwn"]["naa"].as_u64(),
        s["wwn"]["oui"].as_u64(),
        s["wwn"]["id"].as_u64(),
    ) {
        if naa < 16 && oui < (1 << 24) && wid < (1 << 36) {
            let val = (naa << 60) | (oui << 36) | wid;
            (val != 0).then(|| format!("{val:016x}"))
        } else {
            None
        }
    } else if let Some(raw) = s["wwn"].as_str() {
        let low = raw.trim().to_ascii_lowercase();
        let stripped = low
            .strip_prefix("naa.")
            .or_else(|| low.strip_prefix("eui."))
            .unwrap_or(&low);
        let hex: String = stripped
            .chars()
            .filter(|c| !matches!(c, '-' | '_' | '.') && !c.is_ascii_whitespace())
            .collect();
        (matches!(hex.len(), 16 | 32)
            && hex.bytes().all(|b| b.is_ascii_hexdigit())
            && hex.bytes().any(|b| b != b'0'))
        .then_some(hex)
    } else {
        None
    };
    let exit = s["smartctl"]["exit_status"].as_u64();
    let read_incomplete = exit.is_some_and(|code| code & 7 != 0);
    let dev_name = s["device"]["name"].as_str().unwrap_or("?");
    let read_warning = if read_incomplete {
        Some(format!(
            "{dev_name}: SMART okuması eksik (kod {}).",
            exit.unwrap_or(0)
        ))
    } else {
        None
    };
    Disk {
        id,
        stable_identity: stable,
        device: s["device"]["name"].as_str().unwrap_or("").into(),
        device_type: s["device"]["type"].as_str().unwrap_or("").into(),
        model: model.unwrap_or_else(|| "Model okunamadı".into()),
        serial,
        firmware: text(&s["firmware_version"]),
        kind: kind.into(),
        protocol,
        metrics,
        health: h,
        smart,
        alerts,
        capabilities: json!({"self_test": s.pointer("/ata_smart_data/capabilities/self_tests_supported") == Some(&json!(true)) || s.pointer("/nvme_optional_admin_commands/self_test") == Some(&json!(true)), "trim": s["trim"]["supported"], "logs": s["smart_support"]["available"]}),
        interface: s
            .pointer("/interface_speed/current/string")
            .and_then(text)
            .or_else(|| {
                s.pointer("/nvme_version/string")
                    .and_then(text)
                    .map(format_nvme_interface)
            })
            .or_else(|| s.pointer("/sata_version/string").and_then(text)),
        logical_block_size: s["logical_block_size"].as_u64(),
        physical_block_size: s["physical_block_size"].as_u64(),
        rotation_rate: s["rotation_rate"].as_u64(),
        nvme_eui64,
        nvme_nguid,
        wwn,
        source_time: s["local_time"]["time_t"].as_i64(),
        os_disk_number: None,
        os_serial: None,
        os_model: None,
        volumes: Vec::new(),
        bus_link,
        optimization: Value::Null,
        read_incomplete,
        read_warning,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_nvme_json(ver: &str) -> Value {
        json!({
            "model_name": "Test NVMe 512G",
            "serial_number": "SN123456",
            "device": { "name": "/dev/sdb", "type": "nvme", "protocol": "NVMe" },
            "smartctl": { "exit_status": 0 },
            "smart_status": { "passed": true },
            "nvme_version": { "string": ver },
            "user_capacity": { "bytes": 512_000_000_000u64 },
            "nvme_smart_health_information_log": {
                "critical_warning": 0,
                "temperature": 42,
                "available_spare": 100,
                "available_spare_threshold": 10,
                "percentage_used": 27,
                "data_units_written": 105_468_750u64,
                "data_units_read": 50_000_000u64,
                "media_errors": 0,
                "num_err_log_entries": 0
            }
        })
    }

    fn sample_hdd_json() -> Value {
        json!({
            "model_name": "Test HDD 1TB",
            "serial_number": "WD123456",
            "rotation_rate": 7200,
            "device": { "name": "/dev/sda", "type": "ata", "protocol": "ATA" },
            "smartctl": { "exit_status": 0 },
            "smart_status": { "passed": true },
            "interface_speed": { "current": { "string": "6.0 Gb/s", "units_per_second": 60 }, "max": { "string": "6.0 Gb/s", "units_per_second": 60 } },
            "temperature": { "current": 36 },
            "ata_smart_attributes": {
                "table": [
                    { "id": 5, "name": "Reallocated_Sector_Ct", "value": 200, "worst": 200, "thresh": 140, "when_failed": "", "raw": { "value": 0 } },
                    { "id": 7, "name": "Seek_Error_Rate", "value": 200, "worst": 200, "thresh": 0, "when_failed": "", "raw": { "value": 0 } },
                    { "id": 10, "name": "Spin_Retry_Count", "value": 100, "worst": 100, "thresh": 0, "when_failed": "", "raw": { "value": 0 } },
                    { "id": 196, "name": "Reallocated_Event_Count", "value": 200, "worst": 200, "thresh": 0, "when_failed": "", "raw": { "value": 0 } },
                    { "id": 197, "name": "Current_Pending_Sector", "value": 200, "worst": 200, "thresh": 0, "when_failed": "", "raw": { "value": 0 } },
                    { "id": 198, "name": "Offline_Uncorrectable", "value": 200, "worst": 200, "thresh": 0, "when_failed": "", "raw": { "value": 0 } }
                ]
            }
        })
    }

    #[test]
    fn nvme_temperature_uses_the_first_valid_live_reading() {
        for (current, log, expected) in [
            (json!("N/A"), json!(47), json!(47)),
            (Value::Null, json!(47), json!(47)),
            (json!(32), json!(47), json!(32)),
            (json!(0), json!(47), json!(0)),
            (json!("N/A"), Value::Null, Value::Null),
        ] {
            let mut snapshot = sample_nvme_json("1.4");
            snapshot["temperature"] = json!({ "current": current, "op_limit_max": 80 });
            snapshot["nvme_smart_health_information_log"]["temperature"] = log;
            assert_eq!(normalise(&snapshot).metrics["temperature_c"], expected);
        }
    }

    #[test]
    fn nvme_metrics_use_the_first_valid_source() {
        for (primary, backup, expected) in [
            (Some(json!("N/A")), json!(42), json!(42)),
            (None, json!(42), json!(42)),
            (Some(Value::Null), json!(42), json!(42)),
            (Some(json!(17)), json!(42), json!(17)),
            (Some(json!(0)), json!(42), json!(0)),
            (Some(json!("N/A")), json!(-1), Value::Null),
        ] {
            let mut snapshot = json!({
                "device": { "protocol": "NVMe" },
                "nvme_total_capacity": backup,
                "nvme_smart_health_information_log": {
                    "power_on_hours": backup,
                    "power_cycles": backup
                }
            });
            if let Some(value) = &primary {
                snapshot["user_capacity"]["bytes"] = value.clone();
                snapshot["power_on_time"]["hours"] = value.clone();
                snapshot["power_cycle_count"] = value.clone();
            }
            let metrics = normalise(&snapshot).metrics;
            for name in ["capacity_bytes", "power_on_hours", "power_cycles"] {
                assert_eq!(metrics[name], expected, "{name}: primary={primary:?}");
            }
        }
    }

    #[test]
    fn bare_nvme_interface_versions_are_prefixed_without_affecting_sata() {
        assert_eq!(
            normalise(&sample_nvme_json("1.3")).interface.as_deref(),
            Some("NVMe 1.3")
        );
        assert_eq!(
            normalise(&sample_nvme_json("1.4")).interface.as_deref(),
            Some("NVMe 1.4")
        );
        assert_eq!(
            normalise(&sample_nvme_json("2.0")).interface.as_deref(),
            Some("NVMe 2.0")
        );
        assert_eq!(
            normalise(&sample_nvme_json("NVMe 1.4"))
                .interface
                .as_deref(),
            Some("NVMe 1.4")
        );
        assert_eq!(
            normalise(&sample_hdd_json()).interface.as_deref(),
            Some("6.0 Gb/s")
        );
    }

    #[test]
    fn health_forecast_requires_at_least_two_samples_one_hour_apart() {
        let ssd = normalise(&sample_nvme_json("1.3"));
        assert_eq!(compute_health_forecast(&ssd, &[])["ready"], false);
        assert_eq!(
            compute_health_forecast(
                &ssd,
                &[json!({"time": "2026-10-21T06:00:00Z", "temperature_c": 42})]
            )["ready"],
            false
        );
        let too_close = vec![
            json!({"time": "2026-10-21T06:00:00Z", "written_bytes": "54000000000000"}),
            json!({"time": "2026-10-21T06:45:00Z", "written_bytes": "54010000000000"}),
        ];
        let fc = compute_health_forecast(&ssd, &too_close);
        assert_eq!(fc["ready"], false);
        assert!(fc["daily_written_gb"].is_null());
        assert!(fc["estimated_remaining_years"].is_null());
        assert!(fc["summary_tr"].as_str().unwrap().contains("1 saat"));
    }

    #[test]
    fn health_forecast_computes_ssd_daily_writes_and_remaining_years() {
        // percentage_used = 27 -> health.percent = 73; data_units_written = 105_468_750 -> 54_000 GB
        // gb_per_pct = 54_000 / 27 = 2_000 GB/%; remaining = 73 * 2_000 = 146_000 GB
        // 40 GB/day -> 146_000 / 40 / 365.25 ~= 10.0 years
        let ssd = normalise(&sample_nvme_json("1.3"));
        let history = vec![
            json!({
                "time": "2026-10-15T00:00:00Z",
                "temperature_c": 40,
                "written_bytes": "53800000000000",
                "health_percent": 73,
                "counters": { "media_errors": "0" }
            }),
            json!({
                "time": "2026-10-20T00:00:00Z",
                "temperature_c": 44,
                "written_bytes": "54000000000000",
                "health_percent": 73,
                "counters": { "media_errors": "0" }
            }),
        ];
        let fc = compute_health_forecast(&ssd, &history);
        assert_eq!(fc["ready"], true);
        assert_eq!(fc["daily_written_gb"], 40.0);
        assert_eq!(fc["estimated_remaining_years"], 10.0);
        assert_eq!(fc["temp_avg_7d"], 42.0);
        assert_eq!(fc["pending_delta_7d"], 0);
        assert_eq!(fc["reallocated_delta_7d"], 0);
        assert_eq!(fc["uncorrectable_delta_7d"], 0);
        assert_eq!(fc["risk_level"], "ok");
    }

    #[test]
    fn health_forecast_detects_hdd_7d_sector_growth_and_never_fabricates_ssd_years() {
        let hdd = normalise(&sample_hdd_json());
        let history = vec![
            json!({
                "time": "2026-10-18T10:00:00Z",
                "temperature_c": 36,
                "counters": { "5": "2", "197": "0", "198": "0" }
            }),
            json!({
                "time": "2026-10-21T10:00:00Z",
                "temperature_c": 38,
                "counters": { "5": "4", "197": "3", "198": "1" }
            }),
        ];
        let fc = compute_health_forecast(&hdd, &history);
        assert_eq!(fc["ready"], true);
        assert!(fc["estimated_remaining_years"].is_null());
        assert_eq!(fc["reallocated_delta_7d"], 2);
        assert_eq!(fc["pending_delta_7d"], 3);
        assert_eq!(fc["uncorrectable_delta_7d"], 1);
        assert_eq!(fc["temp_avg_7d"], 37.0);
        assert_eq!(fc["risk_level"], "critical");
        assert!(fc["advice_tr"].as_str().unwrap().contains("yedekleyin"));
    }

    #[test]
    fn health_forecast_flags_nvme_media_error_growth_and_handles_counter_reset() {
        let ssd = normalise(&sample_nvme_json("1.4"));
        let history = vec![
            json!({
                "time": "2026-10-20T00:00:00Z",
                "temperature_c": 45,
                "written_bytes": "60000000000000",
                "counters": { "media_errors": "1" }
            }),
            json!({
                "time": "2026-10-21T00:00:00Z",
                "temperature_c": 47,
                "written_bytes": "54000000000000",
                "counters": { "media_errors": "3" }
            }),
        ];
        let fc = compute_health_forecast(&ssd, &history);
        assert_eq!(fc["ready"], true);
        assert!(fc["daily_written_gb"].is_null());
        assert!(fc["estimated_remaining_years"].is_null());
        assert_eq!(fc["uncorrectable_delta_7d"], 2);
        assert_eq!(fc["risk_level"], "critical");
    }

    #[test]
    fn health_with_mode_handles_missing_critical_and_nvme_spare_edges() {
        assert_eq!(unsigned(&json!(42)).as_deref(), Some("42"));
        assert_eq!(unsigned(&json!(-1)), None);
        assert_eq!(unsigned(&json!("42")), None);

        assert_eq!(format_nvme_interface(" 1.4 ".into()), "NVMe 1.4");
        assert_eq!(format_nvme_interface("nvme 2.0".into()), "nvme 2.0");
        assert_eq!(format_nvme_interface("".into()), "");

        // Non-object smartctl header yields unknown.
        let malformed = json!({ "smartctl": "bad" });
        let hm = health_with_mode(&malformed, false);
        assert_eq!(hm.status, "unknown");
        assert_eq!(hm.percent, None);

        // NVMe available_spare below threshold forces failing/critical health.
        let mut critical_nvme = sample_nvme_json("1.4");
        critical_nvme["nvme_smart_health_information_log"]["critical_warning"] = json!(1);
        critical_nvme["nvme_smart_health_information_log"]["available_spare"] = json!(5);
        critical_nvme["smart_status"]["passed"] = json!(false);
        let h_crit = health_with_mode(&critical_nvme, true);
        assert_eq!(h_crit.status, "critical");

        // Healthy HDD returns 100% in both default and strict mode.
        let h_hdd = health_with_mode(&sample_hdd_json(), true);
        assert_eq!(h_hdd.status, "ok");
        assert_eq!(h_hdd.percent, Some(100));
    }
}
