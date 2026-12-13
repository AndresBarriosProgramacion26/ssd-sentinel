//! Operating-system hardware discovery, identity mapping, and filesystem safety boundaries.
//!
//! Organized into focused submodules:
//! - `nvme_win`: binary NVMe Identify/Log buffer decoders and smartctl error formatting.
//! - `mapping`: 3-tier physical disk-to-volume identity matching (`attach_volumes`, `verify_disk_mapping`).
//! - `win32` (Windows): Win32 SetupAPI, DeviceIoControl, and storage performance queries.

use crate::{model::Disk, process};
use serde_json::{json, Value};
#[cfg(windows)]
use std::sync::atomic::Ordering;
use std::{
    io::Write,
    path::{Path, PathBuf},
    sync::atomic::AtomicBool,
    time::Duration,
};

mod identity;
mod mapping;
mod nvme_win;
pub use mapping::{attach_volumes, verify_disk_mapping};
pub use nvme_win::{
    build_nvme_logs_snapshot, build_nvme_smart_snapshot, format_smartctl_invalid_json_error,
    parse_pd_disk_number,
};
#[cfg(windows)]
use nvme_win::{clean_ascii, hex_bytes};

pub fn system_executable(name: &str) -> PathBuf {
    PathBuf::from(std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into()))
        .join("System32")
        .join(name)
}

pub fn is_admin() -> bool {
    #[cfg(windows)]
    {
        unsafe { windows_sys::Win32::UI::Shell::IsUserAnAdmin() != 0 }
    }
    #[cfg(target_os = "linux")]
    {
        crate::linux_priv::is_elevated()
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        false
    }
}

pub fn is_valid_volume_id(id: &str) -> bool {
    #[cfg(windows)]
    {
        id.len() == 1 && id.as_bytes()[0].is_ascii_uppercase()
    }
    #[cfg(not(windows))]
    {
        (id.len() == 1 && id.as_bytes()[0].is_ascii_uppercase())
            || (id.starts_with('/') && !id.contains('\0') && !id.split('/').any(|c| c == ".."))
    }
}

pub fn normalize_volume_id(raw: &str) -> String {
    let t = raw.trim();
    if t.starts_with('/') {
        let stripped = t.trim_end_matches('/');
        if stripped.is_empty() {
            "/".to_owned()
        } else {
            stripped.to_owned()
        }
    } else {
        t.trim_end_matches(':').to_ascii_uppercase()
    }
}

pub fn powershell(
    mode: &str,
    args: &[String],
    cancel: &AtomicBool,
    seconds: u64,
) -> Result<Value, String> {
    if !matches!(mode, "Inventory" | "Performance" | "ReTrim") {
        return Err("Geçersiz Windows sorgusu.".into());
    }
    let script_dir = if is_admin() {
        let sys_root = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into());
        let d = PathBuf::from(sys_root).join("Temp");
        if d.is_dir() && !reparse(&d) {
            d
        } else {
            std::env::temp_dir()
        }
    } else {
        std::env::temp_dir()
    };
    let script_path = script_dir.join(format!(
        "ssd-sentinel-ps-{}.ps1",
        uuid::Uuid::new_v4().simple()
    ));
    struct PsTempGuard(PathBuf);
    impl Drop for PsTempGuard {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }
    let _ps_guard = PsTempGuard(script_path.clone());
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        opts.share_mode(1); // FILE_SHARE_READ
    }
    let mut file = opts.open(&script_path).map_err(|e| e.to_string())?;
    file.write_all(include_bytes!("../../../tools/windows_metrics.ps1"))
        .map_err(|e| e.to_string())?;
    file.flush().map_err(|e| e.to_string())?;
    let mut command: Vec<String> = [
        "-NoLogo",
        "-NoProfile",
        "-NonInteractive",
        "-ExecutionPolicy",
        "Bypass",
        "-File",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    command.extend([
        script_path.to_string_lossy().into_owned(),
        "-Mode".into(),
        mode.into(),
    ]);
    command.extend_from_slice(args);
    let result = process::run(
        &system_executable("WindowsPowerShell/v1.0/powershell.exe"),
        &command,
        Duration::from_secs(seconds),
        cancel,
    )?;
    drop(file);
    if result.code != 0 {
        return Err(result.stderr.chars().take(1200).collect());
    }
    let mut value: Value = serde_json::from_str(result.stdout.trim())
        .map_err(|e| format!("Windows çıktısı okunamadı: {e}"))?;
    if mode == "Inventory" {
        let output = value["trim_output"].as_str().unwrap_or("");
        value["trim_enabled"] = output
            .lines()
            .find(|s| s.contains("NTFS DisableDeleteNotify"))
            .and_then(|s| s.split('=').nth(1))
            .and_then(|s| s.trim().chars().next())
            .filter(|c| matches!(c, '0' | '1'))
            .map(|c| json!(c == '0'))
            .unwrap_or(Value::Null);
    }
    Ok(value)
}

