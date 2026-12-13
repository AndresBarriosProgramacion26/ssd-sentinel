//! Fast strictly read-only parallel space analyzer & bounded-depth treemap builder.
//!
//! Safety guarantees:
//! - Strictly read-only (`symlink_metadata` + `read_dir` only; zero filesystem mutations).
//! - Never follows symlinks or NTFS reparse points/junctions (`symlink_metadata`), preventing
//!   infinite directory recursion loops.
//! - Reuses `cow_fs::HardlinkTracker` (`(dev, ino)` deduplication on Unix and Win32
//!   `GetFileInformationByHandle` on Windows) so multi-hardlink trees are never double-counted.
//! - Detects mount and Btrfs subvolume boundaries (`cow_fs::crosses_subvolume_boundary`),
//!   respecting `--same-fs` (`same_filesystem`) without aborting on permission-denied entries.

mod format;
mod types;

pub use format::{
    classify_extension, format_human_bytes, format_text_report, normalize_category_filter,
    VALID_CATEGORIES,
};
pub use types::{
    CategoryStat, ExtensionStat, SpaceBreakdownReport, SpaceNode, SpaceScanOptions, TopEntry,
};

use crate::cow_fs::{self, FileLinkInfo, HardlinkTracker};
use std::{
    collections::{BTreeMap, BinaryHeap, HashMap, VecDeque},
    fs::Metadata,
    path::{Path, PathBuf},
    sync::{Condvar, Mutex},
    time::Instant,
};

#[derive(Clone, Debug)]
struct DirTask {
    abs_path: PathBuf,
    rel_key: String,
    rel_parts: Vec<String>,
    depth: usize,
}

#[derive(Clone, Debug)]
struct FileSample {
    abs_path: PathBuf,
    name: String,
    extension: String,
    len: u64,
    links: FileLinkInfo,
}

#[derive(Clone, Debug)]
struct DirBatch {
    rel_key: String,
    rel_parts: Vec<String>,
    abs_path: PathBuf,
    name: String,
    depth: usize,
    has_child_dirs: bool,
    files: Vec<FileSample>,
}

struct SharedWorkQueue {
    queue: VecDeque<DirTask>,
    in_flight: usize,
}

#[derive(Default)]
struct DirTotals {
    abs_path: PathBuf,
    name: String,
    depth: usize,
    apparent_bytes: u64,
    deduplicated_bytes: u64,
    file_entries: u64,
    dir_count: u64,
    has_hidden_children: bool,
    direct_children: Vec<String>,
}

#[derive(Clone, Eq, PartialEq)]
struct RankedFile {
    bytes: u64,
    apparent_bytes: u64,
    path: String,
    name: String,
    depth: usize,
}

impl Ord for RankedFile {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        // Reverse order for min-heap top-N tracking
        other
            .bytes
            .cmp(&self.bytes)
            .then_with(|| self.path.cmp(&other.path))
    }
}

impl PartialOrd for RankedFile {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

#[derive(Default)]
struct BucketAccum {
    bytes: u64,
    apparent_bytes: u64,
    file_count: u64,
}

const MAX_TREE_CHILDREN_PER_NODE: usize = 64;

fn dir_device_id(path: &Path, meta: &Metadata) -> Option<u64> {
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

fn crosses_dir_boundary(root_dev: Option<u64>, child_path: &Path, child_meta: &Metadata) -> bool {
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

fn root_display_name(root: &Path) -> String {
    root.file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| root.to_string_lossy().into_owned())
}

fn join_rel_key(parent_key: &str, child_name: &str) -> String {
    if parent_key.is_empty() {
        child_name.to_owned()
    } else {
        format!("{parent_key}/{child_name}")
    }
}

fn file_extension_token(name: &str) -> String {
    Path::new(name)
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.trim().to_ascii_lowercase())
        .filter(|e| !e.is_empty() && e.len() <= 24)
        .unwrap_or_else(|| "(none)".to_owned())
}

/// Performs a strictly read-only parallel space breakdown on `root`, deduplicating hardlinks
/// via `(dev, ino)` and honoring Btrfs/filesystem boundaries cleanly.
pub fn analyze_space(
    root: &Path,
    options: SpaceScanOptions,
) -> Result<SpaceBreakdownReport, String> {
    if options.max_depth == 0 {
        return Err("--depth must be >= 1".into());
    }
    if options.top_limit == 0 {
        return Err("--top must be >= 1".into());
    }
    let normalized_category = match options
        .category_filter
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(raw) => Some(normalize_category_filter(raw)?),
        None => None,
    };
    let has_filters = options.min_file_bytes.is_some() || normalized_category.is_some();

