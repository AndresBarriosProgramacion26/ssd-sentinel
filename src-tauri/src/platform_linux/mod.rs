//! Pure-Rust Linux hardware inventory, `/proc/diskstats` performance telemetry,
//! `/proc/self/mountinfo` volume mapping, PCIe link detection, and FITRIM helpers.
//!
//! Zero subprocess forks for inventory & performance monitoring: reads directly from
//! `/sys/block`, `/sys/class/nvme`, `/proc/self/mountinfo`, `/proc/diskstats`, and `statvfs`.

use crate::process;
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs,
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
};

mod mounts;
mod native;
mod parsers;
mod perf;
mod sysfs;

pub use mounts::{
    disk_partition_spans, fiemap_extents, fstrim_volume, is_block_device_rotational,
    mount_is_read_only, mounted_volumes, overlapping_mounts_for_disk_range, ranges_overlap,
    volume_disk_span,
};
pub use native::{
    discover_smartctl, meta_from_inventory_disk, query_native_nvme_logs,
    query_native_smart_for_disk, query_native_smart_from_inventory, resolve_linux_disk_targets,
    synthesize_sysfs_fallback_snapshots,
};
use parsers::{is_local_real_fs, is_physical_block_name};
pub use parsers::{
    parse_diskstats_str, parse_mountinfo_str, parse_pcie_gen, parse_scheduler_str,
    unescape_udev_label, DiskStatRow, MountEntry,
};
pub use perf::performance;
use sysfs::{
    autostart_desktop_path, detect_bus_type, detect_display_server, detect_usb_id, find_pcie_info,
    read_nvme_serial_and_model, read_os_release_pretty, read_symlink_map, read_trimmed, read_u64,
    resolve_dm_parent_disks,
};
pub use sysfs::{
    check_fstrim_timer_enabled, monotonic_ns, read_pcie_aspm_policy, read_swappiness,
    read_total_swap_bytes, statvfs_bytes,
};

