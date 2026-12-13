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
use serde_json::Value;
use std::{
    fs::OpenOptions,
    io::{BufRead, BufReader, Write},
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
    sync::Mutex,
};

mod ops;
mod raw_io;
mod validators;

pub use ops::{execute_op_local, run_helper_stdio};
pub(crate) use raw_io::ensure_fd_is_block_device;
pub use raw_io::{
    query_block_device_size, read_raw_device_chunk, remap_raw_device_sector, trim_mount_point_local,
};
pub use validators::{
    decode_hex, encode_hex, find_trusted_binary, is_valid_block_dev_path,
    validate_writable_sysfs_path,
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
pub(super) struct HelperRequest {
    pub(super) id: u64,
    #[serde(flatten)]
    pub(super) op: HelperOp,
}

#[derive(Debug, Serialize, Deserialize)]
pub(super) struct HelperResponse {
    pub(super) id: u64,
    pub(super) ok: bool,
    #[serde(default)]
    pub(super) data: Value,
    #[serde(default)]
    pub(super) error: Option<String>,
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

#[cfg(test)]
mod tests {
    use super::ops::read_bounded_line;
    use super::raw_io::mark_ext_bad_blocks;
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
