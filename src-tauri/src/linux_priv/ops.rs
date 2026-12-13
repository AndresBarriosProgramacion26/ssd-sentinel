//! Allowlisted privileged operation dispatch and bounded stdin/stdout JSON-RPC helper loop.

use serde_json::{json, Value};
use std::{
    io::{BufRead, BufReader, Write},
    os::unix::fs::FileTypeExt,
    process::{Command, Stdio},
};

use super::raw_io::{
    mark_ext_bad_blocks, query_block_device_size, read_raw_device_chunk, remap_raw_device_sector,
    trim_mount_point_local,
};
use super::validators::{
    find_trusted_binary, is_valid_block_dev_path, resolve_smartctl_trusted, smartctl_exit_status,
    validate_device_type, validate_local_mount_or_path, validate_safe_sysfs_value,
    validate_writable_sysfs_path,
};
use super::{is_root, HelperOp, HelperRequest, HelperResponse};

fn run_smartctl_json(args: &[String]) -> Result<Value, String> {
    let exe = resolve_smartctl_trusted()?;
    let mut cmd_args = vec!["-j".to_string()];
    cmd_args.extend_from_slice(args);
    let output = Command::new(&exe)
        .args(&cmd_args)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("smartctl çalıştırılamadı: {e}"))?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut val: Value = serde_json::from_str(stdout.trim()).map_err(|_| {
        format!(
            "smartctl JSON çıktısı geçersiz (kod {:?}).",
            output.status.code()
        )
    })?;
    if !val.is_object() {
        return Err("SMART çıktısı JSON nesnesi değil.".into());
    }
    if !val["smartctl"].is_object() {
        val["smartctl"] = json!({});
    }
    val["smartctl"]["exit_status"] = json!(smartctl_exit_status(output.status.code()));
    Ok(val)
}

