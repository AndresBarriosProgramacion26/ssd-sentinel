//! Allowlist path/sysfs validators, trusted binary lookup, and hex codec helpers.

use super::is_root;
use std::path::{Path, PathBuf};

pub(super) fn is_executable_file(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path)
        .is_ok_and(|meta| meta.is_file() && (meta.permissions().mode() & 0o111 != 0))
}

pub fn find_trusted_binary(names: &[&str]) -> Option<PathBuf> {
    let prefixes = [
        "/usr/sbin",
        "/sbin",
        "/usr/bin",
        "/bin",
        "/usr/local/sbin",
        "/usr/local/bin",
        "/run/current-system/sw/bin",
    ];
    for name in names {
        for dir in prefixes {
            let candidate = Path::new(dir).join(name);
            if is_executable_file(&candidate) {
                return Some(candidate);
            }
        }
    }
    if !is_root() {
        if let Some(paths) = std::env::var_os("PATH") {
            for dir in std::env::split_paths(&paths) {
                for name in names {
                    let candidate = dir.join(name);
                    if is_executable_file(&candidate) {
                        return Some(candidate);
                    }
                }
            }
        }
    }
    None
}

/// Validates a Linux block device node path (`/dev/nvme0n1`, `/dev/sda`, etc.).
pub fn is_valid_block_dev_path(dev: &str) -> bool {
    if !dev.starts_with("/dev/") || dev.len() > 128 || dev.contains('\0') {
        return false;
    }
    let rest = &dev["/dev/".len()..];
    if rest.is_empty()
        || rest
            .split('/')
            .any(|seg| seg.is_empty() || seg == "." || seg == "..")
    {
        return false;
    }
    let first_seg = rest.split('/').next().unwrap_or("");
    if matches!(
        first_seg,
        "mem"
            | "kmem"
            | "port"
            | "null"
            | "zero"
            | "full"
            | "random"
            | "urandom"
            | "shm"
            | "fd"
            | "pts"
            | "stdin"
            | "stdout"
            | "stderr"
    ) || first_seg.starts_with("tty")
    {
        return false;
    }
    rest.bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'/' | b'.'))
}

/// Strictly validates allowlisted writable sysfs/procfs paths.
pub fn validate_writable_sysfs_path(path: &str) -> Result<PathBuf, String> {
    if path.contains("..") || path.contains('\0') || path.len() > 160 {
        return Err("Geçersiz sysfs yolu.".into());
    }
    if path == "/sys/module/pcie_aspm/parameters/policy" || path == "/proc/sys/vm/swappiness" {
        return Ok(PathBuf::from(path));
    }
    if let Some(rest) = path.strip_prefix("/sys/block/") {
        if let Some((dev, tail)) = rest.split_once('/') {
            if !dev.is_empty()
                && dev.len() <= 64
                && dev
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
                && matches!(tail, "queue/write_cache" | "queue/scheduler")
            {
                return Ok(PathBuf::from(path));
            }
        }
    }
    Err(format!("İzin verilen sysfs listesi dışında yol: {path}"))
}

pub(super) fn validate_safe_sysfs_value(value: &str) -> Result<String, String> {
    let trimmed = value.trim();
    if trimmed.is_empty()
        || trimmed.len() > 48
        || !trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b' '))
    {
        return Err("Geçersiz sysfs değeri.".into());
    }
    Ok(trimmed.to_owned())
}

pub(super) fn validate_device_type(dt: &Option<String>) -> Result<(), String> {
    if let Some(t) = dt {
        if t.is_empty()
            || t.starts_with('-')
            || t.len() > 64
            || !t
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b',' | b'.' | b'_' | b'+' | b'-'))
        {
            return Err("Geçersiz smartctl aygıt türü.".into());
        }
    }
    Ok(())
}

pub(super) fn validate_local_mount_or_path(p: &str) -> Result<PathBuf, String> {
    if !p.starts_with('/') || p.contains('\0') || p.split('/').any(|c| c == "..") {
        return Err("Geçersiz yerel Linux yolu.".into());
    }
    let pb = PathBuf::from(p);
    if !pb.exists() {
        return Err(format!("Yol bulunamadı: {p}"));
    }
    Ok(pb)
}

pub(super) fn resolve_smartctl_trusted() -> Result<PathBuf, String> {
    let candidates = [
        "/usr/sbin/smartctl",
        "/sbin/smartctl",
        "/usr/bin/smartctl",
        "/bin/smartctl",
        "/usr/local/sbin/smartctl",
        "/usr/local/bin/smartctl",
        "/run/current-system/sw/bin/smartctl",
    ];
    for c in candidates {
        let p = Path::new(c);
        if is_executable_file(p) {
            return Ok(p.to_path_buf());
        }
    }
    Err("smartctl sistem dizinlerinde bulunamadı (smartmontools kurulu mu?).".into())
}

