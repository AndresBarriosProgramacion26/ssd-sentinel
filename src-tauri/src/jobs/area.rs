use crate::{
    core::{lock, Core},
    model::Disk,
    platform, process,
};
use serde_json::{json, Value};
use std::{
    fs::{File, OpenOptions},
    path::{Path, PathBuf},
    sync::atomic::Ordering,
};

use super::options::{Sample, BLOCKS};

pub fn candidate_samples(root: &Path, budget: u64) -> Result<Vec<Sample>, String> {
    candidate_samples_with_cancel(root, budget, &std::sync::atomic::AtomicBool::new(false))
}

pub fn candidate_samples_with_cancel(
    root: &Path,
    budget: u64,
    stop: &std::sync::atomic::AtomicBool,
) -> Result<Vec<Sample>, String> {
    let check = || {
        if stop.load(Ordering::SeqCst) {
            Err(process::CANCELLED.to_owned())
        } else {
            Ok(())
        }
    };
    check()?;
    let canonical_root = root.canonicalize().map_err(|e| e.to_string())?;
    #[cfg(unix)]
    let root_dev = {
        use std::os::unix::fs::MetadataExt;
        std::fs::metadata(&canonical_root)
            .map_err(|e| e.to_string())?
            .dev()
    };
    let mut dirs = vec![root.to_path_buf()];
    let mut files = Vec::new();
    let mut bytes = 0;
    let mut visited = 0;
    while let Some(dir) = dirs.pop() {
        check()?;
        if platform::reparse(&dir) {
            continue;
        }
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.filter_map(Result::ok) {
            check()?;
            visited += 1;
            if visited > 20000 {
                break;
            }
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().to_lowercase();
            if name.starts_with("ssd-sentinel-")
                || matches!(
                    name.as_str(),
                    "$recycle.bin"
                        | "system volume information"
                        | "windows"
                        | "pagefile.sys"
                        | "hiberfil.sys"
                        | "swapfile.sys"
                        | "swapfile"
                        | "swap.img"
                        | "proc"
                        | "sys"
                        | "dev"
                        | "run"
                        | "lost+found"
                        | "snap"
                )
                || platform::reparse(&path)
            {
                continue;
            }
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                if meta.dev() != root_dev {
                    continue;
                }
            }
            if meta.is_dir() {
                if dirs.len() < 1024 {
                    dirs.push(path);
                }
                continue;
            }
            if !meta.is_file() || meta.len() == 0 {
                continue;
            }
            let Ok(canonical) = path.canonicalize() else {
                continue;
            };
            if !canonical.starts_with(&canonical_root) {
                continue;
            }
            // Only sample files this account can actually open. Root-only files
            // (/etc/shadow, a 0600 swapfile) fail with EACCES, which is a permission
            // boundary, not a media fault, and must never surface as a read error.
            if File::open(&path).is_err() {
                continue;
            }
            let size = meta
                .len()
                .min(4 * 1024 * 1024)
                .min(budget.saturating_sub(bytes));
            if size > 0 {
                files.push((path, size));
                bytes += size;
            }
            if bytes >= budget || files.len() >= BLOCKS {
                break;
            }
        }
        if bytes >= budget || files.len() >= BLOCKS || visited > 20000 {
            break;
        }
    }
    let chunk = (budget / BLOCKS as u64).clamp(4096, 4 * 1024 * 1024);
    let mut samples = Vec::new();
    for (path, size) in files {
        let mut offset = 0;
        while offset < size && samples.len() < BLOCKS {
            let n = (size - offset).min(chunk);
            samples.push(Sample {
                path: path.clone(),
                offset,
                bytes: n as usize,
            });
            offset += n;
        }
        if samples.len() >= BLOCKS {
            break;
        }
    }
    Ok(samples)
}