/// Executes an allowlisted privileged operation locally (when root or inside helper daemon).
pub fn execute_op_local(op: HelperOp) -> Result<Value, String> {
    match op {
        HelperOp::Ping => Ok(json!({"pong": true, "euid": unsafe { libc::geteuid() }})),
        HelperOp::SmartScan { open } => {
            let flag = if open { "--scan-open" } else { "--scan" };
            run_smartctl_json(&[flag.to_string()])
        }
        HelperOp::SmartQuery {
            device,
            device_type,
            mode,
        } => {
            if !is_valid_block_dev_path(&device) {
                return Err("Geçersiz aygıt yolu.".into());
            }
            validate_device_type(&device_type)?;
            let mut args: Vec<String> = match mode.as_str() {
                "info" => vec!["-i".into()],
                "all" => vec!["-a".into()],
                _ => vec!["-i".into(), "-H".into(), "-A".into()],
            };
            if let Some(dt) = device_type.filter(|s| s != "auto") {
                args.push("-d".into());
                args.push(dt);
            }
            args.push(device);
            run_smartctl_json(&args)
        }
        HelperOp::NativeSmartQuery {
            device,
            kind,
            meta,
            include_logs,
        } => {
            if !is_valid_block_dev_path(&device)
                || crate::nvme_ioctl::validate_smart_block_device_path(&device).is_none()
            {
                return Err(format!("Invalid SMART block device path: {device}"));
            }
            validate_device_type(&kind)?;
            let parsed_meta = meta
                .and_then(|v| serde_json::from_value::<crate::nvme_ioctl::LinuxDiskMeta>(v).ok())
                .unwrap_or_else(|| crate::nvme_ioctl::LinuxDiskMeta {
                    device_path: device.clone(),
                    ..Default::default()
                });
            match crate::nvme_ioctl::query_native_smart_direct(
                &device,
                kind.as_deref(),
                &parsed_meta,
                include_logs,
            ) {
                crate::nvme_ioctl::NativeSmartProbe::Snapshot(snap) => Ok(snap),
                crate::nvme_ioctl::NativeSmartProbe::Fallback(fail) => Err(fail.detail),
            }
        }
        HelperOp::NativeNvmeLogsQuery { device } => {
            if !is_valid_block_dev_path(&device)
                || !crate::nvme_ioctl::validate_nvme_block_device_path(&device)
            {
                return Err(format!("Invalid NVMe block device path: {device}"));
            }
            crate::nvme_ioctl::query_native_nvme_logs_direct(&device)
        }
        HelperOp::SmartSelfTest {
            device,
            device_type,
            mode,
        } => {
            if !is_valid_block_dev_path(&device) {
                return Err("Geçersiz aygıt yolu.".into());
            }
            validate_device_type(&device_type)?;
            let mut args: Vec<String> = match mode.as_str() {
                "short" => vec!["-t".into(), "short".into()],
                "long" => vec!["-t".into(), "long".into()],
                "abort" => vec!["-X".into()],
                _ => return Err("Geçersiz self-test modu.".into()),
            };
            if let Some(dt) = device_type.filter(|s| s != "auto") {
                args.push("-d".into());
                args.push(dt);
            }
            args.push(device);
            run_smartctl_json(&args)
        }
        HelperOp::SmartApm {
            device,
            device_type,
            level,
        } => {
            if !is_valid_block_dev_path(&device) {
                return Err("Geçersiz aygıt yolu.".into());
            }
            if level == 0 {
                return Err("Invalid APM level 0 (expected 1..=255).".into());
            }
            validate_device_type(&device_type)?;
            let mut args = vec!["-s".into(), format!("apm,{level}")];
            if let Some(dt) = device_type.filter(|s| s != "auto") {
                args.push("-d".into());
                args.push(dt);
            }
            args.push(device);
            run_smartctl_json(&args)
        }
        HelperOp::FsTrim { mount_point } => trim_mount_point_local(&mount_point),
        HelperOp::WriteSysfs { path, value } => {
            let valid_path = validate_writable_sysfs_path(&path)?;
            let safe_val = validate_safe_sysfs_value(&value)?;
            std::fs::write(&valid_path, format!("{safe_val}\n"))
                .map_err(|e| format!("{} yazılamadı: {e}", valid_path.display()))?;
            let readback = std::fs::read_to_string(&valid_path)
                .unwrap_or_default()
                .trim()
                .to_owned();
            Ok(json!({ "path": path, "value": readback }))
        }
        HelperOp::HdparmWriteCache { device, enable } => {
            if !is_valid_block_dev_path(&device) {
                return Err("Geçersiz blok aygıtı.".into());
            }
            if !std::fs::metadata(&device).is_ok_and(|m| m.file_type().is_block_device()) {
                return Err(format!("{device} bir blok aygıtı değil."));
            }
            let hdparm = find_trusted_binary(&["hdparm"])
                .ok_or_else(|| "hdparm sistemde bulunamadı.".to_string())?;
            let flag = if enable { "-W1" } else { "-W0" };
            let out = Command::new(hdparm)
                .arg(flag)
                .arg(&device)
                .stdin(Stdio::null())
                .output()
                .map_err(|e| format!("hdparm çalıştırılamadı: {e}"))?;
            if !out.status.success() {
                return Err(String::from_utf8_lossy(&out.stderr).trim().to_owned());
            }
            Ok(json!({ "device": device, "write_cache": enable }))
        }
        HelperOp::HdparmApm { device, level } => {
            if !is_valid_block_dev_path(&device) {
                return Err("Geçersiz blok aygıtı.".into());
            }
            if level == 0 {
                return Err("Invalid APM level 0 (expected 1..=255).".into());
            }
            if !std::fs::metadata(&device).is_ok_and(|m| m.file_type().is_block_device()) {
                return Err(format!("{device} bir blok aygıtı değil."));
            }
            let hdparm = find_trusted_binary(&["hdparm"])
                .ok_or_else(|| "hdparm sistemde bulunamadı.".to_string())?;
            let out = Command::new(hdparm)
                .arg("-B")
                .arg(level.to_string())
                .arg(&device)
                .stdin(Stdio::null())
                .output()
                .map_err(|e| format!("hdparm çalıştırılamadı: {e}"))?;
            if !out.status.success() {
                return Err(String::from_utf8_lossy(&out.stderr).trim().to_owned());
            }
            Ok(json!({ "device": device, "apm": level }))
        }
        HelperOp::SystemctlFstrimTimer { enable } => {
            let systemctl = find_trusted_binary(&["systemctl"]).ok_or_else(|| {
                "systemctl bulunamadı (OpenRC/runit dağıtımlarında cron/fstrim kullanın)."
                    .to_string()
            })?;
            let action = if enable { "enable" } else { "disable" };
            let out = Command::new(systemctl)
                .args([action, "--now", "fstrim.timer"])
                .stdin(Stdio::null())
                .output()
                .map_err(|e| format!("systemctl çalıştırılamadı: {e}"))?;
            if !out.status.success() {
                return Err(String::from_utf8_lossy(&out.stderr).trim().to_owned());
            }
            Ok(json!({ "fstrim_timer": enable }))
        }
        HelperOp::RawDeviceSize { device } => {
            let bytes = query_block_device_size(&device)?;
            Ok(json!({ "device": device, "bytes": bytes }))
        }
        HelperOp::RawDeviceRead {
            device,
            offset,
            len,
            direct,
            include_data,
        } => read_raw_device_chunk(&device, offset, len, direct, include_data),
        HelperOp::RawDeviceRemapSector {
            device,
            offset,
            len,
            verify_limit_ms,
        } => remap_raw_device_sector(&device, offset, len, verify_limit_ms),
        HelperOp::ExtBadBlocksMark {
            device,
            block_size,
            blocks,
        } => mark_ext_bad_blocks(&device, block_size, &blocks),
        HelperOp::FsCheckReadOnly { device, fstype } => {
            if !is_valid_block_dev_path(&device) {
                return Err("Geçersiz blok aygıtı.".into());
            }
            if !std::fs::metadata(&device).is_ok_and(|m| m.file_type().is_block_device()) {
                return Err(format!("{device} bir blok aygıtı değil."));
            }
            let fs = fstype.to_ascii_lowercase();
            if matches!(fs.as_str(), "ntfs" | "ntfs3" | "fuseblk") {
                let mut logs = Vec::new();
                let mut dirty = false;
                let mut ok = true;
                let mut exit_code = 0i32;
                if let Some(ntfsinfo) = find_trusted_binary(&["ntfsinfo"]) {
                    if let Ok(out) = Command::new(ntfsinfo)
                        .args(["-m", &device])
                        .stdin(Stdio::null())
                        .output()
                    {
                        let combined = format!(
                            "{}\n{}",
                            String::from_utf8_lossy(&out.stdout),
                            String::from_utf8_lossy(&out.stderr)
                        );
                        if !out.status.success()
                            || combined.contains("Volume is scheduled for check")
                            || combined.contains("DIRTY")
                        {
                            dirty = true;
                            ok = false;
                            exit_code = out.status.code().unwrap_or(1);
                        }
                        logs.push(combined.trim().chars().take(900).collect::<String>());
                    }
                }
                if let Some(ntfsfix) = find_trusted_binary(&["ntfsfix"]) {
                    let out = Command::new(ntfsfix)
                        .args(["-n", &device])
                        .stdin(Stdio::null())
                        .output()
                        .map_err(|e| format!("ntfsfix çalıştırılamadı: {e}"))?;
                    if !out.status.success() {
                        ok = false;
                        exit_code = out.status.code().unwrap_or(1);
                    }
                    let combined = format!(
                        "{}\n{}",
                        String::from_utf8_lossy(&out.stdout),
                        String::from_utf8_lossy(&out.stderr)
                    );
                    logs.push(combined.trim().chars().take(900).collect::<String>());
                } else if logs.is_empty() {
                    return Ok(json!({
                        "status": "skipped",
                        "message": "NTFS salt-okunur kontrolü için ntfs-3g (ntfsfix/ntfsinfo) kurulu değil."
                    }));
                }
                return Ok(json!({
                    "status": if ok { "ok" } else { "warning" },
                    "dirty": dirty,
                    "exit_code": exit_code,
                    "output": logs.join("\n---\n").chars().take(1800).collect::<String>()
                }));
            }
            let (bin, args): (&str, Vec<&str>) = match fs.as_str() {
                "ext4" | "ext3" | "ext2" => ("e2fsck", vec!["-n", "-f", &device]),
                "xfs" => ("xfs_repair", vec!["-n", &device]),
                "btrfs" => ("btrfs", vec!["check", "--readonly", &device]),
                "vfat" | "fat32" => ("fsck.fat", vec!["-n", &device]),
                _ => {
                    return Ok(json!({
                        "status": "skipped",
                        "message": format!("{fstype} dosya sistemi için salt-okunur çevrimiçi kontrol atlandı.")
                    }));
                }
            };
            let exe = find_trusted_binary(&[bin])
                .ok_or_else(|| format!("{bin} aracı sistemde kurulu değil."))?;
            let out = Command::new(exe)
                .args(&args)
                .stdin(Stdio::null())
                .output()
                .map_err(|e| format!("{bin} çalıştırılamadı: {e}"))?;
            let stdout = String::from_utf8_lossy(&out.stdout);
            let stderr = String::from_utf8_lossy(&out.stderr);
            Ok(json!({
                "status": if out.status.success() { "ok" } else { "warning" },
                "exit_code": out.status.code().unwrap_or(-1),
                "output": format!("{stdout}\n{stderr}").trim().chars().take(1800).collect::<String>()
            }))
        }
        HelperOp::FsDefrag { path, fstype } => {
            let _ = validate_local_mount_or_path(&path)?;
            let fs = fstype.to_ascii_lowercase();
            let (bin, args): (&str, Vec<&str>) = match fs.as_str() {
                "ext4" => ("e4defrag", vec![&path]),
                "btrfs" => ("btrfs", vec!["filesystem", "defragment", "-r", &path]),
                "xfs" => ("xfs_fsr", vec![&path]),
                _ => {
                    return Err(format!(
                        "{fstype} dosya sistemi Linux birleştirme desteklemiyor."
                    ));
                }
            };
            let exe =
                find_trusted_binary(&[bin]).ok_or_else(|| format!("{bin} sistemde bulunamadı."))?;
            let out = Command::new(exe)
                .args(&args)
                .stdin(Stdio::null())
                .output()
                .map_err(|e| format!("{bin} çalıştırılamadı: {e}"))?;
            let stdout = String::from_utf8_lossy(&out.stdout).trim().to_owned();
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_owned();
            if !out.status.success() {
                return Err(if stderr.is_empty() { stdout } else { stderr });
            }
            Ok(json!({ "status": "ok", "output": stdout }))
        }
    }
}

