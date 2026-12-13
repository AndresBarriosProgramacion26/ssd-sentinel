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
    os::unix::fs::{FileTypeExt, OpenOptionsExt},
    os::unix::io::AsRawFd,
    path::{Path, PathBuf},
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
    sync::Mutex,
    time::Instant,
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

fn is_executable_file(path: &Path) -> bool {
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

fn validate_safe_sysfs_value(value: &str) -> Result<String, String> {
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

fn validate_device_type(dt: &Option<String>) -> Result<(), String> {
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

fn validate_local_mount_or_path(p: &str) -> Result<PathBuf, String> {
    if !p.starts_with('/') || p.contains('\0') || p.split('/').any(|c| c == "..") {
        return Err("Geçersiz yerel Linux yolu.".into());
    }
    let pb = PathBuf::from(p);
    if !pb.exists() {
        return Err(format!("Yol bulunamadı: {p}"));
    }
    Ok(pb)
}

fn resolve_smartctl_trusted() -> Result<PathBuf, String> {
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

fn smartctl_exit_status(code: Option<i32>) -> u32 {
    code.filter(|&c| c >= 0).map_or(255, |c| c as u32)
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

#[repr(C)]
struct FitrimRange {
    start: u64,
    len: u64,
    minlen: u64,
}

#[cfg(target_pointer_width = "64")]
const BLKGETSIZE64: libc::c_ulong = 0x8008_1272;
#[cfg(target_pointer_width = "32")]
const BLKGETSIZE64: libc::c_ulong = 0x8004_1272;
// FITRIM = _IOWR('X', 121, struct fstrim_range) = 0xC0185879
const FITRIM_IOCTL: libc::c_ulong = 0xC018_5879;
// BLKFLSBUF = _IO(0x12, 97) = 0x1261
const BLKFLSBUF: libc::c_ulong = 0x0000_1261;

pub(crate) fn ensure_fd_is_block_device(file: &std::fs::File, device: &str) -> Result<(), String> {
    let meta = file
        .metadata()
        .map_err(|e| format!("{device} incelenemedi: {e}"))?;
    if !meta.file_type().is_block_device() {
        return Err(format!("{device} bir blok aygıtı değil."));
    }
    Ok(())
}

struct RawAlignedBuf {
    ptr: *mut u8,
    layout: std::alloc::Layout,
}

impl RawAlignedBuf {
    fn new_zeroed(aligned_len: usize) -> Result<Self, String> {
        let layout = std::alloc::Layout::from_size_align(aligned_len, 4096)
            .map_err(|e| format!("Bellek hizalaması başarısız: {e}"))?;
        let ptr = unsafe { std::alloc::alloc_zeroed(layout) };
        if ptr.is_null() {
            return Err("4K hizalı okuma arabelleği ayrılamadı.".into());
        }
        Ok(Self { ptr, layout })
    }

    fn as_mut_slice(&mut self, len: usize) -> &mut [u8] {
        unsafe { std::slice::from_raw_parts_mut(self.ptr, len) }
    }
}

impl Drop for RawAlignedBuf {
    fn drop(&mut self) {
        unsafe { std::alloc::dealloc(self.ptr, self.layout) };
    }
}

pub fn query_block_device_size(device: &str) -> Result<u64, String> {
    if !is_valid_block_dev_path(device) {
        return Err("Geçersiz blok aygıt yolu.".into());
    }
    let file = OpenOptions::new()
        .read(true)
        .open(device)
        .map_err(|e| format!("{device} açılamadı: {e}"))?;
    ensure_fd_is_block_device(&file, device)?;
    let mut bytes: u64 = 0;
    let rc = unsafe { libc::ioctl(file.as_raw_fd(), BLKGETSIZE64 as _, &mut bytes) };
    if rc != 0 {
        return Err(format!(
            "BLKGETSIZE64 başarısız ({device}): {}",
            std::io::Error::last_os_error()
        ));
    }
    Ok(bytes)
}

pub fn read_raw_device_chunk(
    device: &str,
    offset: u64,
    len: usize,
    direct: bool,
    include_data: bool,
) -> Result<Value, String> {
    if !is_valid_block_dev_path(device) {
        return Err("Geçersiz blok aygıt yolu.".into());
    }
    let raw_offset = libc::off64_t::try_from(offset)
        .map_err(|_| format!("Invalid LBA offset {offset}: exceeds off_t range"))?;
    let clamped_len = len.clamp(512, 8 * 1024 * 1024);
    let aligned_len = clamped_len.div_ceil(4096) * 4096;

    let (mut file, mut used_direct) = if direct {
        match OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECT)
            .open(device)
        {
            Ok(f) => (f, true),
            Err(_) => (
                OpenOptions::new()
                    .read(true)
                    .open(device)
                    .map_err(|e| format!("{device} açılamadı: {e}"))?,
                false,
            ),
        }
    } else {
        (
            OpenOptions::new()
                .read(true)
                .open(device)
                .map_err(|e| format!("{device} açılamadı: {e}"))?,
            false,
        )
    };
    ensure_fd_is_block_device(&file, device)?;

    // Allocate 4K-aligned buffer so O_DIRECT works cleanly across all block drivers.
    let mut aligned_buf = RawAlignedBuf::new_zeroed(aligned_len)?;
    let buf = aligned_buf.as_mut_slice(aligned_len);

    let started = Instant::now();
    let mut read_req = if used_direct {
        aligned_len
    } else {
        clamped_len
    };
    let read_bytes = loop {
        let rc = unsafe {
            libc::pread64(
                file.as_raw_fd(),
                buf.as_mut_ptr().cast::<libc::c_void>(),
                read_req,
                raw_offset,
            )
        };
        if rc >= 0 {
            break rc as usize;
        }
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::EINTR) {
            continue;
        }
        if used_direct && err.raw_os_error() == Some(libc::EINVAL) {
            file = OpenOptions::new()
                .read(true)
                .open(device)
                .map_err(|e| format!("{device} açılamadı: {e}"))?;
            ensure_fd_is_block_device(&file, device)?;
            used_direct = false;
            read_req = clamped_len;
            continue;
        }
        return Err(format!("Ham okuma hatası (LBA offset {offset}): {err}"));
    };
    let elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;

    let n = read_bytes.min(clamped_len);
    let hex = if include_data {
        Value::String(encode_hex(&buf[..n]))
    } else {
        Value::Null
    };
    Ok(json!({
        "bytes_read": n,
        "latency_ms": elapsed_ms,
        "data_hex": hex
    }))
}

/// Performs a bounded, 4K-aligned `O_DIRECT | O_SYNC` zero-write + read-back verification
/// on an **unmounted rotational HDD** block range to trigger firmware pending-sector remap.
///
/// Safety invariants enforced at the privileged boundary (S6, S9):
/// - Strict block-device path validation + post-open `fstat` `S_IFBLK` + `BLKGETSIZE64` bounds.
/// - Refuses any non-rotational SSD/NVMe (`queue/rotational == 0`).
/// - Refuses if ANY overlapping partition or whole-disk mount exists in `/proc/self/mountinfo`.
/// - Requires 4096-byte aligned `offset` and `len` within `4 KiB..=1 MiB`.
pub fn remap_raw_device_sector(
    device: &str,
    offset: u64,
    len: usize,
    verify_limit_ms: f64,
) -> Result<Value, String> {
    if !is_valid_block_dev_path(device) {
        return Err("Geçersiz blok aygıt yolu.".into());
    }
    if !offset.is_multiple_of(4096) {
        return Err(format!(
            "Ham sektör onarım ofseti 4096 bayt hizalı olmalıdır (ofset {offset})."
        ));
    }
    if !(4096..=1024 * 1024).contains(&len) || !len.is_multiple_of(4096) {
        return Err(format!(
            "Ham sektör onarım uzunluğu 4 KiB–1 MiB arası 4096 katı olmalıdır ({len})."
        ));
    }
    let end = offset
        .checked_add(len as u64)
        .ok_or_else(|| "Target sector range overflow.".to_string())?;
    let raw_offset = libc::off64_t::try_from(offset)
        .map_err(|_| format!("Invalid LBA offset {offset}: exceeds off64_t range"))?;
    let _ = libc::off64_t::try_from(end)
        .map_err(|_| format!("Invalid LBA end offset {end}: exceeds off64_t range"))?;

    if crate::platform_linux::is_block_device_rotational(device) == Some(false) {
        return Err(
            "Ham sektör yeniden yazımı SSD/NVMe aygıtlarda kapalıdır (S6 NAND koruması).".into(),
        );
    }

    let overlapping =
        crate::platform_linux::overlapping_mounts_for_disk_range(device, offset, len as u64)?;
    if !overlapping.is_empty() {
        let mps: Vec<String> = overlapping
            .iter()
            .map(|(mp, src, ro)| format!("{mp} ({src}, {})", if *ro { "ro" } else { "rw" }))
            .collect();
        return Err(format!(
            "Güvenlik engeli: hedef sektör aralığı şu an bağlı bir bölümle çakışıyor ({}). Ham sektör onarımı için önce bölümü ayırın (umount).",
            mps.join(", ")
        ));
    }

    let (mut file, mut used_direct) = match OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_DIRECT | libc::O_SYNC)
        .open(device)
    {
        Ok(f) => (f, true),
        Err(_) => (
            OpenOptions::new()
                .read(true)
                .write(true)
                .custom_flags(libc::O_SYNC)
                .open(device)
                .map_err(|e| format!("{device} yazma için açılamadı: {e}"))?,
            false,
        ),
    };
    ensure_fd_is_block_device(&file, device)?;

    let mut disk_bytes: u64 = 0;
    let sz_rc = unsafe { libc::ioctl(file.as_raw_fd(), BLKGETSIZE64 as _, &mut disk_bytes) };
    if sz_rc != 0 {
        return Err(format!(
            "BLKGETSIZE64 başarısız ({device}): {}",
            std::io::Error::last_os_error()
        ));
    }
    if end > disk_bytes {
        return Err(format!(
            "Hedef sektör aralığı ({offset}..{end}) disk boyutunu ({disk_bytes}) aşıyor."
        ));
    }

    let mut write_buf = RawAlignedBuf::new_zeroed(len)?;
    let mut read_buf = RawAlignedBuf::new_zeroed(len)?;
    let wslice = write_buf.as_mut_slice(len);
    let rslice = read_buf.as_mut_slice(len);

    // Write zeroes in 4K-aligned direct-sync I/O so firmware recomputes ECC or reallocates.
    let t_write = Instant::now();
    let mut written_total = 0usize;
    while written_total < len {
        let rc = unsafe {
            libc::pwrite64(
                file.as_raw_fd(),
                wslice[written_total..].as_ptr().cast::<libc::c_void>(),
                len - written_total,
                raw_offset + written_total as libc::off64_t,
            )
        };
        if rc > 0 {
            written_total += rc as usize;
            continue;
        }
        if rc == 0 {
            return Err("Ham sektör yazımı beklenmeden 0 bayt döndü.".into());
        }
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::EINTR) {
            continue;
        }
        if used_direct && written_total == 0 && err.raw_os_error() == Some(libc::EINVAL) {
            file = OpenOptions::new()
                .read(true)
                .write(true)
                .custom_flags(libc::O_SYNC)
                .open(device)
                .map_err(|e| format!("{device} açılamadı: {e}"))?;
            ensure_fd_is_block_device(&file, device)?;
            used_direct = false;
            continue;
        }
        return Err(format!("Ham sektör yazma hatası (ofset {offset}): {err}"));
    }
    let _ = file.sync_data();
    let write_ms = t_write.elapsed().as_secs_f64() * 1000.0;

    // Flush Linux block buffer cache (best-effort) so read-back genuinely exercises media.
    unsafe {
        let _ = libc::ioctl(file.as_raw_fd(), BLKFLSBUF as _);
    }

    // Read-back verification.
    let t_read = Instant::now();
    let mut read_total = 0usize;
    let mut read_err: Option<String> = None;
    while read_total < len {
        let rc = unsafe {
            libc::pread64(
                file.as_raw_fd(),
                rslice[read_total..].as_mut_ptr().cast::<libc::c_void>(),
                len - read_total,
                raw_offset + read_total as libc::off64_t,
            )
        };
        if rc > 0 {
            read_total += rc as usize;
            continue;
        }
        if rc == 0 {
            read_err = Some("Geri okuma beklenmeden EOF döndü.".into());
            break;
        }
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::EINTR) {
            continue;
        }
        read_err = Some(err.to_string());
        break;
    }
    let read_ms = t_read.elapsed().as_secs_f64() * 1000.0;
    let read_ok = read_err.is_none() && read_total == len;
    let data_match = read_ok && rslice == wslice;
    let limit = if verify_limit_ms.is_finite() && verify_limit_ms > 0.0 {
        verify_limit_ms
    } else {
        80.0
    };
    let verified = data_match && read_ms <= limit;

    Ok(json!({
        "remapped": true,
        "verified": verified,
        "read_ok": read_ok,
        "data_match": data_match,
        "read_error": read_err,
        "write_ms": write_ms,
        "read_ms": read_ms,
        "verify_limit_ms": limit,
        "bytes_written": written_total,
        "direct_io": used_direct,
    }))
}

