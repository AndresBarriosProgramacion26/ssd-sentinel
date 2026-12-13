//! `smartctl` discovery and native NVMe/ATA IOCTL probing with UDisks2/helper fallbacks.

use crate::linux_priv;
use serde_json::{json, Value};
use std::path::PathBuf;

pub fn discover_smartctl() -> PathBuf {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let bundled = dir.join("smartmontools").join("smartctl");
            if bundled.is_file() {
                return bundled;
            }
            let sibling = dir.join("smartctl");
            if sibling.is_file() {
                return sibling;
            }
        }
    }
    linux_priv::find_trusted_binary(&["smartctl"]).unwrap_or_else(|| PathBuf::from("smartctl"))
}

pub fn meta_from_inventory_disk(disk: &Value) -> crate::nvme_ioctl::LinuxDiskMeta {
    let device_path = disk["device_path"].as_str().unwrap_or("").to_owned();
    let model = disk["nvme_model"]
        .as_str()
        .or_else(|| disk["model"].as_str())
        .map(str::to_owned);
    let serial = disk["nvme_serial"]
        .as_str()
        .or_else(|| disk["serial"].as_str())
        .map(str::to_owned);
    crate::nvme_ioctl::LinuxDiskMeta {
        device_path,
        model,
        serial,
        firmware: disk["firmware"].as_str().map(str::to_owned),
        disk_bytes: disk["disk_bytes"].as_u64(),
        rotational: disk["rotational"].as_u64(),
        bus_type: disk["bus_type"].as_u64(),
    }
}

/// Queries NVMe (`NVME_IOCTL_ADMIN_CMD`) or ATA (`SG_IO`) SMART telemetry natively for an
/// inventory disk entry, returning `Fallback` for USB/RAID bridges or unprivileged sessions.
pub fn query_native_smart_from_inventory(disk: &Value) -> crate::nvme_ioctl::NativeSmartProbe {
    let meta = meta_from_inventory_disk(disk);
    if meta.device_path.is_empty() {
        return crate::nvme_ioctl::NativeSmartProbe::Fallback(
            crate::nvme_ioctl::NativeFailure::new(
                crate::nvme_ioctl::NativeFallbackReason::InvalidDevice,
                "Inventory disk entry has no device_path.",
            ),
        );
    }
    let explicit_kind = match meta.bus_type {
        Some(17) => Some("nvme"),
        Some(11) => Some("sat"),
        _ => None,
    };
    crate::nvme_ioctl::query_native_smart(&meta.device_path, explicit_kind, &meta, false)
}

pub fn query_native_smart_for_disk(
    disk: &crate::model::Disk,
) -> crate::nvme_ioctl::NativeSmartProbe {
    let bus_type = if disk.protocol.as_deref() == Some("USB") {
        Some(7)
    } else if disk.protocol.as_deref() == Some("NVMe") {
        Some(17)
    } else if disk.protocol.as_deref() == Some("ATA") {
        Some(11)
    } else {
        None
    };
    let meta = crate::nvme_ioctl::LinuxDiskMeta {
        device_path: disk.device.clone(),
        model: Some(disk.model.clone()),
        serial: disk.serial.clone(),
        firmware: disk.firmware.clone(),
        disk_bytes: disk.metrics["capacity_bytes"].as_u64(),
        rotational: disk.rotation_rate.map(|r| u64::from(r > 0)),
        bus_type,
    };
    let kind = (!disk.device_type.is_empty()).then_some(disk.device_type.as_str());
    crate::nvme_ioctl::query_native_smart(&disk.device, kind, &meta, false)
}

pub fn query_native_nvme_logs(device: &str) -> Result<Value, String> {
    crate::nvme_ioctl::query_native_nvme_logs(device)
}

pub fn resolve_linux_disk_targets(inventory: &Value) -> Vec<(String, Option<String>)> {
    let mut out = Vec::new();
    for disk in inventory["disks"].as_array().into_iter().flatten() {
        if let Some(dev_path) = disk["device_path"].as_str() {
            let kind = match disk["bus_type"].as_u64() {
                Some(17) => Some("nvme".to_owned()),
                Some(7) => Some("sat".to_owned()),
                _ => None,
            };
            out.push((dev_path.to_owned(), kind));
        }
    }
    out
}

/// Builds honest `smartctl -j` fallback snapshots when neither `smartctl` nor UDisks2
/// can read SMART counters (e.g., inside restricted containers or unprivileged sandboxes).
/// Sets `exit_status = 2` so `model::normalise` marks `read_incomplete: true` & `health.percent: null`.
pub fn synthesize_sysfs_fallback_snapshots(inventory: &Value) -> Vec<Value> {
    let mut out = Vec::new();
    for disk in inventory["disks"].as_array().into_iter().flatten() {
        let Some(dev_path) = disk["device_path"].as_str() else {
            continue;
        };
        let model = disk["model"].as_str().unwrap_or("Linux Block Device");
        let serial = disk["serial"]
            .as_str()
            .or_else(|| disk["nvme_serial"].as_str());
        let cap = disk["disk_bytes"].as_u64();
        let bus_type = disk["bus_type"].as_u64().unwrap_or(0);
        let rot = disk["rotational"].as_u64();
        let (dev_type, proto) = match bus_type {
            17 => ("nvme", "NVMe"),
            7 => ("sat", "USB"),
            _ => ("sat", "ATA"),
        };
        out.push(json!({
            "model_name": model,
            "serial_number": serial,
            "rotation_rate": if bus_type == 17 { json!(0) } else { json!(rot) },
            "user_capacity": { "bytes": cap },
            "device": { "name": dev_path, "type": dev_type, "protocol": proto },
            "smartctl": { "exit_status": 2, "source": "sysfs_fallback" }
        }));
    }
    out
}