pub fn inventory(cancel: &AtomicBool) -> Result<Value, String> {
    if cancel.load(Ordering::SeqCst) {
        return Err(process::CANCELLED.into());
    }

    let mut block_names: Vec<String> = Vec::new();
    if let Ok(entries) = fs::read_dir("/sys/block") {
        for entry in entries.filter_map(Result::ok) {
            let name = entry.file_name().to_string_lossy().into_owned();
            if is_physical_block_name(&name) {
                let sz = read_u64(&entry.path().join("size")).unwrap_or(0);
                if sz > 0 {
                    block_names.push(name);
                }
            }
        }
    }
    block_names.sort();

    let phys_set: HashSet<String> = block_names.iter().cloned().collect();
    let mut majmin_to_disk: HashMap<String, String> = HashMap::new();
    let mut devpath_to_disk: HashMap<String, String> = HashMap::new();
    let mut part_to_disk: HashMap<String, String> = HashMap::new();

    for name in &block_names {
        let bdir = Path::new("/sys/block").join(name);
        if let Some(mm) = read_trimmed(&bdir.join("dev")) {
            majmin_to_disk.insert(mm, name.clone());
        }
        devpath_to_disk.insert(format!("/dev/{name}"), name.clone());
        if let Ok(subs) = fs::read_dir(&bdir) {
            for sub in subs.filter_map(Result::ok) {
                let sub_path = sub.path();
                if sub_path.join("partition").is_file() {
                    let pname = sub.file_name().to_string_lossy().into_owned();
                    part_to_disk.insert(pname.clone(), name.clone());
                    devpath_to_disk.insert(format!("/dev/{pname}"), name.clone());
                    if let Some(mm) = read_trimmed(&sub_path.join("dev")) {
                        majmin_to_disk.insert(mm, name.clone());
                    }
                }
            }
        }
    }

    // Resolve device-mapper / mdraid nodes (LUKS, LVM, MD) back to physical disks
    if let Ok(entries) = fs::read_dir("/sys/block") {
        for entry in entries.filter_map(Result::ok) {
            let name = entry.file_name().to_string_lossy().into_owned();
            if phys_set.contains(&name) || (!name.starts_with("dm-") && !name.starts_with("md")) {
                continue;
            }
            let mut visited = HashSet::new();
            let parents = resolve_dm_parent_disks(&name, &phys_set, &part_to_disk, &mut visited);
            if parents.len() == 1 {
                let parent = &parents[0];
                if let Some(mm) = read_trimmed(&entry.path().join("dev")) {
                    majmin_to_disk.insert(mm, parent.clone());
                }
                devpath_to_disk.insert(format!("/dev/{name}"), parent.clone());
            }
        }
    }

    let by_id_map = read_symlink_map(Path::new("/dev/disk/by-id"));
    let by_label_map = read_symlink_map(Path::new("/dev/disk/by-label"));

    let mountinfo_txt = fs::read_to_string("/proc/self/mountinfo").unwrap_or_default();
    let mounts = parse_mountinfo_str(&mountinfo_txt);
    let mut has_discard_mount = false;
    let mut volumes_by_disk: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    let mut seen_mount_keys: HashSet<(String, String)> = HashSet::new();

    for m in &mounts {
        if m.options
            .split(',')
            .any(|o| o == "discard" || o.starts_with("discard="))
        {
            has_discard_mount = true;
        }
        if !is_local_real_fs(&m.fstype) {
            continue;
        }
        // Skip internal container/snap runtime mounts
        if m.mount_point.starts_with("/var/lib/docker/")
            || m.mount_point.starts_with("/var/lib/containers/")
            || m.mount_point.starts_with("/run/docker/")
            || m.mount_point.starts_with("/snap/")
        {
            continue;
        }
        let disk_name = majmin_to_disk
            .get(&m.major_minor)
            .cloned()
            .or_else(|| devpath_to_disk.get(&m.source).cloned())
            .or_else(|| {
                fs::canonicalize(&m.source).ok().and_then(|c| {
                    let s = c.to_string_lossy().into_owned();
                    devpath_to_disk.get(&s).cloned()
                })
            });
        let Some(disk_name) = disk_name else {
            continue;
        };
        let dedup_key = (m.major_minor.clone(), m.fs_root.clone());
        if !seen_mount_keys.insert(dedup_key) {
            continue;
        }
        let Some((size_bytes, free_bytes)) = statvfs_bytes(Path::new(&m.mount_point)) else {
            continue;
        };
        let canonical_src = fs::canonicalize(&m.source)
            .ok()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|| m.source.clone());
        let label = by_label_map
            .get(&canonical_src)
            .and_then(|v| v.first())
            .map(|s| unescape_udev_label(s))
            .or_else(|| {
                if m.mount_point == "/" {
                    Some("Root".to_owned())
                } else {
                    Path::new(&m.mount_point)
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                }
            });
        let is_ro = m.options.split(',').any(|o| o == "ro");
        volumes_by_disk.entry(disk_name).or_default().push(json!({
            "letter": m.mount_point,
            "mount_point": m.mount_point,
            "device": canonical_src,
            "label": label,
            "filesystem": m.fstype.to_ascii_uppercase(),
            "size_bytes": size_bytes,
            "free_bytes": free_bytes,
            "read_only": is_ro,
        }));
    }

    let mut out_disks = Vec::with_capacity(block_names.len());
    for (idx, name) in block_names.into_iter().enumerate() {
        if cancel.load(Ordering::SeqCst) {
            return Err(process::CANCELLED.into());
        }
        let bdir = Path::new("/sys/block").join(&name);
        let dev_path = format!("/dev/{name}");
        let disk_bytes = read_u64(&bdir.join("size")).map(|s| s.saturating_mul(512));
        let rotational = read_u64(&bdir.join("queue/rotational"));
        let vendor = read_trimmed(&bdir.join("device/vendor")).unwrap_or_default();
        let raw_model = read_trimmed(&bdir.join("device/model")).unwrap_or_default();
        let (nvme_serial, nvme_model) = read_nvme_serial_and_model(&name, &bdir);
        let model = if !raw_model.is_empty() {
            if !vendor.is_empty()
                && !raw_model
                    .to_ascii_lowercase()
                    .starts_with(&vendor.to_ascii_lowercase())
                && !vendor.eq_ignore_ascii_case("ATA")
            {
                format!("{vendor} {raw_model}")
            } else {
                raw_model
            }
        } else {
            nvme_model.clone().unwrap_or_else(|| name.clone())
        };

        let mut serial = read_trimmed(&bdir.join("device/serial")).or_else(|| nvme_serial.clone());
        let mut unique_ids = Vec::new();
        if let Some(wwid) = read_trimmed(&bdir.join("wwid")) {
            unique_ids.push(wwid);
        }
        if let Some(ids) = by_id_map.get(&dev_path) {
            for link in ids {
                if !link.starts_with("wwn-") && serial.is_none() {
                    if let Some((_, sn)) = link.rsplit_once('_') {
                        if sn.len() >= 4 && !sn.contains(':') {
                            serial = Some(sn.to_owned());
                        }
                    }
                }
                if let Some(wwn) = link.strip_prefix("wwn-") {
                    if let Some(hex) = wwn.strip_prefix("0x") {
                        unique_ids.push(hex.to_owned());
                    } else {
                        unique_ids.push(wwn.to_owned());
                    }
                } else {
                    unique_ids.push(link.clone());
                }
            }
        }

        let bus_type = detect_bus_type(&name, &bdir);
        let usb_id = (bus_type == 7).then(|| detect_usb_id(&bdir)).flatten();
        let pcie = if bus_type == 17 {
            find_pcie_info(&bdir)
        } else {
            Value::Null
        };

        let write_cache = read_trimmed(&bdir.join("queue/write_cache")).map(|wc| {
            let enabled = wc.eq_ignore_ascii_case("write back");
            json!({
                "type": wc,
                "enabled": enabled,
                "changeable": true,
                "flush_supported": true
            })
        });
        let (sched_cur, sched_avail) = read_trimmed(&bdir.join("queue/scheduler"))
            .map(|s| parse_scheduler_str(&s))
            .unwrap_or((None, Vec::new()));

        let mut allocated_bytes = 0u64;
        let mut misaligned = 0u64;
        if let Ok(subs) = fs::read_dir(&bdir) {
            for sub in subs.filter_map(Result::ok) {
                let sp = sub.path();
                if sp.join("partition").is_file() {
                    let p_bytes = read_u64(&sp.join("size")).unwrap_or(0).saturating_mul(512);
                    allocated_bytes = allocated_bytes.saturating_add(p_bytes);
                    let start_bytes = read_u64(&sp.join("start")).unwrap_or(0).saturating_mul(512);
                    let align_off = fs::read_to_string(sp.join("alignment_offset"))
                        .ok()
                        .and_then(|s| s.trim().parse::<i64>().ok())
                        .unwrap_or(0);
                    if align_off != 0 || !start_bytes.is_multiple_of(4096) {
                        misaligned += 1;
                    }
                }
            }
        }
        let mut vols = volumes_by_disk.remove(&name).unwrap_or_default();
        vols.sort_by_key(|v| v["letter"].as_str().unwrap_or("").len());

        out_disks.push(json!({
            "number": idx as u64,
            "name": name,
            "device_path": dev_path,
            "serial": serial,
            "model": model,
            "nvme_serial": nvme_serial,
            "nvme_model": nvme_model,
            "unique_ids": unique_ids,
            "bus_type": bus_type,
            "usb_id": usb_id,
            "rotational": rotational,
            "disk_bytes": disk_bytes,
            "volumes": vols,
            "pcie": pcie,
            "write_cache": write_cache,
            "io_scheduler": {
                "current": sched_cur,
                "available": sched_avail
            },
            "layout": {
                "allocated_bytes": allocated_bytes,
                "misaligned_partitions": misaligned
            }
        }));
    }

    let trim_timer = check_fstrim_timer_enabled();
    let trim_enabled = match (trim_timer, has_discard_mount) {
        (Some(true), _) | (_, true) => Some(true),
        (Some(false), false) => Some(false),
        _ => None,
    };
    let (pcie_aspm, pcie_aspm_policy) = read_pcie_aspm_policy();
    let swap_bytes = read_total_swap_bytes();
    let swappiness = read_swappiness();
    let zswap_enabled = read_trimmed(Path::new("/sys/module/zswap/parameters/enabled"))
        .map(|v| matches!(v.as_str(), "Y" | "y" | "1" | "true"));
    let autostart_enabled = autostart_desktop_path().is_some_and(|p| p.is_file());

    Ok(json!({
        "disks": out_disks,
        "trim_enabled": trim_enabled,
        "system_tuning": {
            "trim_enabled": trim_enabled,
            "fstrim_timer_enabled": trim_timer,
            "hibernate_enabled": swap_bytes.is_some(),
            "hiberfil_bytes": swap_bytes,
            "swappiness": swappiness,
            "zswap_enabled": zswap_enabled,
            "pcie_aspm": pcie_aspm,
            "pcie_aspm_policy": pcie_aspm_policy,
            "autostart_enabled": autostart_enabled,
            "long_paths_enabled": true,
            "os_name": read_os_release_pretty(),
            "desktop_env": std::env::var("XDG_CURRENT_DESKTOP").ok(),
            "display_server": detect_display_server(),
        },
        "error": null
    }))
}

