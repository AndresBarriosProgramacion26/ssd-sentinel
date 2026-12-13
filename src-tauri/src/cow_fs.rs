//! Hardlink, reflink (`FICLONE`), and Btrfs subvolume boundary awareness for storage
//! reclaim calculations and safe directory relocation.

use serde::{Deserialize, Serialize};
use std::{collections::HashMap, fs::Metadata, path::Path};

pub const BTRFS_SUPER_MAGIC: u64 = 0x9123_683E;
pub const XFS_SUPER_MAGIC: u64 = 0x5846_5342;
pub const BCACHEFS_SUPER_MAGIC: u64 = 0xCA45_1A4E;
pub const BTRFS_FIRST_FREE_OBJECTID: u64 = 256;

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct InodeKey {
    pub dev: u64,
    pub ino: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FileLinkInfo {
    pub identity: Option<InodeKey>,
    pub nlink: u64,
}

#[derive(Clone, Copy, Debug)]
struct InodeEntry {
    byte_len: u64,
    total_nlink: u64,
    seen_count: u64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct TreeCowSummary {
    pub unique_bytes: u64,
    pub apparent_bytes: u64,
    pub reclaimable_bytes: u64,
    pub unique_files: u64,
    pub file_entries: u64,
    pub hardlinked_files: u64,
    pub external_hardlink_inodes: u64,
    pub hardlink_dedup_bytes: u64,
    pub is_btrfs: bool,
    pub crosses_subvolume_boundary: bool,
    pub subvolume_roots_crossed: usize,
    pub reflink_supported_fs: bool,
    pub warnings: Vec<String>,
}

/// Inspects `(dev, ino)` identity and hardlink count (`st_nlink` / `nNumberOfLinks`) without
/// reading file contents or following reparse points.
pub fn inspect_file_links(path: &Path, meta: &Metadata) -> FileLinkInfo {
    #[cfg(unix)]
    {
        let _ = path;
        use std::os::unix::fs::MetadataExt;
        FileLinkInfo {
            identity: Some(InodeKey {
                dev: meta.dev(),
                ino: meta.ino(),
            }),
            nlink: meta.nlink().max(1),
        }
    }

    #[cfg(windows)]
    {
        let _ = meta;
        win_file_identity(path).unwrap_or(FileLinkInfo {
            identity: None,
            nlink: 1,
        })
    }

    #[cfg(not(any(unix, windows)))]
    {
        let _ = (path, meta);
        FileLinkInfo {
            identity: None,
            nlink: 1,
        }
    }
}

#[cfg(windows)]
fn win_file_identity(path: &Path) -> Option<FileLinkInfo> {
    use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
    use windows_sys::Win32::{
        Foundation::HANDLE,
        Storage::FileSystem::{
            GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION, FILE_READ_ATTRIBUTES,
        },
    };
    // FILE_FLAG_OPEN_REPARSE_POINT (0x00200000) prevents following symlinks/junctions.
    let file = std::fs::OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .share_mode(0x7)
        .custom_flags(0x0020_0000)
        .open(path)
        .ok()?;
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    let ok = unsafe { GetFileInformationByHandle(file.as_raw_handle() as HANDLE, &mut info) };
    if ok == 0 {
        return None;
    }
    let ino = (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow);
    if ino == 0 {
        return None;
    }
    Some(FileLinkInfo {
        identity: Some(InodeKey {
            dev: u64::from(info.dwVolumeSerialNumber),
            ino,
        }),
        nlink: u64::from(info.nNumberOfLinks).max(1),
    })
}

/// Deduplicates multi-hardlink inodes during tree sizing so a directory containing `N` links
/// to the same inode counts its payload once and flags external hardlinks (`seen < st_nlink`).
#[derive(Debug, Default)]
pub struct HardlinkTracker {
    inodes: HashMap<InodeKey, InodeEntry>,
    pub apparent_bytes: u64,
    pub unique_bytes: u64,
    pub unique_files: u64,
    pub file_entries: u64,
    pub hardlinked_files: u64,
    untracked_bytes: u64,
}

impl HardlinkTracker {
    pub fn new() -> Self {
        Self::default()
    }

    /// Records a single regular file entry and returns the unique bytes newly added (`0` if the
    /// same `(dev, ino)` inode was already counted in this traversal).
    pub fn record_file(&mut self, path: &Path, meta: &Metadata) -> u64 {
        let links = inspect_file_links(path, meta);
        self.record_links(meta.len(), links)
    }

    pub fn record_links(&mut self, len: u64, links: FileLinkInfo) -> u64 {
        self.apparent_bytes = self.apparent_bytes.saturating_add(len);
        self.file_entries = self.file_entries.saturating_add(1);

        if links.nlink > 1 {
            self.hardlinked_files = self.hardlinked_files.saturating_add(1);
        }

        match links.identity {
            Some(key) => {
                if let Some(existing) = self.inodes.get_mut(&key) {
                    existing.seen_count = existing.seen_count.saturating_add(1);
                    existing.total_nlink = existing.total_nlink.max(links.nlink);
                    0
                } else {
                    self.inodes.insert(
                        key,
                        InodeEntry {
                            byte_len: len,
                            total_nlink: links.nlink,
                            seen_count: 1,
                        },
                    );
                    self.unique_bytes = self.unique_bytes.saturating_add(len);
                    self.unique_files = self.unique_files.saturating_add(1);
                    len
                }
            }
            None => {
                self.unique_bytes = self.unique_bytes.saturating_add(len);
                self.untracked_bytes = self.untracked_bytes.saturating_add(len);
                self.unique_files = self.unique_files.saturating_add(1);
                len
            }
        }
    }

    pub fn hardlink_dedup_bytes(&self) -> u64 {
        self.apparent_bytes.saturating_sub(self.unique_bytes)
    }

    /// Number of tracked inodes whose total link count exceeds links discovered inside this tree.
    /// Meaningful only when `scan_complete` is `true` (budget was not truncated mid-walk).
    pub fn external_hardlink_inodes(&self, scan_complete: bool) -> u64 {
        if !scan_complete {
            return 0;
        }
        self.inodes
            .values()
            .filter(|e| e.total_nlink > e.seen_count)
            .count() as u64
    }

    /// Physical bytes that would genuinely be reclaimed on the source volume if this tree is
    /// deleted/moved. Inodes still referenced by external hardlinks (`seen < st_nlink`) free `0`
    /// bytes until all external links are also removed.
    pub fn reclaimable_bytes(&self, scan_complete: bool) -> u64 {
        if !scan_complete {
            return self.unique_bytes;
        }
        let tracked: u64 = self
            .inodes
            .values()
            .filter(|e| e.seen_count >= e.total_nlink)
            .map(|e| e.byte_len)
            .fold(0u64, u64::saturating_add);
        tracked.saturating_add(self.untracked_bytes)
    }
}

/// Returns the Linux `statfs::f_type` magic number for `path`, or `None` on non-Linux hosts.
pub fn filesystem_magic(path: &Path) -> Option<u64> {
    #[cfg(target_os = "linux")]
    {
        use std::{ffi::CString, os::unix::ffi::OsStrExt};
        let c_path = CString::new(path.as_os_str().as_bytes()).ok()?;
        let mut st: libc::statfs = unsafe { std::mem::zeroed() };
        let rc = unsafe { libc::statfs(c_path.as_ptr(), &mut st) };
        if rc != 0 {
            return None;
        }
        Some(st.f_type as u64)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = path;
        None
    }
}

pub fn is_btrfs(path: &Path) -> bool {
    filesystem_magic(path) == Some(BTRFS_SUPER_MAGIC)
}

pub fn supports_reflink_fs(path: &Path) -> bool {
    matches!(
        filesystem_magic(path),
        Some(BTRFS_SUPER_MAGIC | XFS_SUPER_MAGIC | BCACHEFS_SUPER_MAGIC)
    )
}

/// Detects a Linux Btrfs subvolume root directory (`st_ino == 256` on `BTRFS_SUPER_MAGIC`).
pub fn is_btrfs_subvolume_root(path: &Path) -> bool {
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::MetadataExt;
        let Ok(meta) = std::fs::symlink_metadata(path) else {
            return false;
        };
        meta.is_dir() && meta.ino() == BTRFS_FIRST_FREE_OBJECTID && is_btrfs(path)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = path;
        false
    }
}

/// Returns `true` when `child_path` / `child_meta` crosses a filesystem mount or Btrfs subvolume
/// boundary relative to `parent_dev` (`st_dev` changed or child is a Btrfs subvolume root).
pub fn crosses_subvolume_boundary(
    parent_dev: Option<u64>,
    child_path: &Path,
    child_meta: &Metadata,
) -> bool {
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::MetadataExt;
        if parent_dev.is_some_and(|d| child_meta.dev() != d) {
            return true;
        }
        child_meta.is_dir() && child_meta.ino() == BTRFS_FIRST_FREE_OBJECTID && is_btrfs(child_path)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (parent_dev, child_path, child_meta);
        false
    }
}