pub fn validate_target(
    core: &Core,
    disk: &Disk,
    letter: &str,
    needed: u64,
    refresh: bool,
    ntfs_only: bool,
) -> Result<PathBuf, String> {
    core.live_disk(&disk.id)?;
    let inventory = platform::inventory(&core.job_cancel)?;
    let mapped = platform::verify_disk_mapping(&core.disks()?, disk, &inventory)?;
    #[cfg(target_os = "linux")]
    if refresh && needed == 0 && letter == mapped.device && letter.starts_with("/dev/") {
        if mapped.os_disk_number != disk.os_disk_number
            || mapped.os_serial != disk.os_serial
            || mapped.os_model != disk.os_model
            || mapped.os_disk_number.is_none()
            || !crate::linux_priv::is_valid_block_dev_path(letter)
        {
            return Err("Ham disk kimliği doğrulanamadı.".into());
        }
        return Ok(PathBuf::from(letter));
    }
    let volumes: Vec<_> = inventory["disks"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|d| d["volumes"].as_array().into_iter().flatten())
        .filter(|v| v["letter"] == letter)
        .collect();
    if mapped.os_disk_number != disk.os_disk_number
        || mapped.os_serial != disk.os_serial
        || mapped.os_model != disk.os_model
        || mapped.os_disk_number.is_none()
        || !mapped.volumes.iter().any(|v| v["letter"] == letter)
        || volumes.len() != 1
    {
        return Err("Bölüm kimliği değişti veya eşleme belirsiz.".into());
    }
    let volume = volumes[0];
    platform::check_filesystem(volume, ntfs_only)?;
    if needed > 0 {
        let total = volume["size_bytes"]
            .as_u64()
            .ok_or("Bölüm kapasitesi bilinmiyor.")?;
        let free = volume["free_bytes"]
            .as_u64()
            .ok_or("Boş alan bilinmiyor.")?;
        let reserve = if refresh {
            (512 * 1024 * 1024).max(total / 100 * 3)
        } else {
            (1024 * 1024 * 1024).max(total / 20)
        };
        if free < needed.saturating_add(reserve) {
            return Err("Geçici dosya ve güvenli boş alan payı için yeterli yer yok.".into());
        }
    }
    platform::volume_root(letter)
}

pub(crate) struct OwnedArea {
    pub(super) directory: PathBuf,
    pub(crate) path: PathBuf,
    directory_identity: same_file::Handle,
    file_identity: Option<same_file::Handle>,
    directory_pin: Option<File>,
    pub(super) file_pin: Option<File>,
}

