//! Privileged Polkit helper (`--privileged-helper`) and elevation client for Linux.
//!
//! Security model:
//! - The GUI never runs as `root` (keeping Wayland/X11/XDG Portals safe).
//! - When privileged hardware/storage actions are requested by a non-root user without direct
//!   `/dev/*` permissions, `authenticate()` spawns `pkexec <self> --privileged-helper` once per
//!   session and exchanges strictly typed, allowlisted `HelperOp` JSON-RPC commands over stdin/stdout.
//! - Zero shell interpolation: every binary is resolved from trusted system prefixes and invoked
//!   strictly with fixed `Command::arg` vectors.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    fs::OpenOptions,
    io::{BufRead, BufReader, Write},
    os::unix::fs::FileTypeExt,
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
    sync::Mutex,
};

mod raw_io;
mod validators;

pub(crate) use raw_io::ensure_fd_is_block_device;
use raw_io::mark_ext_bad_blocks;
pub use raw_io::{
    query_block_device_size, read_raw_device_chunk, remap_raw_device_sector, trim_mount_point_local,
};
pub use validators::{
    decode_hex, encode_hex, find_trusted_binary, is_valid_block_dev_path,
    validate_writable_sysfs_path,
};
use validators::{
    resolve_smartctl_trusted, smartctl_exit_status, validate_device_type,
    validate_local_mount_or_path, validate_safe_sysfs_value,
};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum HelperOp {
    Ping,
    SmartScan {
        open: bool,
    },
    SmartQuery {
        device: String,
        device_type: Option<String>,
        mode: String, // "info" | "health" | "all"
    },
    NativeSmartQuery {
        device: String,
        kind: Option<String>,
        meta: Option<Value>,
        #[serde(default)]
        include_logs: bool,
    },
    NativeNvmeLogsQuery {
        device: String,
    },
    SmartSelfTest {
        device: String,
        device_type: Option<String>,
        mode: String, // "short" | "long" | "abort"
    },
    SmartApm {
        device: String,
        device_type: Option<String>,
        level: u8,
    },
    FsTrim {
        mount_point: String,
    },
    WriteSysfs {
        path: String,
        value: String,
    },
    HdparmWriteCache {
        device: String,
        enable: bool,
    },
    HdparmApm {
        device: String,
        level: u8,
    },
    SystemctlFstrimTimer {
        enable: bool,
    },
    RawDeviceSize {
        device: String,
    },
    RawDeviceRead {
        device: String,
        offset: u64,
        len: usize,
        direct: bool,
        include_data: bool,
    },
    RawDeviceRemapSector {
        device: String,
        offset: u64,
        len: usize,
        verify_limit_ms: f64,
    },
    ExtBadBlocksMark {
        device: String,
        block_size: u32,
        blocks: Vec<u64>,
    },
    FsCheckReadOnly {
        device: String,
        fstype: String,
    },
    FsDefrag {
        path: String,
        fstype: String,
    },
}

#[derive(Debug, Serialize, Deserialize)]
struct HelperRequest {
    id: u64,
    #[serde(flatten)]
    op: HelperOp,
}

#[derive(Debug, Serialize, Deserialize)]
struct HelperResponse {
    id: u64,
    ok: bool,
    #[serde(default)]
    data: Value,
    #[serde(default)]
    error: Option<String>,
}

struct HelperSession {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: u64,
}

impl Drop for HelperSession {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

static HELPER: Mutex<Option<HelperSession>> = Mutex::new(None);

pub fn is_root() -> bool {
    unsafe { libc::geteuid() == 0 }
}

pub fn is_helper_active() -> bool {
    let mut guard = HELPER.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(sess) = guard.as_mut() {
        match sess.child.try_wait() {
            Ok(None) => return true,
            _ => {
                *guard = None;
            }
        }
    }
    false
}

pub fn is_elevated() -> bool {
    is_root() || is_helper_active()
}

pub fn has_direct_device_access(device: &str) -> bool {
    if !is_valid_block_dev_path(device) {
        return false;
    }
    if is_root() {
        return true;
    }
    OpenOptions::new().read(true).open(device).is_ok()
}

pub fn shutdown_helper() {
    let mut guard = HELPER.lock().unwrap_or_else(|e| e.into_inner());
    *guard = None;
}

pub fn authenticate() -> Result<(), String> {
    if is_root() {
        return Ok(());
    }
    if is_helper_active() {
        return call(HelperOp::Ping).map(|_| ());
    }
    let exe = std::env::current_exe().map_err(|e| format!("Yürütülebilir yol bulunamadı: {e}"))?;
    let exe_str = exe
        .to_str()
        .ok_or_else(|| "Geçersiz UTF-8 uygulama yolu.".to_string())?;
    let pkexec = find_trusted_binary(&["pkexec"]).ok_or_else(|| {
        "Polkit (pkexec) bulunamadı. Yetki yükseltme için pkexec veya sudo kullanın.".to_string()
    })?;

    let mut child = Command::new(pkexec)
        .arg(exe_str)
        .arg("--privileged-helper")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("pkexec başlatılamadı: {e}"))?;