    let root_meta = std::fs::metadata(root)
        .map_err(|e| format!("Failed to inspect {}: {e}", root.display()))?;
    if !root_meta.is_dir() {
        return Err(format!("Path is not a directory: {}", root.display()));
    }

    let started = Instant::now();
    let canon_root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    let root_dev = dir_device_id(&canon_root, &root_meta);
    let is_btrfs_fs = cow_fs::is_btrfs(root);
    let worker_count = options.workers.clamp(1, 16);

    let root_task = DirTask {
        abs_path: root.to_path_buf(),
        rel_key: String::new(),
        rel_parts: Vec::new(),
        depth: 0,
    };

    let shared = (
        Mutex::new(SharedWorkQueue {
            queue: VecDeque::from([root_task]),
            in_flight: 1,
        }),
        Condvar::new(),
    );

    let worker_results = std::thread::scope(|scope| {
        let mut handles = Vec::with_capacity(worker_count);
        for _ in 0..worker_count {
            let shared_ref = &shared;
            let same_fs = options.same_filesystem;
            handles.push(scope.spawn(move || {
                let mut batches = Vec::new();
                let mut symlinks = 0u64;
                let mut skipped = 0u64;
                let mut boundaries = 0u64;

                loop {
                    let task = {
                        let (lock, cvar) = shared_ref;
                        let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                        while guard.queue.is_empty() && guard.in_flight > 0 {
                            guard = cvar.wait(guard).unwrap_or_else(|e| e.into_inner());
                        }
                        if guard.queue.is_empty() && guard.in_flight == 0 {
                            break;
                        }
                        guard.queue.pop_front()
                    };

                    let Some(task) = task else {
                        continue;
                    };

                    struct InFlightGuard<'a> {
                        shared: &'a (Mutex<SharedWorkQueue>, Condvar),
                        armed: bool,
                    }
                    impl Drop for InFlightGuard<'_> {
                        fn drop(&mut self) {
                            if self.armed {
                                let (lock, cvar) = self.shared;
                                let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                                guard.in_flight = guard.in_flight.saturating_sub(1);
                                cvar.notify_all();
                            }
                        }
                    }
                    let mut in_flight_guard = InFlightGuard {
                        shared: shared_ref,
                        armed: true,
                    };

                    let mut subdirs = Vec::new();
                    let mut files = Vec::new();
                    let mut has_child_dirs = false;

                    match std::fs::read_dir(&task.abs_path) {
                        Ok(entries) => {
                            for entry in entries {
                                let Ok(entry) = entry else {
                                    skipped = skipped.saturating_add(1);
                                    continue;
                                };
                                let child_path = entry.path();
                                let Ok(meta) = std::fs::symlink_metadata(&child_path) else {
                                    skipped = skipped.saturating_add(1);
                                    continue;
                                };
                                if meta.file_type().is_symlink() {
                                    symlinks = symlinks.saturating_add(1);
                                    continue;
                                }
                                let child_name = entry.file_name().to_string_lossy().into_owned();
                                if meta.is_dir() {
                                    if crosses_dir_boundary(root_dev, &child_path, &meta) {
                                        boundaries = boundaries.saturating_add(1);
                                        if same_fs {
                                            skipped = skipped.saturating_add(1);
                                            continue;
                                        }
                                    }
                                    has_child_dirs = true;
                                    let mut parts = task.rel_parts.clone();
                                    parts.push(child_name.clone());
                                    subdirs.push(DirTask {
                                        abs_path: child_path,
                                        rel_key: join_rel_key(&task.rel_key, &child_name),
                                        rel_parts: parts,
                                        depth: task.depth.saturating_add(1),
                                    });
                                } else if meta.is_file() {
                                    let len = meta.len();
                                    let links = cow_fs::inspect_file_links(&child_path, &meta);
                                    let extension = file_extension_token(&child_name);
                                    files.push(FileSample {
                                        abs_path: child_path,
                                        name: child_name,
                                        extension,
                                        len,
                                        links,
                                    });
                                }
                            }
                        }
                        Err(_) => {
                            skipped = skipped.saturating_add(1);
                        }
                    }

                    let batch_name = if task.depth == 0 {
                        root_display_name(&task.abs_path)
                    } else {
                        task.rel_parts.last().cloned().unwrap_or_default()
                    };
                    batches.push(DirBatch {
                        rel_key: task.rel_key,
                        rel_parts: task.rel_parts,
                        abs_path: task.abs_path,
                        name: batch_name,
                        depth: task.depth,
                        has_child_dirs,
                        files,
                    });

                    let (lock, cvar) = shared_ref;
                    let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                    let added = subdirs.len();
                    guard.queue.extend(subdirs);
                    guard.in_flight = guard.in_flight.saturating_sub(1).saturating_add(added);
                    in_flight_guard.armed = false;
                    if guard.in_flight == 0 || added > 0 {
                        cvar.notify_all();
                    }
                }

                (batches, symlinks, skipped, boundaries)
            }));
        }