pub(super) fn smartctl_exit_status(code: Option<i32>) -> u32 {
    code.filter(|&c| c >= 0).map_or(255, |c| c as u32)
}

pub fn encode_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        s.push(HEX[(b >> 4) as usize] as char);
        s.push(HEX[(b & 0xf) as usize] as char);
    }
    s
}

pub fn decode_hex(s: &str) -> Result<Vec<u8>, String> {
    let bytes = s.as_bytes();
    if !bytes.len().is_multiple_of(2) {
        return Err("Hex veri uzunluğu çift olmalı.".into());
    }
    let mut out = Vec::with_capacity(bytes.len() / 2);
    let (chunks, _) = bytes.as_chunks::<2>();
    for pair in chunks {
        let hi = (pair[0] as char)
            .to_digit(16)
            .ok_or_else(|| "Geçersiz hex karakteri.".to_string())?;
        let lo = (pair[1] as char)
            .to_digit(16)
            .ok_or_else(|| "Geçersiz hex karakteri.".to_string())?;
        out.push(((hi << 4) | lo) as u8);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::super::HelperOp;
    use super::*;

    #[test]
    fn validate_local_mount_or_path_enforces_absolute_clean_existing_paths() {
        let dir = tempfile::tempdir().unwrap();
        let existing = dir.path().to_string_lossy().into_owned();
        assert_eq!(validate_local_mount_or_path(&existing).unwrap(), dir.path());
        assert!(validate_local_mount_or_path("tmp/x").is_err());
        assert!(validate_local_mount_or_path("/tmp/../etc").is_err());
        assert!(validate_local_mount_or_path("/tmp\0x").is_err());
        let missing = dir.path().join("definitely-missing-entry");
        assert!(validate_local_mount_or_path(&missing.to_string_lossy()).is_err());
    }

    #[test]
    fn validate_writable_sysfs_and_values_enforce_bounds_and_allowlists() {
        assert!(validate_writable_sysfs_path("/sys/block/sda/queue/write_cache").is_ok());
        assert!(validate_writable_sysfs_path("/sys/block/sd.a/queue/scheduler").is_err());
        assert!(validate_writable_sysfs_path("/sys/block//queue/scheduler").is_err());
        assert!(validate_writable_sysfs_path("/sys/block/sda/queue/rotational").is_err());
        assert!(validate_writable_sysfs_path("/sys/block/sda\0/queue/scheduler").is_err());
        assert!(validate_writable_sysfs_path(&format!(
            "/sys/block/{}/queue/scheduler",
            "a".repeat(140)
        ))
        .is_err());

        assert_eq!(
            validate_safe_sysfs_value("write through").unwrap(),
            "write through"
        );
        assert_eq!(validate_safe_sysfs_value("none").unwrap(), "none");
        assert!(validate_safe_sysfs_value(&"a".repeat(49)).is_err());

        assert!(validate_device_type(&None).is_ok());
        assert!(validate_device_type(&Some("sat+12".into())).is_ok());
        assert!(validate_device_type(&Some("s".repeat(65))).is_err());
    }

    #[test]
    fn helper_op_serde_roundtrip_preserves_snake_case_tags_and_fields() {
        let ops = vec![
            (
                "smart_apm",
                HelperOp::SmartApm {
                    device: "/dev/sda".into(),
                    device_type: Some("sat".into()),
                    level: 128,
                },
            ),
            (
                "hdparm_apm",
                HelperOp::HdparmApm {
                    device: "/dev/sdb".into(),
                    level: 254,
                },
            ),
            (
                "raw_device_read",
                HelperOp::RawDeviceRead {
                    device: "/dev/nvme0n1".into(),
                    offset: 4096,
                    len: 8192,
                    direct: true,
                    include_data: false,
                },
            ),
            (
                "raw_device_remap_sector",
                HelperOp::RawDeviceRemapSector {
                    device: "/dev/sdc".into(),
                    offset: 65536,
                    len: 4096,
                    verify_limit_ms: 80.0,
                },
            ),
            (
                "ext_bad_blocks_mark",
                HelperOp::ExtBadBlocksMark {
                    device: "/dev/sdd1".into(),
                    block_size: 4096,
                    blocks: vec![12, 34, 56],
                },
            ),
        ];

        for (expected_tag, op) in ops {
            let val = serde_json::to_value(&op).unwrap();
            assert_eq!(val["op"].as_str(), Some(expected_tag));
            let decoded: HelperOp = serde_json::from_value(val.clone()).unwrap();
            let reencoded = serde_json::to_value(&decoded).unwrap();
            assert_eq!(val, reencoded);
        }
    }
}