    let stdin = child
        .stdin
        .take()
        .ok_or_else(|| "Yardımcı girdi akışı açılamadı.".to_string())?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| "Yardımcı çıktı akışı açılamadı.".to_string())?;

    let mut sess = HelperSession {
        child,
        stdin,
        stdout: BufReader::new(stdout),
        next_id: 1,
    };

    match send_on_session(&mut sess, HelperOp::Ping) {
        Ok(_) => {
            let mut guard = HELPER.lock().unwrap_or_else(|e| e.into_inner());
            *guard = Some(sess);
            Ok(())
        }
        Err(e) => {
            use std::io::Read as _;
            let _ = sess.child.kill();
            let mut stderr_str = String::new();
            if let Some(mut se) = sess.child.stderr.take() {
                let _ = se.read_to_string(&mut stderr_str);
            }
            let _ = sess.child.wait();
            let stderr = stderr_str.trim();
            if stderr.is_empty() {
                Err(format!(
                    "Polkit yetkilendirmesi reddedildi veya başarısız oldu: {e}"
                ))
            } else {
                Err(format!("Polkit yetkilendirmesi başarısız: {stderr}"))
            }
        }
    }
}

pub fn call(op: HelperOp) -> Result<Value, String> {
    if is_root() {
        return execute_op_local(op);
    }
    let mut guard = HELPER.lock().unwrap_or_else(|e| e.into_inner());
    let sess = guard.as_mut().ok_or_else(|| {
        "Yönetici yetki oturumu aktif değil; önce Polkit ile yetki verin.".to_string()
    })?;
    match sess.child.try_wait() {
        Ok(None) => {}
        _ => {
            *guard = None;
            return Err("Yetkili yardımcı süreç sonlandı; yeniden doğrulayın.".into());
        }
    }
    send_on_session(sess, op)
}

fn send_on_session(sess: &mut HelperSession, op: HelperOp) -> Result<Value, String> {
    let id = sess.next_id;
    sess.next_id = sess.next_id.wrapping_add(1);
    let req = HelperRequest { id, op };
    let line = serde_json::to_string(&req).map_err(|e| e.to_string())?;
    writeln!(sess.stdin, "{line}").map_err(|e| format!("Yardımcıya yazılamadı: {e}"))?;
    sess.stdin
        .flush()
        .map_err(|e| format!("Yardımcı akışı gönderilemedi: {e}"))?;

    let mut resp_line = String::new();
    let n = sess
        .stdout
        .read_line(&mut resp_line)
        .map_err(|e| format!("Yardımcı yanıtı okunamadı: {e}"))?;
    if n == 0 {
        return Err("Yetkili yardımcı bağlantısı kapandı.".into());
    }
    let resp: HelperResponse = serde_json::from_str(resp_line.trim())
        .map_err(|e| format!("Yardımcı JSON yanıtı bozuk: {e}"))?;
    if resp.id != id {
        return Err("Yardımcı istek/yanıt kimliği uyuşmuyor.".into());
    }
    if resp.ok {
        Ok(resp.data)
    } else {
        Err(resp
            .error
            .unwrap_or_else(|| "Yardımcı işlem hatası.".into()))
    }
}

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