const MAX_HELPER_LINE_BYTES: usize = 2 * 1024 * 1024;

pub(super) fn read_bounded_line<R: BufRead>(
    reader: &mut R,
    out: &mut String,
    max_bytes: usize,
) -> std::io::Result<Option<usize>> {
    use std::io::Read as _;
    out.clear();
    let limit = u64::try_from(max_bytes)
        .unwrap_or(u64::MAX)
        .saturating_add(1);
    let n = reader.by_ref().take(limit).read_line(out)?;
    if n == 0 {
        return Ok(None);
    }
    if n > max_bytes {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "Helper request exceeds maximum line size.",
        ));
    }
    Ok(Some(n))
}

/// Main loop for `ssd-sentinel --privileged-helper` invoked via `pkexec`.
pub fn run_helper_stdio() -> i32 {
    if !is_root() {
        eprintln!("ssd-sentinel --privileged-helper requires root privileges.");
        return 1;
    }
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    let mut reader = BufReader::new(stdin.lock());
    let mut line = String::new();
    loop {
        match read_bounded_line(&mut reader, &mut line, MAX_HELPER_LINE_BYTES) {
            Ok(None) => break,
            Ok(Some(_)) => {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let resp = match serde_json::from_str::<HelperRequest>(trimmed) {
                    Ok(req) => match execute_op_local(req.op) {
                        Ok(data) => HelperResponse {
                            id: req.id,
                            ok: true,
                            data,
                            error: None,
                        },
                        Err(err) => HelperResponse {
                            id: req.id,
                            ok: false,
                            data: Value::Null,
                            error: Some(err),
                        },
                    },
                    Err(e) => HelperResponse {
                        id: 0,
                        ok: false,
                        data: Value::Null,
                        error: Some(format!("Geçersiz yardımcı isteği: {e}")),
                    },
                };
                if let Ok(json_line) = serde_json::to_string(&resp) {
                    let _ = writeln!(out, "{json_line}");
                    let _ = out.flush();
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::InvalidData => {
                let resp = HelperResponse {
                    id: 0,
                    ok: false,
                    data: Value::Null,
                    error: Some(e.to_string()),
                };
                if let Ok(json_line) = serde_json::to_string(&resp) {
                    let _ = writeln!(out, "{json_line}");
                    let _ = out.flush();
                }
                break;
            }
            Err(_) => break,
        }
    }
    0
}