        let mut all_batches = Vec::new();
        let mut total_symlinks = 0u64;
        let mut total_skipped = 0u64;
        let mut total_boundaries = 0u64;
        for h in handles {
            let (mut batches, sym, skip, bound) =
                h.join().unwrap_or_else(|_| (Vec::new(), 0, 1, 0));
            all_batches.append(&mut batches);
            total_symlinks = total_symlinks.saturating_add(sym);
            total_skipped = total_skipped.saturating_add(skip);
            total_boundaries = total_boundaries.saturating_add(bound);
        }
        (all_batches, total_symlinks, total_skipped, total_boundaries)
    });

    let (mut batches, symlink_count, skipped_entries, subvolume_boundaries_crossed) =
        worker_results;

    // Sort batches by (depth, rel_key) so hardlink first-seen attribution and tree links are
    // 100% deterministic across parallel runs.
    batches.sort_by(|a, b| {
        a.depth
            .cmp(&b.depth)
            .then_with(|| a.rel_key.cmp(&b.rel_key))
    });

    let mut dirs: HashMap<String, DirTotals> = HashMap::with_capacity(batches.len().max(1));
    dirs.insert(
        String::new(),
        DirTotals {
            abs_path: root.to_path_buf(),
            name: root_display_name(root),
            depth: 0,
            ..Default::default()
        },
    );

    for b in &batches {
        if b.depth == 0 {
            if let Some(root_entry) = dirs.get_mut("") {
                if options.max_depth == 0 && b.has_child_dirs {
                    root_entry.has_hidden_children = true;
                }
            }
            continue;
        }
        let parent_key = b
            .rel_parts
            .get(..b.rel_parts.len().saturating_sub(1))
            .map(|p| p.join("/"))
            .unwrap_or_default();

        if b.depth <= options.max_depth {
            if let Some(parent) = dirs.get_mut(&parent_key) {
                parent.direct_children.push(b.rel_key.clone());
            }
        } else if let Some(parent) = dirs.get_mut(&parent_key) {
            parent.has_hidden_children = true;
        }

        dirs.insert(
            b.rel_key.clone(),
            DirTotals {
                abs_path: b.abs_path.clone(),
                name: b.name.clone(),
                depth: b.depth,
                has_hidden_children: b.depth >= options.max_depth && b.has_child_dirs,
                ..Default::default()
            },
        );

        // Count directory itself in all ancestor dir_count totals.
        for anc_depth in 0..b.rel_parts.len() {
            let anc_key = b.rel_parts[..anc_depth].join("/");
            if let Some(anc) = dirs.get_mut(&anc_key) {
                anc.dir_count = anc.dir_count.saturating_add(1);
            }
        }
    }

    let mut tracker = HardlinkTracker::new();
    let mut top_file_heap: BinaryHeap<RankedFile> =
        BinaryHeap::with_capacity(options.top_limit + 1);
    let mut ext_map: HashMap<String, BucketAccum> = HashMap::new();
    let mut cat_map: BTreeMap<&'static str, BucketAccum> = BTreeMap::new();

    for b in &mut batches {
        b.files.sort_by(|a, b| a.name.cmp(&b.name));
        let file_depth = b.depth.saturating_add(1);
        for f in &b.files {
            if options.min_file_bytes.is_some_and(|min| f.len < min) {
                continue;
            }
            let category = classify_extension(&f.extension);
            if normalized_category
                .as_deref()
                .is_some_and(|want| category != want)
            {
                continue;
            }
            let unique_before = tracker.unique_files;
            let unique_added = tracker.record_links(f.len, f.links);
            let unique_file_inc = tracker.unique_files.saturating_sub(unique_before);

            // Roll up into self + every ancestor directory up to root (`""`).
            for anc_depth in 0..=b.rel_parts.len() {
                let anc_key = b.rel_parts[..anc_depth].join("/");
                if let Some(anc) = dirs.get_mut(&anc_key) {
                    anc.apparent_bytes = anc.apparent_bytes.saturating_add(f.len);
                    anc.deduplicated_bytes = anc.deduplicated_bytes.saturating_add(unique_added);
                    anc.file_entries = anc.file_entries.saturating_add(1);
                }
            }

            let ext_entry = ext_map.entry(f.extension.clone()).or_default();
            ext_entry.apparent_bytes = ext_entry.apparent_bytes.saturating_add(f.len);
            ext_entry.bytes = ext_entry.bytes.saturating_add(unique_added);
            ext_entry.file_count = ext_entry.file_count.saturating_add(unique_file_inc);

            let cat_entry = cat_map.entry(category).or_default();
            cat_entry.apparent_bytes = cat_entry.apparent_bytes.saturating_add(f.len);
            cat_entry.bytes = cat_entry.bytes.saturating_add(unique_added);
            cat_entry.file_count = cat_entry.file_count.saturating_add(unique_file_inc);

            top_file_heap.push(RankedFile {
                bytes: f.len,
                apparent_bytes: f.len,
                path: f.abs_path.to_string_lossy().into_owned(),
                name: f.name.clone(),
                depth: file_depth,
            });
            if top_file_heap.len() > options.top_limit {
                top_file_heap.pop();
            }
        }
    }

    let tree = build_space_node("", &dirs, 0, options.max_depth);

    let mut top_dirs: Vec<TopEntry> = dirs
        .iter()
        .filter(|(k, d)| !k.is_empty() && d.depth >= 1 && (!has_filters || d.file_entries > 0))
        .map(|(_, d)| TopEntry {
            path: d.abs_path.to_string_lossy().into_owned(),
            name: d.name.clone(),
            bytes: d.deduplicated_bytes,
            apparent_bytes: d.apparent_bytes,
            file_count: d.file_entries,
            depth: d.depth,
        })
        .collect();
    top_dirs.sort_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.path.cmp(&b.path)));
    top_dirs.truncate(options.top_limit);

    let mut ranked_files: Vec<RankedFile> = top_file_heap.into_vec();
    ranked_files.sort_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.path.cmp(&b.path)));
    let top_files: Vec<TopEntry> = ranked_files
        .into_iter()
        .map(|rf| TopEntry {
            path: rf.path,
            name: rf.name,
            bytes: rf.bytes,
            apparent_bytes: rf.apparent_bytes,
            file_count: 1,
            depth: rf.depth,
        })
        .collect();

    let mut extensions: Vec<ExtensionStat> = ext_map
        .into_iter()
        .map(|(ext, acc)| {
            let cat = classify_extension(&ext).to_owned();
            ExtensionStat {
                extension: ext,
                category: cat,
                bytes: acc.bytes,
                apparent_bytes: acc.apparent_bytes,
                file_count: acc.file_count,
            }
        })
        .collect();
    extensions.sort_by(|a, b| {
        b.bytes
            .cmp(&a.bytes)
            .then_with(|| a.extension.cmp(&b.extension))
    });
    extensions.truncate(options.top_limit);

    let mut categories: Vec<CategoryStat> = cat_map
        .into_iter()
        .map(|(category, acc)| CategoryStat {
            category: category.to_owned(),
            bytes: acc.bytes,
            apparent_bytes: acc.apparent_bytes,
            file_count: acc.file_count,
        })
        .collect();
    categories.sort_by(|a, b| {
        b.bytes
            .cmp(&a.bytes)
            .then_with(|| a.category.cmp(&b.category))
    });

    let dedup_saved = tracker.hardlink_dedup_bytes();
    let mut warnings = Vec::new();
    if tracker.hardlinked_files > 0 && dedup_saved > 0 {
        warnings.push(format!(
            "{} hardlinked file entries deduplicated by inode (saved {} apparent bytes from double-counting).",
            tracker.hardlinked_files, dedup_saved
        ));
    }
    if subvolume_boundaries_crossed > 0 {
        if options.same_filesystem {
            warnings.push(format!(
                "Skipped {subvolume_boundaries_crossed} mount or Btrfs subvolume boundary/boundaries (--same-fs)."
            ));
        } else {
            warnings.push(format!(
                "Crossed {subvolume_boundaries_crossed} mount or Btrfs subvolume boundary/boundaries during scan."
            ));
        }
    }
    if skipped_entries > 0 {
        warnings.push(format!(
            "{skipped_entries} unreadable or boundary-excluded entry/entries skipped cleanly."
        ));
    }

    let dir_count = dirs.len().saturating_sub(1) as u64;
    let duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);

    Ok(SpaceBreakdownReport {
        root: root.to_string_lossy().into_owned(),
        same_filesystem: options.same_filesystem,
        max_depth: options.max_depth,
        top_limit: options.top_limit,
        min_file_bytes: options.min_file_bytes,
        category_filter: normalized_category,
        total_bytes: tracker.unique_bytes,
        deduplicated_bytes: tracker.unique_bytes,
        apparent_bytes: tracker.apparent_bytes,
        hardlink_dedup_bytes: dedup_saved,
        file_count: tracker.unique_files,
        file_entries: tracker.file_entries,
        dir_count,
        symlink_count,
        hardlinked_files: tracker.hardlinked_files,
        skipped_entries,
        subvolume_boundaries_crossed,
        is_btrfs: is_btrfs_fs,
        duration_ms,
        warnings,
        tree,
        top_dirs,
        top_files,
        extensions,
        categories,
    })
}