impl OwnedArea {
    pub(crate) fn create(root: &Path) -> Result<Self, String> {
        let directory = root.join(format!("SSD-Sentinel-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir(&directory).map_err(|e| e.to_string())?;
        let directory_identity =
            same_file::Handle::from_path(&directory).map_err(|e| e.to_string())?;
        let directory_pin = Some(platform::pin_directory(&directory)?);
        Ok(Self {
            path: directory.join("payload.bin"),
            directory,
            directory_identity,
            file_identity: None,
            directory_pin,
            file_pin: None,
        })
    }

    pub(crate) fn open(&mut self) -> Result<File, String> {
        self.check()?;
        let mut options = OpenOptions::new();
        options.read(true).write(true).create_new(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            options.share_mode(3);
        }
        let file = options.open(&self.path).map_err(|e| e.to_string())?;
        self.file_pin = Some(file.try_clone().map_err(|e| e.to_string())?);
        self.file_identity =
            Some(same_file::Handle::from_path(&self.path).map_err(|e| e.to_string())?);
        self.check()?;
        Ok(file)
    }

    pub(crate) fn check(&self) -> Result<(), String> {
        if platform::reparse(&self.directory)
            || same_file::Handle::from_path(&self.directory).map_err(|e| e.to_string())?
                != self.directory_identity
        {
            return Err("Geçici klasör sahipliği değişti; erişim / silme reddedildi.".into());
        }
        if let Some(identity) = &self.file_identity {
            if platform::reparse(&self.path)
                || same_file::Handle::from_path(&self.path).map_err(|e| e.to_string())? != *identity
            {
                return Err("Geçici dosya sahipliği değişti; erişim / silme reddedildi.".into());
            }
        }
        Ok(())
    }

    pub(crate) fn cleanup(mut self) -> Result<(), String> {
        self.check()?;
        self.file_pin.take();
        if let Some(identity) = self.file_identity.take() {
            platform::delete_owned(&self.path, &identity)
                .map_err(|e| format!("{}: {e}", self.path.display()))?;
            drop(identity);
        }
        self.directory_pin.take();
        platform::delete_owned(&self.directory, &self.directory_identity)
            .map_err(|e| format!("{}: {e}", self.directory.display()))
    }
}

pub(crate) fn cancelled(core: &Core) -> Result<(), String> {
    if core.stop.load(Ordering::SeqCst) || core.job_cancel.load(Ordering::SeqCst) {
        Err(process::CANCELLED.into())
    } else {
        Ok(())
    }
}

fn phase(core: &Core, text: &str) {
    let mut job = lock(&core.job);
    job["status"] = json!("running");
    job["phase"] = json!(text);
}

/// Bilingual progress text: picks the Turkish or English phase for the active UI language.
pub(crate) fn phase_bi(core: &Core, tr: &str, en: &str) {
    phase(core, crate::i18n::pick(core.is_en(), tr, en));
}

pub(super) fn increment(job: &mut Value, key: &str, amount: u64) {
    job[key] = json!(job[key].as_u64().unwrap_or(0).saturating_add(amount));
}

pub fn classify(latency: f64) -> &'static str {
    if !latency.is_finite() || latency < 0.0 {
        return "warning";
    }
    if latency < 5.0 {
        "fast"
    } else if latency < 25.0 {
        "normal"
    } else if latency <= 100.0 {
        "slow"
    } else {
        "warning"
    }
}

/// Why a file sample could not be measured.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum SampleFailure {
    /// The storage returned an I/O fault while reading: a real read error.
    Media(String),
    /// The file was not measurable for a reason unrelated to the media
    /// (permissions, deleted or swapped mid-scan, left the volume).
    Skipped(String),
}

impl From<std::io::Error> for SampleFailure {
    fn from(e: std::io::Error) -> Self {
        if is_non_media_io_error(&e) {
            Self::Skipped(e.to_string())
        } else {
            Self::Media(e.to_string())
        }
    }
}

/// True for I/O errors that say nothing about the health of the media: access
/// denied, the file vanished or shrank between selection and read, or (Windows)
/// another process holds it locked. Everything else is treated as a read error.
pub(crate) fn is_non_media_io_error(e: &std::io::Error) -> bool {
    use std::io::ErrorKind;
    if matches!(
        e.kind(),
        ErrorKind::PermissionDenied | ErrorKind::NotFound | ErrorKind::UnexpectedEof
    ) {
        return true;
    }
    // ERROR_SHARING_VIOLATION (32) / ERROR_LOCK_VIOLATION (33).
    cfg!(windows) && matches!(e.raw_os_error(), Some(32 | 33))
}

/// Records a sample that was not measured, without marking any zone as bad.
pub(crate) fn skip_sample(core: &Core, path: &str, index: usize, reason: &str) {
    let mut job = lock(&core.job);
    increment(&mut job, "completed", 1);
    let total = job["total"].as_u64().unwrap_or(200).max(1);
    let progress = (job["completed"].as_u64().unwrap_or(0).saturating_mul(100) / total).min(100);
    job["progress"] = json!(progress);
    if !job["skipped_files"].is_array() {
        job["skipped_files"] = json!([]);
    }
    if let Some(skipped) = job["skipped_files"].as_array_mut() {
        skipped.push(json!({"path":path,"block":index,"reason":reason}));
    }
}