pub fn smart(exe: &Path, args: &[String], cancel: &AtomicBool) -> Result<Value, String> {
    let mut command = vec!["-j".into()];
    command.extend_from_slice(args);
    let direct = process::run(exe, &command, Duration::from_secs(45), cancel);
    #[cfg(target_os = "linux")]
    let direct = {
        let needs_helper = match &direct {
            Err(e) if e != process::CANCELLED => crate::linux_priv::is_helper_active(),
            Ok(out) => {
                if let Ok(val) = serde_json::from_str::<Value>(out.stdout.trim()) {
                    let exit = out.code;
                    (exit & 2 != 0
                        || val
                            .pointer("/smartctl/messages")
                            .and_then(Value::as_array)
                            .is_some_and(|m| {
                                m.iter().any(|x| {
                                    x["string"].as_str().is_some_and(|s| {
                                        s.contains("Permission denied")
                                            || s.contains("Operation not permitted")
                                    })
                                })
                            }))
                        && crate::linux_priv::is_helper_active()
                } else {
                    crate::linux_priv::is_helper_active()
                }
            }
            _ => false,
        };
        if needs_helper {
            if let Some(op) = smart_args_to_helper_op(args) {
                return crate::linux_priv::call(op);
            }
        }
        direct
    };
    let output = direct?;
    let mut value: Value = serde_json::from_str(output.stdout.trim())
        .map_err(|_| format_smartctl_invalid_json_error(output.code, &output.stderr))?;
    if !value.is_object() {
        return Err("SMART çıktısı nesne değil.".into());
    }
    if !value["smartctl"].is_object() {
        value["smartctl"] = json!({});
    }
    value["smartctl"]["exit_status"] = json!(output.code);
    Ok(value)
}

#[cfg(target_os = "linux")]
fn smart_args_to_helper_op(args: &[String]) -> Option<crate::linux_priv::HelperOp> {
    use crate::linux_priv::HelperOp;
    if args.iter().any(|a| a == "--scan-open") {
        return Some(HelperOp::SmartScan { open: true });
    }
    if args.iter().any(|a| a == "--scan") {
        return Some(HelperOp::SmartScan { open: false });
    }
    let device = args.last()?.clone();
    if !device.starts_with("/dev/") {
        return None;
    }
    let device_type = args.windows(2).find(|w| w[0] == "-d").map(|w| w[1].clone());
    if args.iter().any(|a| a == "-X") {
        return Some(HelperOp::SmartSelfTest {
            device,
            device_type,
            mode: "abort".into(),
        });
    }
    if let Some(t_arg) = args
        .windows(2)
        .find(|w| w[0] == "-t")
        .map(|w| w[1].as_str())
    {
        return Some(HelperOp::SmartSelfTest {
            device,
            device_type,
            mode: t_arg.to_owned(),
        });
    }
    if let Some(s_arg) = args
        .windows(2)
        .find(|w| w[0] == "-s")
        .map(|w| w[1].as_str())
    {
        if let Some(lvl_str) = s_arg.strip_prefix("apm,") {
            if let Ok(level) = lvl_str.parse::<u8>() {
                return Some(HelperOp::SmartApm {
                    device,
                    device_type,
                    level,
                });
            }
        }
    }
    let mode = if args.iter().any(|a| a == "-a") {
        "all"
    } else if args.iter().any(|a| a == "-H" || a == "-A") {
        "health"
    } else {
        "info"
    };
    Some(HelperOp::SmartQuery {
        device,
        device_type,
        mode: mode.into(),
    })
}

#[cfg(windows)]
mod win32;

pub fn native_nvme_smart_snapshot(disk_number: u32, device_name: &str) -> Option<Value> {
    #[cfg(windows)]
    {
        win32::read_nvme_smart_snapshot(disk_number, device_name)
    }
    #[cfg(not(windows))]
    {
        let _ = (disk_number, device_name);
        None
    }
}

