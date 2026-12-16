//! Pure parsers for Linux `/proc/self/mountinfo`, `/proc/diskstats`, sysfs strings, and udev values.

#[derive(Clone, Debug)]
pub struct MountEntry {
    pub major_minor: String,
    pub fs_root: String,
    pub mount_point: String,
    pub fstype: String,
    pub source: String,
    pub options: String,
}

#[derive(Clone, Debug)]
pub struct DiskStatRow {
    pub major: u64,
    pub minor: u64,
    pub name: String,
    pub reads_completed: u64,
    pub sectors_read: u64,
    pub ms_reading: u64,
    pub writes_completed: u64,
    pub sectors_written: u64,
    pub ms_writing: u64,
    pub ios_in_progress: u64,
    pub ms_doing_io: u64,
}

pub(super) fn unescape_mount_field(raw: &str) -> String {
    let mut out = Vec::with_capacity(raw.len());
    let bytes = raw.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\'
            && i + 3 < bytes.len()
            && bytes[i + 1..i + 4].iter().all(|b| matches!(b, b'0'..=b'7'))
        {
            if let Ok(oct) = std::str::from_utf8(&bytes[i + 1..i + 4]) {
                if let Ok(val) = u8::from_str_radix(oct, 8) {
                    out.push(val);
                    i += 4;
                    continue;
                }
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub fn unescape_udev_label(raw: &str) -> String {
    let mut out = Vec::with_capacity(raw.len());
    let bytes = raw.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\'
            && i + 3 < bytes.len()
            && bytes[i + 1] == b'x'
            && bytes[i + 2].is_ascii_hexdigit()
            && bytes[i + 3].is_ascii_hexdigit()
        {
            if let Ok(hex) = std::str::from_utf8(&bytes[i + 2..i + 4]) {
                if let Ok(val) = u8::from_str_radix(hex, 16) {
                    out.push(val);
                    i += 4;
                    continue;
                }
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub fn parse_mountinfo_str(content: &str) -> Vec<MountEntry> {
    let mut out = Vec::new();
    for line in content.lines() {
        let Some((left, right)) = line.split_once(" - ") else {
            continue;
        };
        let lparts: Vec<&str> = left.split(' ').collect();
        let rparts: Vec<&str> = right.split(' ').collect();
        if lparts.len() < 5 || rparts.len() < 3 {
            continue;
        }
        out.push(MountEntry {
            major_minor: lparts[2].to_owned(),
            fs_root: unescape_mount_field(lparts[3]),
            mount_point: unescape_mount_field(lparts[4]),
            fstype: rparts[0].to_owned(),
            source: unescape_mount_field(rparts[1]),
            options: rparts[2].to_owned(),
        });
    }
    out
}

pub fn parse_diskstats_str(content: &str) -> Vec<DiskStatRow> {
    let mut out = Vec::new();
    for line in content.lines() {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.len() < 14 {
            continue;
        }
        let Ok(major) = fields[0].parse::<u64>() else {
            continue;
        };
        let Ok(minor) = fields[1].parse::<u64>() else {
            continue;
        };
        let Ok(reads_completed) = fields[3].parse::<u64>() else {
            continue;
        };
        let Ok(sectors_read) = fields[5].parse::<u64>() else {
            continue;
        };
        let Ok(ms_reading) = fields[6].parse::<u64>() else {
            continue;
        };
        let Ok(writes_completed) = fields[7].parse::<u64>() else {
            continue;
        };
        let Ok(sectors_written) = fields[9].parse::<u64>() else {
            continue;
        };
        let Ok(ms_writing) = fields[10].parse::<u64>() else {
            continue;
        };
        let Ok(ios_in_progress) = fields[11].parse::<u64>() else {
            continue;
        };
        let Ok(ms_doing_io) = fields[12].parse::<u64>() else {
            continue;
        };
        out.push(DiskStatRow {
            major,
            minor,
            name: fields[2].to_owned(),
            reads_completed,
            sectors_read,
            ms_reading,
            writes_completed,
            sectors_written,
            ms_writing,
            ios_in_progress,
            ms_doing_io,
        });
    }
    out
}

pub fn parse_pcie_gen(raw: &str) -> Option<u64> {
    let speed = raw.split_whitespace().next()?;
    match speed {
        "2.5" | "2.50" => Some(1),
        "5" | "5.0" | "5.00" => Some(2),
        "8" | "8.0" | "8.00" => Some(3),
        "16" | "16.0" | "16.00" => Some(4),
        "32" | "32.0" | "32.00" => Some(5),
        "64" | "64.0" | "64.00" => Some(6),
        _ => None,
    }
}

pub fn parse_scheduler_str(raw: &str) -> (Option<String>, Vec<String>) {
    let mut current = None;
    let mut available = Vec::new();
    for tok in raw.split_whitespace() {
        if tok.starts_with('[') && tok.ends_with(']') && tok.len() > 2 {
            let name = tok[1..tok.len() - 1].to_owned();
            current = Some(name.clone());
            available.push(name);
        } else if !tok.is_empty() {
            available.push(tok.to_owned());
        }
    }
    (current, available)
}

pub(super) fn is_physical_block_name(name: &str) -> bool {
    let ignored = [
        "loop", "ram", "zram", "sr", "fd", "dm-", "md", "nbd", "mtd", "pktcdvd",
    ];
    if ignored.iter().any(|p| name.starts_with(p)) {
        return false;
    }
    // eMMC hardware partitions (mmcblkNbootM, mmcblkNrpmb) appear as separate /sys/block
    // entries but belong to mmcblkN; they are not independent disks.
    if let Some(rest) = name.strip_prefix("mmcblk") {
        let after_idx = rest.trim_start_matches(|c: char| c.is_ascii_digit());
        if after_idx.len() != rest.len() && (after_idx.starts_with("boot") || after_idx == "rpmb") {
            return false;
        }
    }
    // Skip NVMe controller multipath sub-nodes like nvme0c0n1 if nvme0n1 exists
    if name.starts_with("nvme") && name.contains('c') && name.contains('n') {
        let after_nvme = &name[4..];
        if let Some((ctrl, _)) = after_nvme.split_once('c') {
            if !ctrl.is_empty() && ctrl.bytes().all(|b| b.is_ascii_digit()) {
                return false;
            }
        }
    }
    true
}

pub(super) fn is_local_real_fs(fstype: &str) -> bool {
    matches!(
        fstype.to_ascii_lowercase().as_str(),
        "ext4"
            | "ext3"
            | "ext2"
            | "btrfs"
            | "xfs"
            | "f2fs"
            | "zfs"
            | "bcachefs"
            | "ntfs"
            | "ntfs3"
            | "fuseblk"
            | "vfat"
            | "exfat"
            | "fat32"
            | "jfs"
            | "reiserfs"
    )
}

pub(super) fn mount_is_read_only_in_str(raw: &str, mount_point: &str) -> Option<bool> {
    let norm = mount_point.trim_end_matches('/');
    let target = if norm.is_empty() { "/" } else { norm };
    let mut matched = None;
    for line in raw.lines() {
        let Some((left, right)) = line.split_once(" - ") else {
            continue;
        };
        let lparts: Vec<&str> = left.split(' ').collect();
        let rparts: Vec<&str> = right.split(' ').collect();
        if lparts.len() < 6 || rparts.len() < 3 {
            continue;
        }
        let mp = unescape_mount_field(lparts[4]);
        let mp_norm = mp.trim_end_matches('/');
        let mp_cmp = if mp_norm.is_empty() { "/" } else { mp_norm };
        if mp_cmp == target {
            let ro_vfs = lparts[5].split(',').any(|o| o == "ro");
            let ro_sb = rparts[2].split(',').any(|o| o == "ro");
            matched = Some(ro_vfs || ro_sb);
        }
    }
    matched
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unescape_helpers_handle_octal_hex_and_truncated_sequences() {
        assert_eq!(unescape_mount_field("/mnt/My\\040Drive"), "/mnt/My Drive");
        assert_eq!(unescape_mount_field("tab\\011back\\134"), "tab\tback\\");
        assert_eq!(unescape_mount_field("trunc\\04"), "trunc\\04");
        assert_eq!(unescape_mount_field("bad\\899"), "bad\\899");

        assert_eq!(unescape_udev_label("My\\x20SSD\\x2fPart"), "My SSD/Part");
        assert_eq!(unescape_udev_label("bad\\xZZ"), "bad\\xZZ");
        assert_eq!(unescape_udev_label("short\\x2"), "short\\x2");
    }

    #[test]
    fn emmc_boot_and_rpmb_hardware_partitions_are_not_physical_disks() {
        // eMMC exposes mmcblkNbootM / mmcblkNrpmb as separate /sys/block entries with non-zero
        // size; they are hardware partitions of mmcblkN, not independent disks.
        for hw_part in [
            "mmcblk0boot0",
            "mmcblk0boot1",
            "mmcblk1rpmb",
            "mmcblk12boot0",
        ] {
            assert!(
                !is_physical_block_name(hw_part),
                "{hw_part} must not be listed as a physical disk"
            );
        }
        // The real eMMC/SD devices and similarly named disks stay visible.
        for disk in ["mmcblk0", "mmcblk1", "mmcblk10", "sda", "nvme0n1"] {
            assert!(is_physical_block_name(disk), "{disk} should stay physical");
        }
    }

    #[test]
    fn pcie_gen_scheduler_block_filter_and_local_fs_work() {
        assert_eq!(parse_pcie_gen("2.50 GT/s PCIe"), Some(1));
        assert_eq!(parse_pcie_gen("5.0 GT/s"), Some(2));
        assert_eq!(parse_pcie_gen("8.00"), Some(3));
        assert_eq!(parse_pcie_gen("16.0 GT/s"), Some(4));
        assert_eq!(parse_pcie_gen("32.0 GT/s"), Some(5));
        assert_eq!(parse_pcie_gen("64.0 GT/s"), Some(6));
        assert_eq!(parse_pcie_gen(""), None);
        assert_eq!(parse_pcie_gen("12.0 GT/s"), None);

        let (cur_none, avail_none) = parse_scheduler_str("[none]");
        assert_eq!(cur_none.as_deref(), Some("none"));
        assert_eq!(avail_none, vec!["none"]);
        let (cur_empty, avail_empty) = parse_scheduler_str("   ");
        assert_eq!(cur_empty, None);
        assert!(avail_empty.is_empty());

        for valid in ["nvme0n1", "sda", "vda", "mmcblk0"] {
            assert!(is_physical_block_name(valid), "{valid} should be physical");
        }
        for ignored in ["loop0", "dm-0", "sr0", "zram0", "nvme0c1n1"] {
            assert!(
                !is_physical_block_name(ignored),
                "{ignored} should be skipped"
            );
        }

        for real_fs in ["ext4", "btrfs", "xfs", "ntfs3", "NTFS3", "f2fs"] {
            assert!(
                is_local_real_fs(real_fs),
                "{real_fs} should be real local fs"
            );
        }
        for pseudo in ["tmpfs", "proc", "sysfs", "overlay", "nfs"] {
            assert!(!is_local_real_fs(pseudo), "{pseudo} should be ignored");
        }
    }
}