fn read_bounded_line<R: BufRead>(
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

#[cfg(test)]
mod tests {
    use super::validators::{
        is_executable_file, smartctl_exit_status, validate_device_type, validate_safe_sysfs_value,
    };
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn is_executable_file_requires_mode_exec_bit() {
        let dir = tempfile::tempdir().unwrap();
        let non_exec = dir.path().join("smartctl_nonexec");
        std::fs::write(&non_exec, b"dummy").unwrap();
        std::fs::set_permissions(&non_exec, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(!is_executable_file(&non_exec));

        let exec = dir.path().join("smartctl_exec");
        std::fs::write(&exec, b"dummy").unwrap();
        std::fs::set_permissions(&exec, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(is_executable_file(&exec));
        assert!(!is_executable_file(dir.path()));
    }

    #[test]
    fn read_raw_device_chunk_rejects_overflowing_offset_before_opening() {
        let err = read_raw_device_chunk("/dev/sda", u64::MAX, 512, false, false).unwrap_err();
        assert!(err.contains("exceeds off_t range"), "unexpected err: {err}");
    }

    #[test]
    fn smartctl_exit_status_maps_signal_and_negative_codes_to_255() {
        assert_eq!(smartctl_exit_status(Some(0)), 0);
        assert_eq!(smartctl_exit_status(Some(4)), 4);
        assert_eq!(smartctl_exit_status(Some(-1)), 255);
        assert_eq!(smartctl_exit_status(None), 255);
    }

    #[test]
    fn remap_raw_device_sector_enforces_alignment_bounds_and_path_allowlist() {
        assert!(remap_raw_device_sector("/dev/mem", 0, 4096, 80.0).is_err());
        assert!(remap_raw_device_sector("/dev/sda", 512, 4096, 80.0).is_err());
        assert!(remap_raw_device_sector("/dev/sda", 0, 512, 80.0).is_err());
        assert!(remap_raw_device_sector("/dev/sda", 0, 2 * 1024 * 1024, 80.0).is_err());
        let overflow = remap_raw_device_sector("/dev/sda", u64::MAX - 4095, 4096, 80.0);
        assert!(overflow.is_err());
        assert!(mark_ext_bad_blocks("/dev/sda1", 512, &[1]).is_err());
        assert!(mark_ext_bad_blocks("/dev/sda1", 4096, &[]).is_err());
    }

    #[test]
    fn remap_raw_device_sector_rejects_end_offset_exceeding_off64() {
        let near_max_aligned = (i64::MAX as u64) & !4095u64;
        let err = remap_raw_device_sector("/dev/sda", near_max_aligned, 8192, 80.0).unwrap_err();
        assert!(
            err.contains("off64_t") || err.contains("range"),
            "err: {err}"
        );
    }

    #[test]
    fn read_bounded_line_accepts_within_limit_and_rejects_oversized() {
        let mut cursor = std::io::Cursor::new(b"hello\nworld".as_slice());
        let mut line = String::new();
        assert_eq!(
            read_bounded_line(&mut cursor, &mut line, 16).unwrap(),
            Some(6)
        );
        assert_eq!(line, "hello\n");
        assert_eq!(
            read_bounded_line(&mut cursor, &mut line, 16).unwrap(),
            Some(5)
        );
        assert_eq!(line, "world");
        assert_eq!(read_bounded_line(&mut cursor, &mut line, 16).unwrap(), None);

        let mut big = std::io::Cursor::new(vec![b'a'; 64]);
        let err = read_bounded_line(&mut big, &mut line, 32).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
    }

    #[test]
    fn execute_op_local_rejects_zero_apm_level() {
        let smart_err = execute_op_local(HelperOp::SmartApm {
            device: "/dev/sda".into(),
            device_type: None,
            level: 0,
        })
        .unwrap_err();
        assert!(smart_err.contains("Invalid APM level 0"), "{smart_err}");

        let hdparm_err = execute_op_local(HelperOp::HdparmApm {
            device: "/dev/sda".into(),
            level: 0,
        })
        .unwrap_err();
        assert!(hdparm_err.contains("Invalid APM level 0"), "{hdparm_err}");
    }

    #[test]
    fn hex_codecs_and_allowlist_validators_cover_edge_cases() {
        assert_eq!(encode_hex(&[]), "");
        assert_eq!(encode_hex(&[0x00, 0xAB, 0xFF]), "00abff");
        assert_eq!(decode_hex("").unwrap(), Vec::<u8>::new());
        assert_eq!(decode_hex("00ABff").unwrap(), vec![0x00, 0xAB, 0xFF]);
        assert!(decode_hex("abc").is_err());
        assert!(decode_hex("zz").is_err());
        assert!(decode_hex("ş").is_err());

        assert!(is_valid_block_dev_path("/dev/nvme0n1"));
        assert!(is_valid_block_dev_path("/dev/disk/by-id/nvme-eui.001122"));
        assert!(!is_valid_block_dev_path("/dev/mem"));
        assert!(!is_valid_block_dev_path("/dev/tty0"));
        assert!(!is_valid_block_dev_path("/dev/sda/../mem"));
        assert!(!is_valid_block_dev_path("/dev/sda\0"));
        assert!(!is_valid_block_dev_path(&format!(
            "/dev/{}",
            "a".repeat(130)
        )));

        assert!(validate_writable_sysfs_path("/sys/module/pcie_aspm/parameters/policy").is_ok());
        assert!(validate_writable_sysfs_path("/proc/sys/vm/swappiness").is_ok());
        assert!(validate_writable_sysfs_path("/sys/block/nvme0n1/queue/scheduler").is_ok());
        assert!(validate_writable_sysfs_path("/sys/block/sda/device/delete").is_err());
        assert!(validate_writable_sysfs_path("/sys/block/../kernel/foo").is_err());

        assert_eq!(
            validate_safe_sysfs_value(" mq-deadline ").unwrap(),
            "mq-deadline"
        );
        assert!(validate_safe_sysfs_value("").is_err());
        assert!(validate_safe_sysfs_value("none;rm").is_err());

        assert!(validate_device_type(&Some("sat,12".into())).is_ok());
        assert!(validate_device_type(&Some("".into())).is_err());
        assert!(validate_device_type(&Some("-d".into())).is_err());
        assert!(validate_device_type(&Some("sat;id".into())).is_err());
    }
}
