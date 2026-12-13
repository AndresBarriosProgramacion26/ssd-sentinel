//! Automatic USB-SATA / USB-NVMe `smartctl -d` bridge probing and SQLite probe caching.

use crate::{process, store::Store};
use serde_json::{json, Value};
use std::sync::Mutex;

/// Ordered USB bridge `-d` device types probed when `smartctl` reports an unknown USB bridge or
/// fails to identify a USB enclosure automatically.
pub const USB_BRIDGE_PROBE_TYPES: &[&str] = &[
    "sat",
    "sat,12",
    "sntjmicron",
    "sntrealtek",
    "sntasmedia",
    "usbjmicron",
    "usbcypress",
    "usbsunplus",
];

pub const DEFAULT_CACHE_TTL_SECS: i64 = 30 * 86_400;

#[derive(Clone, Debug, Default)]
pub struct UsbProbeTarget {
    pub device_path: String,
    pub is_usb: bool,
    pub usb_id: String,
    pub serial: String,
    pub model: String,
    pub cache_key: String,
}

impl UsbProbeTarget {
    pub fn new(
        device_path: &str,
        is_usb: bool,
        usb_id: Option<&str>,
        serial: Option<&str>,
        model: Option<&str>,
    ) -> Self {
        let usb_id_clean = usb_id.map(str::trim).unwrap_or("").to_owned();
        let serial_clean = serial.map(str::trim).unwrap_or("").to_owned();
        let model_clean = model.map(str::trim).unwrap_or("").to_owned();
        let cache_key = build_cache_key(
            device_path,
            (!usb_id_clean.is_empty()).then_some(usb_id_clean.as_str()),
            (!serial_clean.is_empty()).then_some(serial_clean.as_str()),
            (!model_clean.is_empty()).then_some(model_clean.as_str()),
        );
        Self {
            device_path: device_path.to_owned(),
            is_usb,
            usb_id: usb_id_clean,
            serial: serial_clean,
            model: model_clean,
            cache_key,
        }
    }
}

pub fn build_cache_key(
    device_path: &str,
    usb_id: Option<&str>,
    serial: Option<&str>,
    model: Option<&str>,
) -> String {
    match (usb_id, serial, model) {
        (Some(u), Some(s), _) if !u.is_empty() && !s.is_empty() => format!("usb:{u}:{s}"),
        (Some(u), _, Some(m)) if !u.is_empty() && !m.is_empty() => {
            format!("usb:{u}:{m}:{device_path}")
        }
        (Some(u), _, _) if !u.is_empty() => format!("usb:{u}:{device_path}"),
        _ => format!("dev:{device_path}"),
    }
}

pub trait SmartProbeRunner {
    fn run_smart(&self, device: &str, device_type: Option<&str>) -> Result<Value, String>;
}

fn contains_any_ci(haystack: &str, needles: &[&str]) -> bool {
    let lower = haystack.to_ascii_lowercase();
    needles.iter().any(|n| lower.contains(n))
}

fn is_permission_or_missing_binary_error(msg: &str) -> bool {
    contains_any_ci(
        msg,
        &[
            "permission denied",
            "operation not permitted",
            "access is denied",
            "no such file or directory",
            "cannot find the file",
        ],
    )
}

fn mentions_usb_bridge_error(msg: &str) -> bool {
    contains_any_ci(
        msg,
        &[
            "unknown usb bridge",
            "please specify device type",
            "-d option",
            "unable to detect device type",
            "unsupported usb",
            "scsi error",
        ],
    )
}

fn smartctl_messages_text(snap: &Value) -> String {
    snap.pointer("/smartctl/messages")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|m| m["string"].as_str())
                .collect::<Vec<_>>()
                .join(" ")
        })
        .unwrap_or_default()
}

pub fn has_unknown_bridge_message(snap: &Value) -> bool {
    mentions_usb_bridge_error(&smartctl_messages_text(snap))
}

pub fn is_usable_smart_snapshot(snap: &Value) -> bool {
    let exit = snap["smartctl"]["exit_status"].as_u64().unwrap_or(7);
    if exit & 3 != 0 || has_unknown_bridge_message(snap) {
        return false;
    }
    let has_model = snap["model_name"]
        .as_str()
        .is_some_and(|s| !s.trim().is_empty());
    let has_ata = snap
        .pointer("/ata_smart_attributes/table")
        .and_then(Value::as_array)
        .is_some_and(|a| !a.is_empty());
    let has_nvme = snap
        .get("nvme_smart_health_information_log")
        .is_some_and(Value::is_object);
    let has_status = snap.pointer("/smart_status/passed").is_some();
    (exit & 7 == 0 && (has_ata || has_nvme || has_status)) || (has_model && (has_ata || has_nvme))
}