/// Attempts an atomic Copy-on-Write kernel `FICLONE` reflink from `src` to `dst` on Linux.
/// Returns `Unsupported` / `EOPNOTSUPP` / `EXDEV` cleanly when filesystems cannot reflink.
pub fn try_ficlone(src: &std::fs::File, dst: &std::fs::File) -> Result<(), std::io::Error> {
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::io::AsRawFd;
        // Linux <linux/fs.h>: _IOW(0x94, 9, int) == 0x4004_9409
        const FICLONE: libc::Ioctl = 0x4004_9409 as libc::Ioctl;
        let rc = unsafe { libc::ioctl(dst.as_raw_fd(), FICLONE, src.as_raw_fd()) };
        if rc == 0 {
            Ok(())
        } else {
            Err(std::io::Error::last_os_error())
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (src, dst);
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "FICLONE is only supported on Linux",
        ))
    }
}

pub fn build_cow_warnings(
    hardlinked_files: u64,
    external_hardlink_inodes: u64,
    crosses_subvolume: bool,
    is_btrfs_fs: bool,
    reflink_supported: bool,
) -> Vec<String> {
    let mut warnings = Vec::new();
    if external_hardlink_inodes > 0 {
        warnings.push(format!(
            "{external_hardlink_inodes} inode(s) have hardlinks outside this folder; deleting or moving it will not reclaim their space on the source volume and cross-volume relocation breaks hardlinks."
        ));
    } else if hardlinked_files > 0 {
        warnings.push(format!(
            "{hardlinked_files} hardlinked file entries deduplicated by inode so reclaimable space is not double-counted."
        ));
    }
    if crosses_subvolume {
        warnings.push(
            "Directory crosses a Btrfs subvolume or mount boundary; moving or deleting across subvolume boundaries is blocked for safety."
                .into(),
        );
    } else if is_btrfs_fs && reflink_supported {
        warnings.push("Located on a CoW Btrfs volume (FICLONE reflink-capable).".into());
    }
    warnings
}