fn mark_ext_bad_blocks(device: &str, block_size: u32, blocks: &[u64]) -> Result<Value, String> {
    if !is_valid_block_dev_path(device) {
        return Err("Geçersiz blok aygıtı.".into());
    }
    if !matches!(block_size, 1024 | 2048 | 4096) {
        return Err(format!("Desteklenmeyen ext blok boyutu: {block_size}"));
    }
    if blocks.is_empty() || blocks.len() > 65536 {
        return Err("Bozuk blok listesi 1 ile 65536 arasında olmalıdır.".into());
    }
    let file = OpenOptions::new()
        .read(true)
        .open(device)
        .map_err(|e| format!("{device} açılamadı: {e}"))?;
    ensure_fd_is_block_device(&file, device)?;
    drop(file);

    let size = query_block_device_size(device)?;
    let overlapping = crate::platform_linux::overlapping_mounts_for_disk_range(device, 0, size)?;
    if !overlapping.is_empty() {
        return Err(
            "ext2/3/4 bozuk blok kaydı (e2fsck -l) için bölümün ayrılmış (unmounted) olması gerekir."
                .into(),
        );
    }

    let e2fsck = find_trusted_binary(&["e2fsck"])
        .ok_or_else(|| "e2fsck aracı sistemde kurulu değil.".to_string())?;
    let mut sorted = blocks.to_vec();
    sorted.sort_unstable();
    sorted.dedup();
    let max_block = size / u64::from(block_size);
    sorted.retain(|&b| b < max_block);
    if sorted.is_empty() {
        return Err("Geçerli bölüm aralığında işaretlenecek blok bulunamadı.".into());
    }

    let mut tmp = tempfile::Builder::new()
        .prefix("ssd-sentinel-badblocks-")
        .suffix(".txt")
        .tempfile()
        .map_err(|e| format!("Geçici badblocks listesi oluşturulamadı: {e}"))?;
    for b in &sorted {
        writeln!(tmp, "{b}").map_err(|e| e.to_string())?;
    }
    tmp.flush().map_err(|e| e.to_string())?;
    let list_path = tmp.path().to_string_lossy().into_owned();

    // `-l` appends bad blocks to the ext bad-block inode without clearing existing entries.
    let out = Command::new(e2fsck)
        .args(["-p", "-l", &list_path, device])
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("e2fsck çalıştırılamadı: {e}"))?;
    let code = out.status.code().unwrap_or(-1);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    // e2fsck exit code 0 = clean, 1 = filesystem errors corrected (normal after -l).
    let ok = matches!(code, 0 | 1);
    Ok(json!({
        "ok": ok,
        "exit_code": code,
        "marked_blocks": sorted.len(),
        "output": format!("{stdout}\n{stderr}").trim().chars().take(1800).collect::<String>()
    }))
}

pub fn trim_mount_point_local(mount_point: &str) -> Result<Value, String> {
    let mp = validate_local_mount_or_path(mount_point)?;
    if let Ok(dir) = OpenOptions::new().read(true).open(&mp) {
        let mut range = FitrimRange {
            start: 0,
            len: u64::MAX,
            minlen: 0,
        };
        let rc = unsafe { libc::ioctl(dir.as_raw_fd(), FITRIM_IOCTL as _, &mut range) };
        if rc == 0 {
            return Ok(json!({
                "status": "ok",
                "method": "FITRIM ioctl",
                "trimmed_bytes": range.len,
                "mount_point": mount_point
            }));
        }
    }
    let fstrim = find_trusted_binary(&["fstrim"])
        .ok_or_else(|| "FITRIM izni yok ve fstrim komutu bulunamadı.".to_string())?;
    let out = Command::new(fstrim)
        .arg("-v")
        .arg(mount_point)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("fstrim çalıştırılamadı: {e}"))?;
    let stdout = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_owned();
    if !out.status.success() {
        return Err(if stderr.is_empty() { stdout } else { stderr });
    }
    Ok(json!({
        "status": "ok",
        "method": "fstrim",
        "output": stdout,
        "mount_point": mount_point
    }))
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