/// Determines whether `probe_usb_bridge_with_store` should try ordered `-d` bridge types after
/// an initial `smartctl` attempt failed or returned unusable SMART telemetry.
pub fn should_probe_usb_bridge(is_usb: bool, initial_res: &Result<Value, String>) -> bool {
    match initial_res {
        Err(err) => {
            if err == process::CANCELLED || is_permission_or_missing_binary_error(err) {
                return false;
            }
            is_usb || mentions_usb_bridge_error(err)
        }
        Ok(snap) => {
            if is_usable_smart_snapshot(snap) {
                return false;
            }
            let msgs = smartctl_messages_text(snap);
            if is_permission_or_missing_binary_error(&msgs) {
                return false;
            }
            is_usb || mentions_usb_bridge_error(&msgs)
        }
    }
}

fn stamp_probe_metadata(mut snap: Value, device: &str, bridge: &str) -> Value {
    if !snap["device"].is_object() {
        snap["device"] = json!({});
    }
    snap["device"]["name"] = json!(device);
    snap["device"]["type"] = json!(bridge);
    snap
}

/// Attempts cached `-d` first, invalidates stale SQLite entries on failure, then probes
/// `USB_BRIDGE_PROBE_TYPES` in order (skipping `initial_kind` and any invalidated cache entry).
/// Never holds the `Store` mutex across `runner.run_smart` calls.
pub fn probe_usb_bridge_with_store(
    store: &Mutex<Store>,
    target: &UsbProbeTarget,
    initial_kind: Option<&str>,
    ttl_secs: i64,
    runner: &dyn SmartProbeRunner,
) -> Result<Option<(Value, String)>, String> {
    let cached = {
        let mut guard = store.lock().unwrap_or_else(|e| e.into_inner());
        guard
            .get_usb_bridge_probe(&target.cache_key, ttl_secs)
            .ok()
            .flatten()
    };

    let mut failed_cached: Option<String> = None;
    if let Some(cached_type) = cached {
        let cached_matches_initial = initial_kind == Some(cached_type.as_str());
        if !cached_matches_initial {
            match runner.run_smart(&target.device_path, Some(&cached_type)) {
                Ok(snap) if is_usable_smart_snapshot(&snap) => {
                    return Ok(Some((
                        stamp_probe_metadata(snap, &target.device_path, &cached_type),
                        cached_type,
                    )));
                }
                Err(e) if e == process::CANCELLED => return Err(process::CANCELLED.into()),
                _ => {
                    failed_cached = Some(cached_type);
                }
            }
        } else {
            failed_cached = Some(cached_type);
        }
    }

    if failed_cached.is_some() {
        let mut guard = store.lock().unwrap_or_else(|e| e.into_inner());
        let _ = guard.delete_usb_bridge_probe(&target.cache_key);
    }

    for &bridge in USB_BRIDGE_PROBE_TYPES {
        if initial_kind == Some(bridge) || failed_cached.as_deref() == Some(bridge) {
            continue;
        }
        match runner.run_smart(&target.device_path, Some(bridge)) {
            Ok(snap) if is_usable_smart_snapshot(&snap) => {
                {
                    let mut guard = store.lock().unwrap_or_else(|e| e.into_inner());
                    let _ = guard.save_usb_bridge_probe(
                        &target.cache_key,
                        &target.device_path,
                        bridge,
                        &target.usb_id,
                    );
                }
                return Ok(Some((
                    stamp_probe_metadata(snap, &target.device_path, bridge),
                    bridge.to_owned(),
                )));
            }
            Err(e) if e == process::CANCELLED => return Err(process::CANCELLED.into()),
            _ => continue,
        }
    }

    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    struct MockSmartRunner {
        calls: RefCell<Vec<(String, Option<String>)>>,
        winner: Option<&'static str>,
    }

    impl MockSmartRunner {
        fn new(winner: Option<&'static str>) -> Self {
            Self {
                calls: RefCell::new(Vec::new()),
                winner,
            }
        }
    }

    impl SmartProbeRunner for MockSmartRunner {
        fn run_smart(&self, device: &str, device_type: Option<&str>) -> Result<Value, String> {
            self.calls
                .borrow_mut()
                .push((device.to_owned(), device_type.map(str::to_owned)));
            if self.winner == device_type {
                Ok(json!({
                    "model_name": "USB NVMe Enclosure",
                    "serial_number": "USB-SN-99",
                    "smartctl": { "exit_status": 0 },
                    "smart_status": { "passed": true },
                    "nvme_smart_health_information_log": { "temperature": 39 }
                }))
            } else {
                Ok(json!({
                    "smartctl": {
                        "exit_status": 2,
                        "messages": [{ "string": "Unknown USB bridge [0x0bda:0x9210]" }]
                    }
                }))
            }
        }
    }

    #[test]
    fn usb_bridge_probes_in_order_caches_winner_and_invalidates_stale_entry() {
        let dir = tempfile::tempdir().unwrap();
        let store = Mutex::new(Store::open(&dir.path().join("bridge.sqlite3")).unwrap());
        let target = UsbProbeTarget::new(
            "/dev/sdb",
            true,
            Some("0bda:9210"),
            Some("USB-SN-99"),
            Some("USB NVMe"),
        );
        assert_eq!(target.cache_key, "usb:0bda:9210:USB-SN-99");

        // 1. Cold cache with initial kind "sat" already failed -> probes sat,12 -> sntjmicron -> sntrealtek (winner)
        let runner1 = MockSmartRunner::new(Some("sntrealtek"));
        let res1 = probe_usb_bridge_with_store(
            &store,
            &target,
            Some("sat"),
            DEFAULT_CACHE_TTL_SECS,
            &runner1,
        )
        .unwrap()
        .unwrap();
        assert_eq!(res1.1, "sntrealtek");
        assert_eq!(res1.0["device"]["type"], "sntrealtek");
        let tried1: Vec<Option<String>> = runner1
            .calls
            .borrow()
            .iter()
            .map(|(_, k)| k.clone())
            .collect();
        assert_eq!(
            tried1,
            vec![
                Some("sat,12".into()),
                Some("sntjmicron".into()),
                Some("sntrealtek".into()),
            ]
        );

        // 2. Warm cache hit -> single call with cached "sntrealtek"
        let runner2 = MockSmartRunner::new(Some("sntrealtek"));
        let res2 = probe_usb_bridge_with_store(
            &store,
            &target,
            Some("sat"),
            DEFAULT_CACHE_TTL_SECS,
            &runner2,
        )
        .unwrap()
        .unwrap();
        assert_eq!(res2.1, "sntrealtek");
        assert_eq!(runner2.calls.borrow().len(), 1);

        // 3. Cached bridge stops working (e.g., firmware/enclosure changed to sntasmedia) -> invalidates and updates
        let runner3 = MockSmartRunner::new(Some("sntasmedia"));
        let res3 = probe_usb_bridge_with_store(
            &store,
            &target,
            Some("sat"),
            DEFAULT_CACHE_TTL_SECS,
            &runner3,
        )
        .unwrap()
        .unwrap();
        assert_eq!(res3.1, "sntasmedia");
        let tried3: Vec<Option<String>> = runner3
            .calls
            .borrow()
            .iter()
            .map(|(_, k)| k.clone())
            .collect();
        assert_eq!(
            tried3,
            vec![
                Some("sntrealtek".into()), // cached try first (failed)
                Some("sat,12".into()),
                Some("sntjmicron".into()),
                Some("sntasmedia".into()),
            ]
        );
        assert_eq!(
            store
                .lock()
                .unwrap()
                .get_usb_bridge_probe(&target.cache_key, DEFAULT_CACHE_TTL_SECS)
                .unwrap()
                .as_deref(),
            Some("sntasmedia")
        );

        // 4. Unsupported bridge -> returns None cleanly and invalidates stale cache
        let runner4 = MockSmartRunner::new(None);
        let res4 =
            probe_usb_bridge_with_store(&store, &target, None, DEFAULT_CACHE_TTL_SECS, &runner4)
                .unwrap();
        assert!(res4.is_none());
        assert_eq!(
            store
                .lock()
                .unwrap()
                .get_usb_bridge_probe(&target.cache_key, DEFAULT_CACHE_TTL_SECS)
                .unwrap(),
            None
        );
    }

    #[test]
    fn should_probe_ignores_permissions_and_healthy_drives() {
        let ok = Ok(json!({
            "model_name": "Healthy SSD",
            "smartctl": { "exit_status": 0 },
            "smart_status": { "passed": true }
        }));
        assert!(!should_probe_usb_bridge(true, &ok));

        let perm_err = Err("smartctl exit 2: Permission denied".to_owned());
        assert!(!should_probe_usb_bridge(true, &perm_err));

        let bridge_err = Err(
            "Unknown USB bridge [0x152d:0x0583]; please specify device type with the -d option"
                .to_owned(),
        );
        assert!(should_probe_usb_bridge(false, &bridge_err));

        let usb_incomplete = Ok(json!({
            "smartctl": { "exit_status": 2 }
        }));
        assert!(should_probe_usb_bridge(true, &usb_incomplete));
        assert!(!should_probe_usb_bridge(false, &usb_incomplete));
    }

    #[test]
    fn cache_key_hierarchy_and_snapshot_usability_checks() {
        assert_eq!(
            build_cache_key("/dev/sdb", Some("0bda:9210"), Some("SN1"), Some("M1")),
            "usb:0bda:9210:SN1"
        );
        assert_eq!(
            build_cache_key("/dev/sdb", Some("0bda:9210"), None, Some("Bridge")),
            "usb:0bda:9210:Bridge:/dev/sdb"
        );
        assert_eq!(
            build_cache_key("/dev/sdb", Some("0bda:9210"), None, None),
            "usb:0bda:9210:/dev/sdb"
        );
        assert_eq!(
            build_cache_key("/dev/sdb", None, Some("SN1"), None),
            "dev:/dev/sdb"
        );

        let trimmed = UsbProbeTarget::new(
            "/dev/sdc",
            true,
            Some(" 152d:0583 "),
            Some("  "),
            Some(" JMicron "),
        );
        assert_eq!(trimmed.cache_key, "usb:152d:0583:JMicron:/dev/sdc");

        let bad_bridge = json!({
            "model_name": "Box",
            "smartctl": {
                "exit_status": 0,
                "messages": [{ "string": "Unable to detect device type" }]
            },
            "nvme_smart_health_information_log": { "temperature": 40 }
        });
        assert!(has_unknown_bridge_message(&bad_bridge));
        assert!(!is_usable_smart_snapshot(&bad_bridge));

        let usable_ata = json!({
            "model_name": "Crucial MX500",
            "smartctl": { "exit_status": 4 },
            "ata_smart_attributes": { "table": [{ "id": 5 }] }
        });
        assert!(is_usable_smart_snapshot(&usable_ata));
    }

    #[test]
    fn stamp_probe_metadata_cancellation_permission_messages_and_exit_bits() {
        let missing_dev = stamp_probe_metadata(json!({}), "/dev/sde", "sat");
        assert_eq!(missing_dev["device"]["name"], "/dev/sde");
        assert_eq!(missing_dev["device"]["type"], "sat");

        let null_dev = stamp_probe_metadata(json!({ "device": null }), "/dev/sdf", "sntrealtek");
        assert_eq!(null_dev["device"]["name"], "/dev/sdf");
        assert_eq!(null_dev["device"]["type"], "sntrealtek");

        let cancelled_err: Result<Value, String> = Err(process::CANCELLED.into());
        assert!(!should_probe_usb_bridge(true, &cancelled_err));

        let perm_msg = Ok(json!({
            "smartctl": {
                "exit_status": 2,
                "messages": [{ "string": "Open device failed: Permission denied" }]
            }
        }));
        assert!(!should_probe_usb_bridge(true, &perm_msg));

        let scsi_msg = Ok(json!({
            "smartctl": {
                "exit_status": 2,
                "messages": [{ "string": "Read capacity failed: SCSI error" }]
            }
        }));
        assert!(should_probe_usb_bridge(false, &scsi_msg));

        for bad_exit in [1u64, 2, 3] {
            let snap = json!({
                "model_name": "External SSD",
                "smartctl": { "exit_status": bad_exit },
                "nvme_smart_health_information_log": { "temperature": 35 }
            });
            assert!(!is_usable_smart_snapshot(&snap));
        }

        let clean_status_only = json!({
            "smartctl": { "exit_status": 0 },
            "smart_status": { "passed": true }
        });
        assert!(is_usable_smart_snapshot(&clean_status_only));

        let exit4_no_model = json!({
            "smartctl": { "exit_status": 4 },
            "ata_smart_attributes": { "table": [{ "id": 5 }] }
        });
        assert!(!is_usable_smart_snapshot(&exit4_no_model));
    }
}
