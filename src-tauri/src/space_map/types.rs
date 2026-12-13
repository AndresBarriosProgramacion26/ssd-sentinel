//! Scan options and serialized treemap/analytics report types for `space_map`.

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpaceScanOptions {
    pub max_depth: usize,
    pub top_limit: usize,
    pub same_filesystem: bool,
    pub workers: usize,
    pub min_file_bytes: Option<u64>,
    pub category_filter: Option<String>,
}

impl Default for SpaceScanOptions {
    fn default() -> Self {
        let workers = std::thread::available_parallelism().map_or(4, |n| n.get().clamp(2, 8));
        Self {
            max_depth: 3,
            top_limit: 15,
            same_filesystem: false,
            workers,
            min_file_bytes: None,
            category_filter: None,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SpaceNode {
    pub name: String,
    pub path: String,
    pub apparent_bytes: u64,
    pub deduplicated_bytes: u64,
    pub file_entries: u64,
    pub dir_count: u64,
    pub truncated_children: bool,
    pub children: Vec<SpaceNode>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct TopEntry {
    pub path: String,
    pub name: String,
    pub bytes: u64,
    pub apparent_bytes: u64,
    pub file_count: u64,
    pub depth: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ExtensionStat {
    pub extension: String,
    pub category: String,
    pub bytes: u64,
    pub apparent_bytes: u64,
    pub file_count: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct CategoryStat {
    pub category: String,
    pub bytes: u64,
    pub apparent_bytes: u64,
    pub file_count: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SpaceBreakdownReport {
    pub root: String,
    pub same_filesystem: bool,
    pub max_depth: usize,
    pub top_limit: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min_file_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub category_filter: Option<String>,
    pub total_bytes: u64,
    pub deduplicated_bytes: u64,
    pub apparent_bytes: u64,
    pub hardlink_dedup_bytes: u64,
    pub file_count: u64,
    pub file_entries: u64,
    pub dir_count: u64,
    pub symlink_count: u64,
    pub hardlinked_files: u64,
    pub skipped_entries: u64,
    pub subvolume_boundaries_crossed: u64,
    pub is_btrfs: bool,
    pub duration_ms: u64,
    pub warnings: Vec<String>,
    pub tree: SpaceNode,
    pub top_dirs: Vec<TopEntry>,
    pub top_files: Vec<TopEntry>,
    pub extensions: Vec<ExtensionStat>,
    pub categories: Vec<CategoryStat>,
}