#[cfg(test)]
mod tests {
    use super::parsers::{mount_is_read_only_in_str, unescape_mount_field};
    use super::sysfs::timespec_to_ns;
    use super::*;

    #[test]
    fn unescape_mount_and_udev_labels_decode_escaped_spaces() {
        assert_eq!(unescape_mount_field("/mnt/My\\040Drive"), "/mnt/My Drive");
        assert_eq!(unescape_mount_field("/plain/\\999"), "/plain/\\999");
        assert_eq!(unescape_udev_label("EFI\\x20System"), "EFI System");
    }

    #[test]
    fn mountinfo_diskstats_pcie_gen_and_scheduler_parsers_work() {
        let mount_raw = "36 25 259:2 / /mnt/Data\\040Disk rw,relatime shared:1 - ext4 /dev/nvme0n1p2 rw\nbad-line\n";
        let mounts = parse_mountinfo_str(mount_raw);
        assert_eq!(mounts.len(), 1);
        assert_eq!(mounts[0].mount_point, "/mnt/Data Disk");
        assert_eq!(mounts[0].fstype, "ext4");
        assert_eq!(mounts[0].source, "/dev/nvme0n1p2");

        let stats_raw = " 259 0 nvme0n1 100 0 2000 50 300 0 4000 90 0 140 140\n 7 0 short\n";
        let stats = parse_diskstats_str(stats_raw);
        assert_eq!(stats.len(), 1);
        assert_eq!(stats[0].name, "nvme0n1");
        assert_eq!(stats[0].reads_completed, 100);
        assert_eq!(stats[0].sectors_written, 4000);

        assert_eq!(parse_pcie_gen("2.5 GT/s PCIe"), Some(1));
        assert_eq!(parse_pcie_gen("16.0 GT/s PCIe"), Some(4));
        assert_eq!(parse_pcie_gen("32 GT/s"), Some(5));
        assert_eq!(parse_pcie_gen("unknown"), None);

        let (cur, avail) = parse_scheduler_str("none [mq-deadline] bfq kyber");
        assert_eq!(cur.as_deref(), Some("mq-deadline"));
        assert_eq!(avail, vec!["none", "mq-deadline", "bfq", "kyber"]);
    }