pub(crate) fn add_block(core: &Core, block: Value, read: u64, written: u64) {
    let mut job = lock(&core.job);
    increment(&mut job, "read_bytes", read);
    increment(&mut job, "write_bytes", written);
    increment(&mut job, "completed", 1);
    let total = job["total"].as_u64().unwrap_or(200).max(1);
    let progress = (job["completed"].as_u64().unwrap_or(0).saturating_mul(100) / total).min(100);
    job["progress"] = json!(progress);
    if !job["blocks"].is_array() {
        job["blocks"] = json!([]);
    }
    if let Some(arr) = job["blocks"].as_array_mut() {
        arr.push(block);
    }
    let blocks = job["blocks"].as_array().map(Vec::as_slice).unwrap_or(&[]);
    let latencies: Vec<_> = blocks
        .iter()
        .filter_map(|b| b["latency_ms"].as_f64())
        .filter(|v| v.is_finite())
        .collect();
    job["summary"] = json!({"tested_blocks":blocks.len(),"bad_blocks":blocks.iter().filter(|b| b["status"] == "bad").count(),"warning_blocks":blocks.iter().filter(|b| b["status"] == "warning").count(),"avg_latency_ms":if latencies.is_empty(){None}else{Some(latencies.iter().sum::<f64>()/latencies.len() as f64)},"max_latency_ms":latencies.iter().cloned().reduce(f64::max)});
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classify_handles_boundaries_negative_and_non_finite_latencies() {
        assert_eq!(classify(1.2), "fast");
        assert_eq!(classify(10.0), "normal");
        assert_eq!(classify(100.0), "slow");
        assert_eq!(classify(100.1), "warning");
        assert_eq!(classify(-1.0), "warning");
        assert_eq!(classify(f64::NAN), "warning");
        assert_eq!(classify(f64::INFINITY), "warning");
    }

    #[test]
    fn permission_and_vanished_file_errors_are_not_media_errors() {
        use std::io::{Error, ErrorKind};
        for kind in [
            ErrorKind::PermissionDenied,
            ErrorKind::NotFound,
            ErrorKind::UnexpectedEof,
        ] {
            assert!(is_non_media_io_error(&Error::from(kind)), "{kind:?}");
        }
        #[cfg(target_os = "linux")]
        {
            let eacces = Error::from_raw_os_error(libc::EACCES);
            assert!(matches!(
                SampleFailure::from(eacces),
                SampleFailure::Skipped(_)
            ));
            let eio = Error::from_raw_os_error(libc::EIO);
            assert!(!is_non_media_io_error(&eio));
            assert!(matches!(SampleFailure::from(eio), SampleFailure::Media(_)));
        }
    }

    #[cfg(unix)]
    #[test]
    fn candidate_samples_skip_unreadable_files_and_swapfile() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!(
            "ssd-sentinel-test-{}",
            uuid::Uuid::new_v4().simple()
        ));
        // The scanner skips its own "ssd-sentinel-*" entries, so scan a child dir.
        let root = dir.join("vol");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("readable.bin"), vec![1u8; 8192]).unwrap();
        std::fs::write(root.join("swapfile"), vec![2u8; 8192]).unwrap();
        let locked = root.join("shadow");
        std::fs::write(&locked, vec![3u8; 8192]).unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
        // Root bypasses file modes; only assert the permission case when it applies.
        let locked_is_unreadable = File::open(&locked).is_err();

        let samples = candidate_samples(&root, 1024 * 1024).unwrap();
        let names: Vec<_> = samples
            .iter()
            .map(|s| s.path.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o600)).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();

        assert!(names.iter().any(|n| n == "readable.bin"), "{names:?}");
        assert!(!names.iter().any(|n| n == "swapfile"), "{names:?}");
        if locked_is_unreadable {
            assert!(!names.iter().any(|n| n == "shadow"), "{names:?}");
        }
    }

    #[test]
    fn increment_saturates_at_u64_max() {
        let mut job = json!({ "read_bytes": u64::MAX - 5 });
        increment(&mut job, "read_bytes", 10);
        assert_eq!(job["read_bytes"].as_u64(), Some(u64::MAX));
    }
}
