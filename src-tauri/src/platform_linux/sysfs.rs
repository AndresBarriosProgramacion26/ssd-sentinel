//! Sysfs topology, PCIe link speed/width, scheduler, and host memory/platform probes on Linux.

use super::parsers::{parse_pcie_gen, parse_scheduler_str};
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    ffi::CString,
    fs,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
};

pub(super) fn read_trimmed(path: &Path) -> Option<String> {
    fs::read_to_string(path)
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

pub(super) fn read_u64(path: &Path) -> Option<u64> {
    read_trimmed(path)?.parse::<u64>().ok()
}

pub(super) fn timespec_to_ns(sec: i64, nsec: i64) -> u64 {
    if sec < 0 || nsec < 0 {
        return 0;
    }
    (sec as u64)
        .saturating_mul(1_000_000_000)
        .saturating_add(nsec as u64)
}

pub fn monotonic_ns() -> u64 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    let rc = unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    if rc != 0 {
        return 0;
    }
    #[allow(clippy::useless_conversion)]
    timespec_to_ns(i64::from(ts.tv_sec), i64::from(ts.tv_nsec))
}

pub fn statvfs_bytes(path: &Path) -> Option<(u64, u64)> {
    let c_path = CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut vfs: libc::statvfs = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::statvfs(c_path.as_ptr(), &mut vfs) };
    if rc != 0 {
        return None;
    }
    let block = if vfs.f_frsize > 0 {
        vfs.f_frsize as u64
    } else {
        vfs.f_bsize as u64
    };
    let total = (vfs.f_blocks as u64).saturating_mul(block);
    let free = (vfs.f_bavail as u64).saturating_mul(block);
    Some((total, free))
}

pub(super) fn read_symlink_map(dir: &Path) -> HashMap<String, Vec<String>> {
    let mut map: HashMap<String, Vec<String>> = HashMap::new();
    let Ok(entries) = fs::read_dir(dir) else {
        return map;
    };
    for entry in entries.filter_map(Result::ok) {
        let link_name = entry.file_name().to_string_lossy().into_owned();
        if let Ok(resolved) = fs::canonicalize(entry.path()) {
            let target = resolved.to_string_lossy().into_owned();
            map.entry(target).or_default().push(link_name);
        }
    }
    map
}

pub(super) fn resolve_dm_parent_disks(
    sys_block_name: &str,
    phys_set: &HashSet<String>,
    part_to_disk: &HashMap<String, String>,
    visited: &mut HashSet<String>,
) -> Vec<String> {
    if !visited.insert(sys_block_name.to_owned()) {
        return Vec::new();
    }
    if phys_set.contains(sys_block_name) {
        return vec![sys_block_name.to_owned()];
    }
    if let Some(parent) = part_to_disk.get(sys_block_name) {
        return vec![parent.clone()];
    }
    let slaves_dir = Path::new("/sys/block").join(sys_block_name).join("slaves");
    let Ok(entries) = fs::read_dir(slaves_dir) else {
        return Vec::new();
    };
    let mut parents = Vec::new();
    for entry in entries.filter_map(Result::ok) {
        let slave_name = entry.file_name().to_string_lossy().into_owned();
        for p in resolve_dm_parent_disks(&slave_name, phys_set, part_to_disk, visited) {
            if !parents.contains(&p) {
                parents.push(p);
            }
        }
    }
    parents
}

pub(super) fn find_pcie_info(block_dir: &Path) -> Value {
    // Walk /sys/block/<dev>/device and parent dirs (up to 3 levels) looking for PCIe link attributes.
    let start = block_dir.join("device");
    let mut cur = fs::canonicalize(start).ok();
    for _ in 0..4 {
        let Some(dir) = cur else {
            break;
        };
        let cur_spd = read_trimmed(&dir.join("current_link_speed"));
        let max_spd = read_trimmed(&dir.join("max_link_speed"));
        let cur_w = read_u64(&dir.join("current_link_width"));
        let max_w = read_u64(&dir.join("max_link_width"));
        if let (Some(cs), Some(ms), Some(cw), Some(mw)) = (cur_spd, max_spd, cur_w, max_w) {
            if let (Some(cg), Some(mg)) = (parse_pcie_gen(&cs), parse_pcie_gen(&ms)) {
                return json!({
                    "current_gen": cg,
                    "max_gen": mg,
                    "current_width": cw,
                    "max_width": mw
                });
            }
        }
        cur = dir.parent().map(Path::to_path_buf);
    }
    Value::Null
}

