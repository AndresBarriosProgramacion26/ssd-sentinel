//! Developer workspace path keys, CoW-aware directory sizing, and scan time/count budgets.

use super::types::{DEV_MAX_DIRS, DEV_MAX_SIZE_ENTRIES, GIB};
use crate::cow_fs;
use chrono::{DateTime, Utc};
use sha2::{Digest, Sha256};
use std::{
    path::Path,
    time::{Duration, Instant, SystemTime},
};

pub(super) fn sha16(text: &str) -> String {
    let full = format!("{:x}", Sha256::digest(text.as_bytes()));
    full[..16].to_owned()
}

/// Case-insensitive, separator-normalized key used for ids and confirmation tokens.
pub fn path_key(path: &str) -> String {
    let trimmed = path.strip_prefix("\\\\?\\").unwrap_or(path);
    trimmed
        .replace('/', "\\")
        .trim_end_matches('\\')
        .to_ascii_lowercase()
}

/// Deterministic IPC confirmation token required by `Core::clean_dev_artifact`.
pub fn clean_token(disk_id: &str, path: &str) -> String {
    format!("dev_clean:{disk_id}:{}", sha16(&path_key(path)))
}

pub(super) fn meta_is_reparse(meta: &std::fs::Metadata) -> bool {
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

pub(super) fn path_is_reparse(path: &Path) -> bool {
    std::fs::symlink_metadata(path)
        .map(|m| meta_is_reparse(&m))
        .unwrap_or(false)
}

pub(super) fn days_since(time: SystemTime) -> u64 {
    SystemTime::now()
        .duration_since(time)
        .map(|d| d.as_secs() / 86_400)
        .unwrap_or(0)
}

pub(super) fn rfc3339(time: SystemTime) -> String {
    DateTime::<Utc>::from(time).to_rfc3339()
}

pub(super) fn fmt_gib(bytes: u64, tr: bool) -> String {
    let text = format!("{:.1} GiB", bytes as f64 / GIB as f64);
    if tr {
        text.replace('.', ",")
    } else {
        text
    }
}

pub(super) fn file_name_lower(path: &Path) -> String {
    path.file_name()
        .map(|s| s.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default()
}

pub(super) struct Budget {
    deadline: Option<Instant>,
    dirs: usize,
    entries: usize,
    pub(super) exhausted: bool,
}

impl Budget {
    pub(super) fn new(time: Duration) -> Self {
        Self {
            deadline: Instant::now().checked_add(time),
            dirs: 0,
            entries: 0,
            exhausted: false,
        }
    }

    pub(super) fn tick_entry(&mut self) -> bool {
        if self.exhausted {
            return false;
        }
        self.entries += 1;
        if self.entries > DEV_MAX_SIZE_ENTRIES
            || (self.entries.is_multiple_of(256)
                && self.deadline.is_some_and(|d| Instant::now() >= d))
        {
            self.exhausted = true;
            return false;
        }
        true
    }

    pub(super) fn tick_dir(&mut self) -> bool {
        if self.exhausted {
            return false;
        }
        self.dirs += 1;
        if self.dirs > DEV_MAX_DIRS || self.deadline.is_some_and(|d| Instant::now() >= d) {
            self.exhausted = true;
            return false;
        }
        true
    }
}

pub(super) struct DirSizeReport {
    pub(super) unique_bytes: u64,
    pub(super) reclaimable_bytes: u64,
    pub(super) files: u64,
    pub(super) hardlinked_files: u64,
    pub(super) crosses_subvolume: bool,
    pub(super) warnings: Vec<String>,
}

/// Bytes and file count below `root`; deduplicates hardlinks by inode, respects subvolume
/// boundaries, and never follows nested reparse points / symlinks.
pub(super) fn dir_size_cow(root: &Path, budget: &mut Budget) -> DirSizeReport {
    #[cfg(unix)]
    let root_dev = {
        use std::os::unix::fs::MetadataExt;
        std::fs::symlink_metadata(root).map(|m| m.dev()).ok()
    };
    #[cfg(not(unix))]
    let root_dev: Option<u64> = None;

    let is_btrfs_fs = cow_fs::is_btrfs(root);
    let reflink_supported = cow_fs::supports_reflink_fs(root);
    let mut tracker = cow_fs::HardlinkTracker::new();
    let mut crosses_subvolume = cow_fs::is_btrfs_subvolume_root(root);
    let mut scan_complete = true;
    let mut stack = vec![root.to_path_buf()];

    while let Some(dir) = stack.pop() {
        let Ok(read) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in read.flatten() {
            if !budget.tick_entry() {
                scan_complete = false;
                break;
            }
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if ft.is_symlink() {
                continue;
            }
            let path = entry.path();
            let Ok(meta) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            if meta_is_reparse(&meta) {
                continue;
            }
            if meta.is_dir() {
                if cow_fs::crosses_subvolume_boundary(root_dev, &path, &meta) {
                    crosses_subvolume = true;
                    continue;
                }
                stack.push(path);
            } else if meta.is_file() {
                tracker.record_file(&path, &meta);
            }
        }
        if !scan_complete {
            break;
        }
    }

    let external_inodes = tracker.external_hardlink_inodes(scan_complete);
    let reclaimable = tracker.reclaimable_bytes(scan_complete);
    let warnings = cow_fs::build_cow_warnings(
        tracker.hardlinked_files,
        external_inodes,
        crosses_subvolume,
        is_btrfs_fs,
        reflink_supported,
    );
    DirSizeReport {
        unique_bytes: tracker.unique_bytes,
        reclaimable_bytes: reclaimable,
        files: tracker.file_entries,
        hardlinked_files: tracker.hardlinked_files,
        crosses_subvolume,
        warnings,
    }
}

pub(super) fn modified_of(path: &Path) -> Option<SystemTime> {
    std::fs::symlink_metadata(path)
        .ok()
        .and_then(|m| m.modified().ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_key_sha16_fmt_gib_and_days_since_cover_edge_cases() {
        let h1 = sha16("ssd-sentinel");
        // First 16 hex chars of SHA-256("ssd-sentinel"), computed independently with sha256sum.
        assert_eq!(h1, "8f3a76eb88b88da8");
        assert_ne!(sha16("ssd-sentinel"), sha16("ssd-sentinel2"));
        assert_eq!(h1.len(), 16);
        assert_eq!(h1, sha16("ssd-sentinel"));
        assert!(h1
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()));

        assert_eq!(path_key(r"\\?\C:/Dev/Proj///"), "c:\\dev\\proj");
        assert_eq!(fmt_gib(GIB + GIB / 2, true), "1,5 GiB");
        assert_eq!(fmt_gib(GIB + GIB / 2, false), "1.5 GiB");

        assert_eq!(
            file_name_lower(Path::new("/tmp/MixedCase.RS")),
            "mixedcase.rs"
        );
        assert_eq!(file_name_lower(Path::new("/")), "");

        let future = SystemTime::now() + Duration::from_secs(3600);
        assert_eq!(days_since(future), 0);
    }

    #[test]
    fn budget_guards_duration_max_and_exhausts_on_zero() {
        let mut max_budget = Budget::new(Duration::MAX);
        assert!(max_budget.tick_dir());
        assert!(max_budget.tick_entry());
        assert!(!max_budget.exhausted);

        let mut zero_budget = Budget::new(Duration::ZERO);
        assert!(!zero_budget.tick_dir());
        assert!(zero_budget.exhausted);
        assert!(
            !zero_budget.tick_entry(),
            "an exhausted budget stays exhausted"
        );
    }

    #[test]
    fn budget_entry_deadline_is_checked_every_256_entries() {
        let mut expired = Budget::new(Duration::ZERO);
        for i in 1..256 {
            assert!(expired.tick_entry(), "entry {i} is between deadline checks");
        }
        assert!(
            !expired.tick_entry(),
            "entry 256 must hit the expired deadline"
        );
        assert!(expired.exhausted);
    }

    #[test]
    fn budget_count_limits_apply_without_a_deadline() {
        let mut dirs = Budget::new(Duration::MAX);
        for _ in 0..DEV_MAX_DIRS {
            assert!(dirs.tick_dir());
        }
        assert!(!dirs.tick_dir(), "directory limit must stop the scan");

        let mut entries = Budget::new(Duration::MAX);
        for _ in 0..DEV_MAX_SIZE_ENTRIES {
            assert!(entries.tick_entry());
        }
        assert!(!entries.tick_entry(), "entry limit must stop the scan");
    }
}