pub fn native_nvme_logs_snapshot(disk_number: u32) -> Option<Value> {
    #[cfg(windows)]
    {
        win32::read_nvme_logs_snapshot(disk_number)
    }
    #[cfg(not(windows))]
    {
        let _ = disk_number;
        None
    }
}

pub fn native_nvme_smart_snapshot_for_disk(disk: &Disk) -> Option<Value> {
    if disk.protocol.as_deref() != Some("NVMe") {
        return None;
    }
    let disk_number = disk
        .os_disk_number
        .and_then(|n| u32::try_from(n).ok())
        .or_else(|| parse_pd_disk_number(&disk.device))?;
    native_nvme_smart_snapshot(disk_number, &disk.device)
}

pub fn native_nvme_logs_snapshot_for_disk(disk: &Disk) -> Option<Value> {
    if disk.protocol.as_deref() != Some("NVMe") {
        return None;
    }
    let disk_number = disk
        .os_disk_number
        .and_then(|n| u32::try_from(n).ok())
        .or_else(|| parse_pd_disk_number(&disk.device))?;
    native_nvme_logs_snapshot(disk_number)
}

pub fn inventory(cancel: &AtomicBool) -> Result<Value, String> {
    #[cfg(windows)]
    {
        win32::inventory(cancel)
    }
    #[cfg(target_os = "linux")]
    {
        crate::platform_linux::inventory(cancel)
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        let _ = cancel;
        Ok(
            json!({"disks":[],"trim_enabled":null,"system_tuning":{},"error":"Desteklenmeyen işletim sistemi."}),
        )
    }
}

pub fn check_filesystem(volume: &Value, ntfs_only: bool) -> Result<(), String> {
    #[cfg(windows)]
    {
        if ntfs_only && volume["filesystem"] != "NTFS" {
            return Err("chkdsk /scan yalnız güncel NTFS bölümünde sunulur.".into());
        }
        if !matches!(volume["filesystem"].as_str(), Some("NTFS" | "ReFS")) {
            return Err("Yalnız NTFS / ReFS destekleniyor.".into());
        }
        Ok(())
    }
    #[cfg(target_os = "linux")]
    {
        let fs = volume["filesystem"]
            .as_str()
            .unwrap_or("")
            .to_ascii_uppercase();
        if ntfs_only && !matches!(fs.as_str(), "NTFS" | "NTFS3" | "FUSEBLK") {
            return Err("Bu işlem yalnızca NTFS bölümü gerektirir.".into());
        }
        if !matches!(
            fs.as_str(),
            "EXT4"
                | "EXT3"
                | "EXT2"
                | "BTRFS"
                | "XFS"
                | "F2FS"
                | "ZFS"
                | "BCACHEFS"
                | "NTFS"
                | "NTFS3"
                | "FUSEBLK"
                | "REFS"
                | "VFAT"
                | "EXFAT"
                | "FAT32"
        ) {
            return Err(format!("Desteklenmeyen dosya sistemi: {fs}"));
        }
        Ok(())
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        let _ = (volume, ntfs_only);
        Err("Desteklenmeyen platform.".into())
    }
}

pub fn pin_directory(path: &Path) -> Result<std::fs::File, String> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options
            .access_mode(windows_sys::Win32::Storage::FileSystem::FILE_READ_ATTRIBUTES)
            .share_mode(3)
            .custom_flags(0x02000000 | 0x00200000);
    }
    options.open(path).map_err(|e| e.to_string())
}