/// Strictly read-only CoW, hardlink, and subvolume boundary inspection for a directory tree.
pub fn inspect_tree_cow(root: &Path, max_entries: usize) -> Result<TreeCowSummary, String> {
    let root_meta = std::fs::symlink_metadata(root)
        .map_err(|e| format!("Failed to inspect {}: {e}", root.display()))?;
    if !root_meta.is_dir() {
        return Err(format!("Path is not a directory: {}", root.display()));
    }

    #[cfg(unix)]
    let root_dev = {
        use std::os::unix::fs::MetadataExt;
        Some(root_meta.dev())
    };
    #[cfg(not(unix))]
    let root_dev: Option<u64> = None;

    let is_btrfs_fs = is_btrfs(root);
    let reflink_supported = supports_reflink_fs(root);
    let mut tracker = HardlinkTracker::new();
    let mut visited = 0usize;
    let mut scan_complete = true;
    let mut crosses_subvolume = false;
    let mut subvolume_roots_crossed = 0usize;
    let mut stack = vec![root.to_path_buf()];

    while let Some(dir) = stack.pop() {
        let Ok(read) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in read.flatten() {
            visited = visited.saturating_add(1);
            if visited > max_entries {
                scan_complete = false;
                break;
            }
            let p = entry.path();
            let Ok(meta) = std::fs::symlink_metadata(&p) else {
                continue;
            };
            if meta.file_type().is_symlink() {
                continue;
            }
            if meta.is_dir() {
                if crosses_subvolume_boundary(root_dev, &p, &meta) {
                    crosses_subvolume = true;
                    subvolume_roots_crossed = subvolume_roots_crossed.saturating_add(1);
                    continue;
                }
                stack.push(p);
            } else if meta.is_file() {
                tracker.record_file(&p, &meta);
            }
        }
        if !scan_complete {
            break;
        }
    }

    let external_inodes = tracker.external_hardlink_inodes(scan_complete);
    let reclaimable = tracker.reclaimable_bytes(scan_complete);
    let warnings = build_cow_warnings(
        tracker.hardlinked_files,
        external_inodes,
        crosses_subvolume,
        is_btrfs_fs,
        reflink_supported,
    );

    Ok(TreeCowSummary {
        unique_bytes: tracker.unique_bytes,
        apparent_bytes: tracker.apparent_bytes,
        reclaimable_bytes: reclaimable,
        unique_files: tracker.unique_files,
        file_entries: tracker.file_entries,
        hardlinked_files: tracker.hardlinked_files,
        external_hardlink_inodes: external_inodes,
        hardlink_dedup_bytes: tracker.hardlink_dedup_bytes(),
        is_btrfs: is_btrfs_fs,
        crosses_subvolume_boundary: crosses_subvolume,
        subvolume_roots_crossed,
        reflink_supported_fs: reflink_supported,
        warnings,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn hardlink_tracker_deduplicates_internal_links_and_flags_external_links() {
        let root = tempfile::tempdir().unwrap();
        let tree = root.path().join("tree");
        let external = root.path().join("external");
        std::fs::create_dir_all(&tree).unwrap();
        std::fs::create_dir_all(&external).unwrap();

        let payload_a = vec![0x41u8; 8192];
        let payload_ext = vec![0x42u8; 4096];

        let a_path = tree.join("a.bin");
        let b_path = tree.join("b.bin");
        std::fs::File::create(&a_path)
            .unwrap()
            .write_all(&payload_a)
            .unwrap();
        std::fs::hard_link(&a_path, &b_path).unwrap();

        let ext_src = external.join("shared.bin");
        let ext_in_tree = tree.join("shared_link.bin");
        std::fs::File::create(&ext_src)
            .unwrap()
            .write_all(&payload_ext)
            .unwrap();
        std::fs::hard_link(&ext_src, &ext_in_tree).unwrap();

        let summary = inspect_tree_cow(&tree, 10_000).unwrap();
        assert_eq!(summary.file_entries, 3);
        assert_eq!(summary.unique_files, 2);
        assert_eq!(summary.apparent_bytes, 8192 + 8192 + 4096);
        assert_eq!(summary.unique_bytes, 8192 + 4096);
        assert_eq!(summary.hardlink_dedup_bytes, 8192);
        assert_eq!(summary.hardlinked_files, 3);
        assert_eq!(summary.external_hardlink_inodes, 1);
        // Only a.bin/b.bin (8192 B) have all links inside `tree`; shared_link.bin has an external link.
        assert_eq!(summary.reclaimable_bytes, 8192);
        assert!(!summary.warnings.is_empty());
    }

    #[test]
    fn ficlone_and_btrfs_probes_handle_host_cleanly() {
        let dir = tempfile::tempdir().unwrap();
        let src_path = dir.path().join("src.bin");
        let dst_path = dir.path().join("dst.bin");
        std::fs::write(&src_path, b"ssd-sentinel-cow-test").unwrap();
        let src_f = std::fs::File::open(&src_path).unwrap();
        let dst_f = std::fs::File::create(&dst_path).unwrap();

        let res = try_ficlone(&src_f, &dst_f);
        if is_btrfs(dir.path()) {
            assert!(supports_reflink_fs(dir.path()));
            assert!(res.is_ok());
        } else {
            // Non-Btrfs/XFS-without-reflink (tmpfs/ext4/NTFS) cleanly returns Err without panicking.
            let _ = res;
        }
        assert!(!is_btrfs_subvolume_root(dir.path()));
    }

    #[test]
    fn hardlink_tracker_handles_untracked_inodes_and_incomplete_scans() {
        let mut tracker = HardlinkTracker::new();
        let ext = InodeKey { dev: 1, ino: 100 };
        assert_eq!(
            tracker.record_links(
                4096,
                FileLinkInfo {
                    identity: Some(ext),
                    nlink: 3
                }
            ),
            4096
        );
        assert_eq!(
            tracker.record_links(
                4096,
                FileLinkInfo {
                    identity: Some(ext),
                    nlink: 3
                }
            ),
            0
        );
        assert_eq!(
            tracker.record_links(
                2048,
                FileLinkInfo {
                    identity: None,
                    nlink: 1
                }
            ),
            2048
        );

        assert_eq!(tracker.apparent_bytes, 4096 + 4096 + 2048);
        assert_eq!(tracker.unique_bytes, 4096 + 2048);
        assert_eq!(tracker.hardlink_dedup_bytes(), 4096);
        assert_eq!(tracker.external_hardlink_inodes(false), 0);
        assert_eq!(tracker.external_hardlink_inodes(true), 1);
        assert_eq!(tracker.reclaimable_bytes(false), 4096 + 2048);
        assert_eq!(tracker.reclaimable_bytes(true), 2048);
    }

    #[test]
    fn hardlink_tracker_reclaimable_bytes_saturates_on_overflow() {
        let mut tracker = HardlinkTracker::new();
        tracker.record_links(
            u64::MAX - 10,
            FileLinkInfo {
                identity: Some(InodeKey { dev: 1, ino: 1 }),
                nlink: 1,
            },
        );
        tracker.record_links(
            100,
            FileLinkInfo {
                identity: Some(InodeKey { dev: 1, ino: 2 }),
                nlink: 1,
            },
        );
        assert_eq!(tracker.reclaimable_bytes(true), u64::MAX);
    }

    #[test]
    fn build_cow_warnings_covers_clean_and_all_warning_branches() {
        assert!(build_cow_warnings(0, 0, false, false, false).is_empty());

        let ext_and_subvol = build_cow_warnings(4, 2, true, true, true);
        assert_eq!(ext_and_subvol.len(), 2);
        assert!(ext_and_subvol[0].contains("2 inode(s)"));
        assert!(ext_and_subvol[1].contains("subvolume"));

        let dedup_and_btrfs = build_cow_warnings(3, 0, false, true, true);
        assert_eq!(dedup_and_btrfs.len(), 2);
        assert!(dedup_and_btrfs[0].contains("3 hardlinked"));
        assert!(dedup_and_btrfs[1].contains("FICLONE"));

        let btrfs_no_reflink = build_cow_warnings(0, 0, false, true, false);
        assert!(btrfs_no_reflink.is_empty());
    }

    #[test]
    fn inspect_tree_cow_handles_errors_truncation_and_hardlinks() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing");
        assert!(inspect_tree_cow(&missing, 100).is_err());

        let single_file = dir.path().join("not-a-dir.txt");
        std::fs::write(&single_file, b"hello").unwrap();
        assert!(inspect_tree_cow(&single_file, 100).is_err());

        #[cfg(unix)]
        {
            let tree = dir.path().join("tree");
            std::fs::create_dir(&tree).unwrap();
            let a = tree.join("a.bin");
            let a_hl = tree.join("a-hardlink.bin");
            let b = tree.join("b.bin");
            let sym = tree.join("sym.bin");
            std::fs::write(&a, vec![1u8; 2048]).unwrap();
            std::fs::hard_link(&a, &a_hl).unwrap();
            std::fs::write(&b, vec![2u8; 1024]).unwrap();
            std::os::unix::fs::symlink(&b, &sym).unwrap();

            let summary = inspect_tree_cow(&tree, 100).unwrap();
            assert_eq!(summary.file_entries, 3);
            assert_eq!(summary.unique_files, 2);
            assert_eq!(summary.hardlinked_files, 2);
            assert_eq!(summary.external_hardlink_inodes, 0);
            assert_eq!(summary.unique_bytes, 3072);
            assert_eq!(summary.apparent_bytes, 5120);
            assert_eq!(summary.hardlink_dedup_bytes, 2048);
        }

        let many = dir.path().join("many");
        std::fs::create_dir(&many).unwrap();
        for i in 0..5 {
            std::fs::write(many.join(format!("f{i}.txt")), b"x").unwrap();
        }
        let truncated = inspect_tree_cow(&many, 2).unwrap();
        assert!(truncated.file_entries <= 2);
    }
}