pub(super) fn read_nvme_serial_and_model(
    block_name: &str,
    block_dir: &Path,
) -> (Option<String>, Option<String>) {
    let mut serial = read_trimmed(&block_dir.join("device/serial"));
    let mut model = read_trimmed(&block_dir.join("device/model"));
    if serial.is_some() && model.is_some() {
        return (serial, model);
    }
    // Check /sys/class/nvme/nvmeX for nvmeXnY
    if let Some(rest) = block_name.strip_prefix("nvme") {
        if let Some(ctrl_idx) = rest.split('n').next() {
            let ctrl_dir = PathBuf::from(format!("/sys/class/nvme/nvme{ctrl_idx}"));
            if serial.is_none() {
                serial = read_trimmed(&ctrl_dir.join("serial"));
            }
            if model.is_none() {
                model = read_trimmed(&ctrl_dir.join("model"));
            }
        }
    }
    (serial, model)
}

pub(super) fn detect_bus_type(block_name: &str, block_dir: &Path) -> u64 {
    if block_name.starts_with("nvme") {
        return 17; // NVMe
    }
    if let Ok(resolved) = fs::canonicalize(block_dir.join("device")) {
        let s = resolved.to_string_lossy();
        if s.contains("/usb") {
            return 7; // USB
        }
        if s.contains("/nvme") {
            return 17;
        }
        if s.contains("/ata") {
            return 11; // SATA/ATA
        }
        if s.contains("/mmc") || s.contains("/virtio") {
            return 8; // RAID/MMC/Virtio
        }
    }
    let transport = read_trimmed(&block_dir.join("device/transport"));
    if transport.as_deref() == Some("nvme") {
        17
    } else if block_name.starts_with("sd") {
        11
    } else {
        1
    }
}

pub(super) fn detect_usb_id(block_dir: &Path) -> Option<String> {
    let resolved = fs::canonicalize(block_dir.join("device")).ok()?;
    let mut cur = Some(resolved.as_path());
    while let Some(dir) = cur {
        let vid = read_trimmed(&dir.join("idVendor"));
        let pid = read_trimmed(&dir.join("idProduct"));
        if let (Some(v), Some(p)) = (vid, pid) {
            return Some(format!(
                "{}:{}",
                v.to_ascii_lowercase(),
                p.to_ascii_lowercase()
            ));
        }
        cur = dir.parent();
    }
    None
}

pub(super) fn read_os_release_pretty() -> Option<String> {
    let txt = fs::read_to_string("/etc/os-release").ok()?;
    for line in txt.lines() {
        if let Some(val) = line.strip_prefix("PRETTY_NAME=") {
            return Some(val.trim_matches(['"', '\'']).trim().to_owned());
        }
    }
    None
}

pub(super) fn detect_display_server() -> &'static str {
    if std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty())
        || std::env::var("XDG_SESSION_TYPE").is_ok_and(|v| v.eq_ignore_ascii_case("wayland"))
    {
        "wayland"
    } else if std::env::var_os("DISPLAY").is_some_and(|v| !v.is_empty())
        || std::env::var("XDG_SESSION_TYPE").is_ok_and(|v| v.eq_ignore_ascii_case("x11"))
    {
        "x11"
    } else {
        "headless"
    }
}

pub(super) fn autostart_desktop_path() -> Option<PathBuf> {
    let config_home = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .filter(|v| !v.is_empty())
                .map(|h| PathBuf::from(h).join(".config"))
        })?;
    Some(config_home.join("autostart").join("ssd-sentinel.desktop"))
}

pub fn check_fstrim_timer_enabled() -> Option<bool> {
    let candidates = [
        "/etc/systemd/system/timers.target.wants/fstrim.timer",
        "/usr/lib/systemd/system/timers.target.wants/fstrim.timer",
        "/lib/systemd/system/timers.target.wants/fstrim.timer",
    ];
    for c in candidates {
        if Path::new(c).exists() {
            return Some(true);
        }
    }
    if Path::new("/run/systemd/system").is_dir() {
        return Some(false);
    }
    None
}

pub fn read_pcie_aspm_policy() -> (Option<u64>, Option<String>) {
    let Some(raw) = read_trimmed(Path::new("/sys/module/pcie_aspm/parameters/policy")) else {
        return (None, None);
    };
    let (active, _) = parse_scheduler_str(&raw);
    let code = active.as_deref().map(|a| match a {
        "performance" => 0,
        "default" => 1,
        "powersave" | "powersupersave" => 2,
        _ => 1,
    });
    (code, active)
}

pub fn read_swappiness() -> Option<u64> {
    read_u64(Path::new("/proc/sys/vm/swappiness"))
}

pub fn read_total_swap_bytes() -> Option<u64> {
    let txt = fs::read_to_string("/proc/swaps").ok()?;
    let mut total_kib = 0u64;
    for line in txt.lines().skip(1) {
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() >= 3 {
            if let Ok(kb) = cols[2].parse::<u64>() {
                total_kib = total_kib.saturating_add(kb);
            }
        }
    }
    (total_kib > 0).then_some(total_kib.saturating_mul(1024))
}