pub fn delete_owned(path: &Path, identity: &same_file::Handle) -> Result<(), String> {
    #[cfg(windows)]
    {
        use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
        use windows_sys::Win32::Storage::FileSystem::{
            FileDispositionInfo, SetFileInformationByHandle, DELETE, FILE_DISPOSITION_INFO,
            FILE_READ_ATTRIBUTES,
        };
        let file = std::fs::OpenOptions::new()
            .access_mode(DELETE | FILE_READ_ATTRIBUTES)
            .share_mode(3)
            .custom_flags(0x02000000 | 0x00200000)
            .open(path)
            .map_err(|e| e.to_string())?;
        if same_file::Handle::from_file(file.try_clone().map_err(|e| e.to_string())?)
            .map_err(|e| e.to_string())?
            != *identity
        {
            return Err("Silinecek dosyanın gerçek kimliği değişti; silme reddedildi.".into());
        }
        let info = FILE_DISPOSITION_INFO { DeleteFile: true };
        let ok = unsafe {
            SetFileInformationByHandle(
                file.as_raw_handle(),
                FileDispositionInfo,
                (&info as *const FILE_DISPOSITION_INFO).cast(),
                std::mem::size_of_val(&info) as u32,
            )
        };
        if ok == 0 {
            return Err(std::io::Error::last_os_error().to_string());
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        if same_file::Handle::from_path(path).map_err(|e| e.to_string())? != *identity {
            return Err("Dosya kimliği değişti.".into());
        }
        if path.is_dir() {
            std::fs::remove_dir(path)
        } else {
            std::fs::remove_file(path)
        }
        .map_err(|e| e.to_string())
    }
}

pub fn latency_ms(before: &Value, after: &Value) -> Option<f64> {
    let number = |v: &Value, key: &str| -> Option<u128> { v[key].as_str()?.parse().ok() };
    let frequency = number(after, "frequency")?;
    if frequency == 0 || frequency != number(before, "frequency")? {
        return None;
    }
    let ticks = number(after, "ticks")?.checked_sub(number(before, "ticks")?)?;
    let operations = number(after, "operations")?.checked_sub(number(before, "operations")?)?;
    if operations == 0 {
        return None;
    }
    let value = ticks as f64 / frequency as f64 / operations as f64 * 1000.0;
    value.is_finite().then_some(value)
}

pub fn performance(previous: &mut Value, cancel: &AtomicBool) -> Result<Value, String> {
    #[cfg(windows)]
    {
        win32::performance(previous, cancel)
    }
    #[cfg(target_os = "linux")]
    {
        crate::platform_linux::performance(previous, cancel)
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        let _ = (previous, cancel);
        Ok(json!({"disks":[],"error":"Desteklenmeyen işletim sistemi."}))
    }
}

pub fn volume_root(letter: &str) -> Result<PathBuf, String> {
    #[cfg(windows)]
    {
        if letter.len() != 1 || !letter.as_bytes()[0].is_ascii_uppercase() {
            return Err("Geçersiz bölüm harfi.".into());
        }
        let root = format!("{letter}:\\");
        let wide: Vec<u16> = root.encode_utf16().chain(Some(0)).collect();
        if !matches!(
            unsafe { windows_sys::Win32::Storage::FileSystem::GetDriveTypeW(wide.as_ptr()) },
            2 | 3
        ) {
            return Err("Yalnız yerel disk bölümleri test edilebilir.".into());
        }
        Ok(root.into())
    }
    #[cfg(target_os = "linux")]
    {
        if !letter.starts_with('/') || letter.contains('\0') || letter.split('/').any(|c| c == "..")
        {
            return Err("Geçersiz Linux bağlama noktası.".into());
        }
        let pb = PathBuf::from(letter);
        if !pb.is_dir() {
            return Err(format!("Bağlama noktası bulunamadı: {letter}"));
        }
        Ok(pb)
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        let _ = letter;
        Err("Bu işlem bu platformda desteklenmiyor.".into())
    }
}

pub fn reparse(path: &Path) -> bool {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return true;
    };
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        meta.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    {
        meta.file_type().is_symlink()
    }
}

pub fn file_within(file: &std::fs::File, root: &Path) -> Result<(), String> {
    let root = root.canonicalize().map_err(|e| e.to_string())?;
    #[cfg(windows)]
    let actual = {
        use std::os::windows::io::AsRawHandle;
        let mut text = vec![0u16; 32768];
        let n = unsafe {
            windows_sys::Win32::Storage::FileSystem::GetFinalPathNameByHandleW(
                file.as_raw_handle(),
                text.as_mut_ptr(),
                text.len() as u32,
                0,
            )
        } as usize;
        if n == 0 || n >= text.len() {
            return Err("Dosyanın gerçek hedefi doğrulanamadı.".into());
        }
        PathBuf::from(String::from_utf16(&text[..n]).map_err(|e| e.to_string())?)
    };
    #[cfg(not(windows))]
    let actual = {
        use std::os::unix::io::AsRawFd;
        std::fs::read_link(format!("/proc/self/fd/{}", file.as_raw_fd()))
            .map_err(|e| e.to_string())?
    };
    if actual.starts_with(root) {
        Ok(())
    } else {
        Err("Açılan dosya doğrulanan bölümün dışında.".into())
    }
}