fn build_space_node(
    key: &str,
    dirs: &HashMap<String, DirTotals>,
    depth: usize,
    max_depth: usize,
) -> SpaceNode {
    let Some(info) = dirs.get(key) else {
        return SpaceNode {
            name: String::new(),
            path: String::new(),
            apparent_bytes: 0,
            deduplicated_bytes: 0,
            file_entries: 0,
            dir_count: 0,
            truncated_children: false,
            children: Vec::new(),
        };
    };

    let mut children = if depth < max_depth {
        info.direct_children
            .iter()
            .map(|ck| build_space_node(ck, dirs, depth + 1, max_depth))
            .collect::<Vec<_>>()
    } else {
        Vec::new()
    };
    children.sort_by(|a, b| {
        b.deduplicated_bytes
            .cmp(&a.deduplicated_bytes)
            .then_with(|| a.path.cmp(&b.path))
    });
    let mut truncated_children = info.has_hidden_children;
    if children.len() > MAX_TREE_CHILDREN_PER_NODE {
        children.truncate(MAX_TREE_CHILDREN_PER_NODE);
        truncated_children = true;
    }

    SpaceNode {
        name: info.name.clone(),
        path: info.abs_path.to_string_lossy().into_owned(),
        apparent_bytes: info.apparent_bytes,
        deduplicated_bytes: info.deduplicated_bytes,
        file_entries: info.file_entries,
        dir_count: info.dir_count,
        truncated_children,
        children,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn space_breakdown_deduplicates_hardlinks_and_ranks_top_dirs_and_files() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();

        let dir_a = root.join("alpha");
        let dir_b = root.join("beta");
        let dir_sub = dir_b.join("deep").join("leaf");
        std::fs::create_dir_all(&dir_a).unwrap();
        std::fs::create_dir_all(&dir_sub).unwrap();

        let big_file = dir_a.join("bundle.tar");
        std::fs::File::create(&big_file)
            .unwrap()
            .write_all(&vec![0x55u8; 32 * 1024])
            .unwrap();
        // Hardlink inside `dir_b` pointing to `dir_a/bundle.tar`
        std::fs::hard_link(&big_file, dir_b.join("bundle_link.tar")).unwrap();

        let deep_file = dir_sub.join("notes.rs");
        std::fs::File::create(&deep_file)
            .unwrap()
            .write_all(&vec![0x41u8; 8 * 1024])
            .unwrap();

        let report_d1 = analyze_space(
            root,
            SpaceScanOptions {
                max_depth: 1,
                top_limit: 2,
                same_filesystem: false,
                workers: 2,
                ..Default::default()
            },
        )
        .expect("depth=1 scan succeeds");

        // Total apparent is 32KiB + 32KiB + 8KiB = 72KiB; deduplicated is 32KiB + 8KiB = 40KiB.
        assert_eq!(report_d1.apparent_bytes, 72 * 1024);
        assert_eq!(report_d1.deduplicated_bytes, 40 * 1024);
        assert_eq!(report_d1.total_bytes, 40 * 1024);
        assert_eq!(report_d1.hardlink_dedup_bytes, 32 * 1024);
        assert_eq!(report_d1.file_count, 2);
        assert_eq!(report_d1.file_entries, 3);
        assert_eq!(report_d1.hardlinked_files, 2);
        assert_eq!(report_d1.dir_count, 4); // alpha, beta, beta/deep, beta/deep/leaf

        // Depth 1: root has direct children `alpha` and `beta` only; `beta` marks `truncated_children`.
        assert_eq!(report_d1.tree.children.len(), 2);
        let beta_node = report_d1
            .tree
            .children
            .iter()
            .find(|c| c.name == "beta")
            .unwrap();
        assert!(beta_node.truncated_children);
        assert!(beta_node.children.is_empty());

        // Top dirs & top files strictly honor top_limit=2 and descending order
        assert_eq!(report_d1.top_dirs.len(), 2);
        assert!(report_d1.top_dirs[0].bytes >= report_d1.top_dirs[1].bytes);
        assert_eq!(report_d1.top_files.len(), 2);
        assert_eq!(report_d1.top_files[0].bytes, 32 * 1024);

        let report_d3 = analyze_space(
            root,
            SpaceScanOptions {
                max_depth: 3,
                top_limit: 10,
                same_filesystem: false,
                workers: 4,
                ..Default::default()
            },
        )
        .expect("depth=3 scan succeeds");
        let beta_d3 = report_d3
            .tree
            .children
            .iter()
            .find(|c| c.name == "beta")
            .unwrap();
        assert!(!beta_d3.truncated_children);
        assert_eq!(beta_d3.children.len(), 1);
        assert_eq!(beta_d3.children[0].name, "deep");
        assert_eq!(beta_d3.children[0].children[0].name, "leaf");
        assert_eq!(beta_d3.children[0].children[0].deduplicated_bytes, 8 * 1024);
    }

    #[cfg(unix)]
    #[test]
    fn space_breakdown_never_follows_symlink_loops() {
        use std::os::unix::fs::symlink;

        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let sub = root.join("nested");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(sub.join("data.bin"), vec![0x33u8; 4096]).unwrap();
        // Create cyclic symlink pointing back to root and sibling file symlink
        symlink(root, sub.join("loop_to_root")).unwrap();
        symlink(sub.join("data.bin"), root.join("data_link.bin")).unwrap();

        let report = analyze_space(
            root,
            SpaceScanOptions {
                max_depth: 4,
                top_limit: 5,
                same_filesystem: true,
                workers: 4,
                ..Default::default()
            },
        )
        .expect("symlink loop must never hang");

        assert_eq!(report.deduplicated_bytes, 4096);
        assert_eq!(report.file_count, 1);
        assert_eq!(report.symlink_count, 2);
        assert!(format_text_report(&report).contains("Space Breakdown:"));
    }

    #[test]
    fn space_breakdown_rejects_invalid_options_and_missing_dirs() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(analyze_space(
            tmp.path(),
            SpaceScanOptions {
                max_depth: 0,
                ..Default::default()
            }
        )
        .is_err());
        assert!(analyze_space(
            tmp.path(),
            SpaceScanOptions {
                top_limit: 0,
                ..Default::default()
            }
        )
        .is_err());
        assert!(analyze_space(
            &tmp.path().join("does-not-exist"),
            SpaceScanOptions::default()
        )
        .is_err());
        let file_path = tmp.path().join("regular.txt");
        std::fs::write(&file_path, b"hello").unwrap();
        assert!(analyze_space(&file_path, SpaceScanOptions::default()).is_err());
    }

    #[test]
    fn space_breakdown_json_schema_and_core_read_only_integration() {
        let tmp = tempfile::tempdir().unwrap();
        let src_dir = tmp.path().join("src");
        let media_dir = tmp.path().join("media");
        std::fs::create_dir_all(&src_dir).unwrap();
        std::fs::create_dir_all(&media_dir).unwrap();
        std::fs::write(src_dir.join("main.rs"), vec![b'a'; 1024]).unwrap();
        std::fs::write(media_dir.join("clip.png"), vec![b'b'; 2048]).unwrap();

        let data_dir = tempfile::tempdir().unwrap();
        let core = crate::core::Core::new(crate::core::Config {
            smartctl: PathBuf::from("smartctl"),
            data_dir: data_dir.path().to_path_buf(),
            snapshot_dir: Some(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")),
        })
        .unwrap();
        assert!(core
            .read_only_guard
            .load(std::sync::atomic::Ordering::SeqCst));

        let val = core
            .analyze_space_breakdown(&tmp.path().to_string_lossy(), 2, 5, true)
            .expect("read-only space breakdown succeeds with guard active");
        for required_key in [
            "root",
            "same_filesystem",
            "max_depth",
            "top_limit",
            "total_bytes",
            "deduplicated_bytes",
            "apparent_bytes",
            "hardlink_dedup_bytes",
            "file_count",
            "file_entries",
            "dir_count",
            "symlink_count",
            "hardlinked_files",
            "skipped_entries",
            "subvolume_boundaries_crossed",
            "is_btrfs",
            "duration_ms",
            "warnings",
            "tree",
            "top_dirs",
            "top_files",
            "extensions",
            "categories",
        ] {
            assert!(
                !val[required_key].is_null(),
                "missing JSON key: {required_key}"
            );
        }
        assert_eq!(val["deduplicated_bytes"], 3072);
        assert_eq!(val["file_count"], 2);
        assert_eq!(val["top_dirs"][0]["name"], "media");
        assert_eq!(val["categories"].as_array().unwrap().len(), 2);
        core.shutdown();
    }

    #[test]
    fn space_breakdown_filters_by_min_size_and_category() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let src_dir = root.join("src");
        let media_dir = root.join("media");
        std::fs::create_dir_all(&src_dir).unwrap();
        std::fs::create_dir_all(&media_dir).unwrap();
        std::fs::write(src_dir.join("small.rs"), vec![1u8; 512]).unwrap();
        std::fs::write(src_dir.join("large.rs"), vec![2u8; 4096]).unwrap();
        std::fs::write(media_dir.join("thumb.png"), vec![3u8; 512]).unwrap();
        std::fs::write(media_dir.join("clip.mp4"), vec![4u8; 8192]).unwrap();

        let big_only = analyze_space(
            root,
            SpaceScanOptions {
                min_file_bytes: Some(2048),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(big_only.file_count, 2);
        assert_eq!(big_only.deduplicated_bytes, 4096 + 8192);
        assert_eq!(big_only.min_file_bytes, Some(2048));
        assert!(big_only.category_filter.is_none());

        let media_big = analyze_space(
            root,
            SpaceScanOptions {
                min_file_bytes: Some(2048),
                category_filter: Some(" MEDIA ".into()),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(media_big.file_count, 1);
        assert_eq!(media_big.deduplicated_bytes, 8192);
        assert_eq!(media_big.category_filter.as_deref(), Some("media"));
        assert_eq!(media_big.top_files.len(), 1);
        assert_eq!(media_big.top_files[0].name, "clip.mp4");
        assert_eq!(media_big.top_dirs.len(), 1);
        assert_eq!(media_big.top_dirs[0].name, "media");

        let empty_filtered = analyze_space(
            root,
            SpaceScanOptions {
                min_file_bytes: Some(1_000_000),
                category_filter: Some("source_code".into()),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(empty_filtered.file_count, 0);
        assert_eq!(empty_filtered.deduplicated_bytes, 0);
        assert!(empty_filtered.top_dirs.is_empty());
        assert!(empty_filtered.top_files.is_empty());

        let err = analyze_space(
            root,
            SpaceScanOptions {
                category_filter: Some("nonexistent".into()),
                ..Default::default()
            },
        )
        .unwrap_err();
        assert!(err.contains("Invalid category"));
    }
}