    #[test]
    fn block_filter_and_sysfs_fallback_snapshot_build_cleanly() {
        assert!(is_physical_block_name("nvme0n1"));
        assert!(is_physical_block_name("sda"));
        assert!(!is_physical_block_name("nvme0c0n1"));
        assert!(!is_physical_block_name("loop0"));
        assert!(!is_physical_block_name("zram0"));
        assert!(!is_physical_block_name("dm-1"));

        let inv = json!({
            "disks": [
                {
                    "device_path": "/dev/nvme0n1",
                    "model": "NVMe Test",
                    "serial": "SER-NVME",
                    "disk_bytes": 500_000_000_000u64,
                    "bus_type": 17,
                    "rotational": 0
                },
                {
                    "device_path": "/dev/sdb",
                    "model": "USB SSD",
                    "nvme_serial": "SER-USB",
                    "disk_bytes": 250_000_000_000u64,
                    "bus_type": 7,
                    "rotational": 0
                }
            ]
        });
        let snaps = synthesize_sysfs_fallback_snapshots(&inv);
        assert_eq!(snaps.len(), 2);
        assert_eq!(snaps[0]["device"]["protocol"], "NVMe");
        assert_eq!(snaps[0]["smartctl"]["exit_status"], 2);
        assert_eq!(snaps[1]["device"]["protocol"], "USB");
    }

    #[test]
    fn timespec_to_ns_guards_negative_values_and_saturates_overflow() {
        assert_eq!(timespec_to_ns(-1, 500), 0);
        assert_eq!(timespec_to_ns(1, -1), 0);
        assert_eq!(timespec_to_ns(2, 345), 2_000_000_345);
        assert_eq!(timespec_to_ns(i64::MAX, i64::MAX), u64::MAX);
    }