/// Discovers `smartctl` on the host platform.
pub fn discover_smartctl() -> PathBuf {
    #[cfg(target_os = "linux")]
    {
        crate::platform_linux::discover_smartctl()
    }
    #[cfg(windows)]
    {
        if let Some(sibling) = std::env::current_exe().ok().and_then(|exe| {
            exe.parent().map(|dir| {
                let raw = dir.join("smartmontools/bin/smartctl.exe");
                PathBuf::from(raw.to_string_lossy().trim_start_matches("\\\\?\\"))
            })
        }) {
            if sibling.is_file() {
                return sibling;
            }
        }
        system_executable("smartctl.exe")
    }
    #[cfg(not(any(target_os = "linux", windows)))]
    {
        system_executable("smartctl.exe")
    }
}

/// Maps a Win32 `LANGID` (`GetUserDefaultUILanguage`) to `"tr"` or `"en"`.
///
/// Only Turkish primary language (`0x1f`) maps to `"tr"`; every other language
/// defaults to `"en"` so international Windows systems fall back to English.
pub fn language_from_win32_lang_id(lang_id: u16) -> &'static str {
    const LANG_TURKISH: u16 = 0x1f;
    if (lang_id & 0x03ff) == LANG_TURKISH {
        "tr"
    } else {
        "en"
    }
}

/// Detects the operating system UI language (`"tr"` or `"en"`).
pub fn detect_system_language() -> &'static str {
    #[cfg(windows)]
    {
        let lang_id = unsafe { windows_sys::Win32::Globalization::GetUserDefaultUILanguage() };
        language_from_win32_lang_id(lang_id)
    }
    #[cfg(not(windows))]
    {
        for var in ["LC_ALL", "LC_MESSAGES", "LANG"] {
            if let Ok(val) = std::env::var(var) {
                let norm = val.trim().to_ascii_lowercase();
                if norm.is_empty() {
                    continue;
                }
                return if norm == "tr" || norm.starts_with("tr_") || norm.starts_with("tr-") {
                    "tr"
                } else {
                    "en"
                };
            }
        }
        "en"
    }
}

#[cfg(test)]
mod tests {
    use super::language_from_win32_lang_id;

    #[test]
    fn win32_lang_id_maps_turkish_to_tr_and_others_to_en() {
        assert_eq!(language_from_win32_lang_id(0x041F), "tr");
        assert_eq!(language_from_win32_lang_id(0x0409), "en");
        assert_eq!(language_from_win32_lang_id(0x0809), "en");
        assert_eq!(language_from_win32_lang_id(0x0407), "en");
        assert_eq!(language_from_win32_lang_id(0), "en");
    }
}

#[cfg(all(test, target_os = "linux"))]
mod linux_helper_map_tests {
    use super::*;
    use crate::linux_priv::HelperOp;

    fn vecs(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn smart_args_to_helper_op_maps_all_supported_smartctl_invocations() {
        assert!(matches!(
            smart_args_to_helper_op(&vecs(&["--scan"])),
            Some(HelperOp::SmartScan { open: false })
        ));
        assert!(matches!(
            smart_args_to_helper_op(&vecs(&["--scan-open"])),
            Some(HelperOp::SmartScan { open: true })
        ));
        assert!(matches!(
            smart_args_to_helper_op(&vecs(&["-d", "nvme", "-t", "short", "/dev/nvme0"])),
            Some(HelperOp::SmartSelfTest { ref device, ref device_type, ref mode })
            if device == "/dev/nvme0" && device_type.as_deref() == Some("nvme") && mode == "short"
        ));
        assert!(matches!(
            smart_args_to_helper_op(&vecs(&["-X", "/dev/sda"])),
            Some(HelperOp::SmartSelfTest { ref mode, .. }) if mode == "abort"
        ));
        assert!(matches!(
            smart_args_to_helper_op(&vecs(&["-d", "sat", "-s", "apm,128", "/dev/sda"])),
            Some(HelperOp::SmartApm { ref device, ref device_type, level: 128 })
            if device == "/dev/sda" && device_type.as_deref() == Some("sat")
        ));
        assert!(matches!(
            smart_args_to_helper_op(&vecs(&["-a", "/dev/sda"])),
            Some(HelperOp::SmartQuery { ref mode, .. }) if mode == "all"
        ));
        assert!(matches!(
            smart_args_to_helper_op(&vecs(&["-i", "-H", "-A", "/dev/sda"])),
            Some(HelperOp::SmartQuery { ref mode, .. }) if mode == "health"
        ));
        assert!(smart_args_to_helper_op(&vecs(&["-a", "/etc/passwd"])).is_none());
    }
}
