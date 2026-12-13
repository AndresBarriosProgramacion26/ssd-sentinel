//! Cross-platform directory device/volume ID checks, relative key builders, and extension tokens.

use crate::cow_fs;
use std::{fs::Metadata, path::Path};

pub(super) fn dir_device_id(path: &Path, meta: &Metadata) -> Option<u64> {
    #[cfg(unix)]
    {
        let _ = path;
        use std::os::unix::fs::MetadataExt;
        Some(meta.dev())
    }
    #[cfg(windows)]
    {
        let _ = meta;
        use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
        use windows_sys::Win32::{
            Foundation::HANDLE,
            Storage::FileSystem::{
                GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION, FILE_READ_ATTRIBUTES,
            },
        };
        // FILE_FLAG_BACKUP_SEMANTICS (0x0200_0000) | FILE_FLAG_OPEN_REPARSE_POINT (0x0020_0000)
        let file = std::fs::OpenOptions::new()
            .access_mode(FILE_READ_ATTRIBUTES)
            .share_mode(0x7)
            .custom_flags(0x0220_0000)
            .open(path)
            .ok()?;
        let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
        let ok = unsafe { GetFileInformationByHandle(file.as_raw_handle() as HANDLE, &mut info) };
        (ok != 0).then(|| u64::from(info.dwVolumeSerialNumber))
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (path, meta);
        None
    }
}

pub(super) fn crosses_dir_boundary(
    root_dev: Option<u64>,
    child_path: &Path,
    child_meta: &Metadata,
) -> bool {
    #[cfg(windows)]
    {
        cow_fs::crosses_subvolume_boundary(root_dev, child_path, child_meta)
            || matches!(
                (root_dev, dir_device_id(child_path, child_meta)),
                (Some(expected), Some(actual)) if actual != expected
            )
    }
    #[cfg(not(windows))]
    {
        cow_fs::crosses_subvolume_boundary(root_dev, child_path, child_meta)
    }
}

pub(super) fn root_display_name(root: &Path) -> String {
    root.file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| root.to_string_lossy().into_owned())
}

pub(super) fn join_rel_key(parent_key: &str, child_name: &str) -> String {
    if parent_key.is_empty() {
        child_name.to_owned()
    } else {
        format!("{parent_key}/{child_name}")
    }
}

pub(super) fn file_extension_token(name: &str) -> String {
    Path::new(name)
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.trim().to_ascii_lowercase())
        .filter(|e| !e.is_empty() && e.len() <= 24)
        .unwrap_or_else(|| "(none)".to_owned())
}

#[cfg(test)]
mod tests {
    use super::super::SpaceScanOptions;
    use super::*;

    #[test]
    fn path_and_extension_helpers_normalize_cleanly() {
        assert_eq!(root_display_name(Path::new("/tmp/demo")), "demo");
        assert_eq!(root_display_name(Path::new("/")), "/");

        assert_eq!(join_rel_key("", "a"), "a");
        assert_eq!(join_rel_key("a/b", "c"), "a/b/c");

        assert_eq!(file_extension_token("Video.MP4"), "mp4");
        assert_eq!(file_extension_token("Makefile"), "(none)");
        assert_eq!(
            file_extension_token(&format!("a.{}", "x".repeat(25))),
            "(none)"
        );
        assert_eq!(file_extension_token("file.   "), "(none)");
    }

    #[test]
    fn dir_device_id_and_default_scan_options_work() {
        let dir = tempfile::tempdir().unwrap();
        let meta = std::fs::symlink_metadata(dir.path()).unwrap();
        assert!(dir_device_id(dir.path(), &meta).is_some());

        let opts = SpaceScanOptions::default();
        assert_eq!(opts.max_depth, 3);
        assert_eq!(opts.top_limit, 15);
        assert!((2..=8).contains(&opts.workers));
        assert!(!opts.same_filesystem);
    }
}