    #[test]
    fn ranges_overlap_handles_boundaries_and_empty_spans() {
        assert!(!ranges_overlap(0, 0, 0, 4096));
        assert!(!ranges_overlap(0, 4096, 4096, 4096));
        assert!(ranges_overlap(0, 4096, 4095, 4096));
        assert!(ranges_overlap(100, 50, 120, 10));
        assert!(ranges_overlap(120, 10, 100, 50));
        assert!(!ranges_overlap(200, 10, 100, 50));
    }

    #[test]
    fn mount_is_read_only_in_str_honors_topmost_stacked_mount() {
        let mountinfo = "\
25 1 259:2 / / rw,relatime shared:1 - ext4 /dev/nvme0n1p2 rw
36 25 8:1 / /mnt/win\\040disk rw,relatime - ntfs3 /dev/sda1 rw
37 36 8:1 / /mnt/win\\040disk ro,relatime - ntfs3 /dev/sda1 rw
38 25 8:2 / /mnt/reverted ro,relatime - ext4 /dev/sda2 rw
39 38 8:3 / /mnt/reverted rw,relatime - ext4 /dev/sda3 rw
40 25 8:4 / /mnt/sbro rw,relatime - ext4 /dev/sda4 ro
";
        assert_eq!(mount_is_read_only_in_str(mountinfo, "/"), Some(false));
        assert_eq!(
            mount_is_read_only_in_str(mountinfo, "/mnt/win disk/"),
            Some(true)
        );
        assert_eq!(
            mount_is_read_only_in_str(mountinfo, "/mnt/reverted"),
            Some(false)
        );
        assert_eq!(
            mount_is_read_only_in_str(mountinfo, "/mnt/sbro"),
            Some(true)
        );
        assert_eq!(mount_is_read_only_in_str(mountinfo, "/mnt/missing"), None);
    }

    #[test]
    fn resolve_linux_disk_targets_meta_and_saturating_overlap_work() {
        assert!(ranges_overlap(u64::MAX - 10, 20, u64::MAX - 5, 10));
        assert!(!ranges_overlap(u64::MAX - 10, 5, u64::MAX - 5, 5));

        let inv = json!({
            "disks": [
                {
                    "device_path": "/dev/nvme0n1",
                    "bus_type": 17,
                    "model": "Generic",
                    "nvme_model": "Samsung 990 PRO",
                    "serial": "GENERIC",
                    "nvme_serial": "S7B1-NVME",
                    "firmware": "4B2Q",
                    "disk_bytes": 1_000_000_000_000u64,
                    "rotational": 0
                },
                {
                    "device_path": "/dev/sdb",
                    "bus_type": 7,
                    "model": "USB SSD",
                    "serial": "USB-SN",
                    "disk_bytes": 250_000_000_000u64,
                    "rotational": 0
                },
                {
                    "device_path": "/dev/sda",
                    "bus_type": 11,
                    "model": "SATA HDD",
                    "serial": "SATA-SN",
                    "rotational": 1
                },
                {
                    "bus_type": 17
                }
            ]
        });

        let targets = resolve_linux_disk_targets(&inv);
        assert_eq!(
            targets,
            vec![
                ("/dev/nvme0n1".into(), Some("nvme".into())),
                ("/dev/sdb".into(), Some("sat".into())),
                ("/dev/sda".into(), None),
            ]
        );

        let nvme_meta = meta_from_inventory_disk(&inv["disks"][0]);
        assert_eq!(nvme_meta.model.as_deref(), Some("Samsung 990 PRO"));
        assert_eq!(nvme_meta.serial.as_deref(), Some("S7B1-NVME"));
        assert_eq!(nvme_meta.firmware.as_deref(), Some("4B2Q"));
        assert_eq!(nvme_meta.disk_bytes, Some(1_000_000_000_000));

        let sata_meta = meta_from_inventory_disk(&inv["disks"][2]);
        assert_eq!(sata_meta.model.as_deref(), Some("SATA HDD"));
        assert_eq!(sata_meta.serial.as_deref(), Some("SATA-SN"));
        assert_eq!(sata_meta.rotational, Some(1));
    }
}
