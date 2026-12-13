//! FIEMAP extent mapping, read-only NTFS cluster mapping, ext superblock inspection, and zone math.

use super::super::ntfs_map::{ClusterOwner, NtfsMapSummary, NtfsVolumeMap, ReadAt};
use super::super::*;
use super::reader::RawDevReader;
use std::os::unix::fs::MetadataExt;

pub(super) fn map_bad_offsets_to_files_fiemap(
    core: &Core,
    root: &Path,
    part_start: u64,
    part_len: u64,
    bad_offsets: &[u64],
) -> Vec<Value> {
    let rel_bad: Vec<u64> = bad_offsets
        .iter()
        .copied()
        .filter(|&o| o >= part_start && o < part_start.saturating_add(part_len))
        .map(|o| o - part_start)
        .collect();
    if rel_bad.is_empty() {
        return Vec::new();
    }
    let Ok(root_dev) = std::fs::metadata(root).map(|m| m.dev()) else {
        return Vec::new();
    };
    let mut stack = vec![root.to_path_buf()];
    let mut out = Vec::new();
    let mut visited = 0usize;
    let mut fiemap_probed = 0usize;
    let mut fiemap_supported = false;
    while let Some(dir) = stack.pop() {
        if cancelled(core).is_err() || out.len() >= 128 || visited >= 15000 {
            break;
        }
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.filter_map(Result::ok) {
            visited += 1;
            if visited >= 15000 || out.len() >= 128 {
                break;
            }
            let p = entry.path();
            if platform::reparse(&p) {
                continue;
            }
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            if meta.dev() != root_dev {
                continue;
            }
            if meta.is_dir() {
                let name = entry.file_name().to_string_lossy().to_string();
                if !matches!(name.as_str(), "proc" | "sys" | "dev" | "run") && stack.len() < 1024 {
                    stack.push(p);
                }
            } else if meta.is_file() && meta.len() > 0 {
                fiemap_probed += 1;
                if let Some(exts) = crate::platform_linux::fiemap_extents(&p) {
                    fiemap_supported = true;
                    if let Some(&bad_off) = rel_bad.iter().find(|&&b| {
                        exts.iter()
                            .any(|&(phys, len)| b >= phys && b < phys.saturating_add(len))
                    }) {
                        let rel = p
                            .strip_prefix(root)
                            .unwrap_or(&p)
                            .to_string_lossy()
                            .into_owned();
                        out.push(json!({
                            "path": rel,
                            "block": 0,
                            "error": format!("Bozuk disk baytı {bad_off} bu dosya ile örtüşüyor.")
                        }));
                    }
                } else if !fiemap_supported && fiemap_probed >= 4 {
                    // Filesystem (e.g. ntfs-3g/FUSE) does not support FS_IOC_FIEMAP; bail fast.
                    return Vec::new();
                }
            }
        }
    }
    out
}

pub(super) fn merge_adjacent_lcns(mut lcns: Vec<u64>) -> Vec<(u64, u64)> {
    lcns.sort_unstable();
    lcns.dedup();
    let mut spans: Vec<(u64, u64)> = Vec::new();
    for lcn in lcns {
        match spans.last_mut() {
            Some((s, n)) if s.checked_add(*n) == Some(lcn) => *n += 1,
            _ => spans.push((lcn, 1)),
        }
    }
    spans
}

/// Maps bad physical byte offsets onto NTFS `$MFT` files and `$Bitmap` free/allocated status
/// strictly read-only, working on both `ntfs-3g`/`fuseblk` mounts and unmounted raw partitions.
pub(super) fn map_bad_offsets_ntfs(
    core: &Core,
    reader: &mut RawDevReader,
    part_start: u64,
    part_len: u64,
    bad_offsets: &[u64],
) -> (Vec<Value>, Option<NtfsMapSummary>) {
    let in_part: Vec<u64> = bad_offsets
        .iter()
        .copied()
        .filter(|&o| o >= part_start && o < part_start.saturating_add(part_len))
        .collect();
    if in_part.is_empty() {
        return (Vec::new(), None);
    }
    let Ok(Some(mut map)) = NtfsVolumeMap::open(reader, part_start, part_len) else {
        return (Vec::new(), None);
    };
    let cluster = map.boot.cluster_bytes;
    let lcns: Vec<u64> = in_part
        .iter()
        .map(|&o| (o - part_start) / cluster)
        .collect();
    let spans = merge_adjacent_lcns(lcns);
    let (owners, summary) = map.classify_spans(reader, &spans, &core.job_cancel);
    let mut files = Vec::new();
    let mut seen_paths = std::collections::HashSet::new();
    for (idx, owner) in owners.into_iter().enumerate() {
        if files.len() >= 128 {
            break;
        }
        let (lcn, cnt) = spans[idx];
        match owner {
            ClusterOwner::UserFile { paths } => {
                for p in paths {
                    if seen_paths.insert(p.clone()) && files.len() < 128 {
                        files.push(json!({
                            "path": p,
                            "block": 0,
                            "lcn": lcn,
                            "clusters": cnt,
                            "error": format!("NTFS $MFT eşlemesi: bozuk LCN {lcn} ({cnt} küme) bu dosyaya ait.")
                        }));
                    }
                }
            }
            ClusterOwner::SystemMetadata { names } => {
                for n in names {
                    let key = format!("[NTFS] {n}");
                    if seen_paths.insert(key.clone()) && files.len() < 128 {
                        files.push(json!({
                            "path": key,
                            "block": 0,
                            "lcn": lcn,
                            "clusters": cnt,
                            "error": format!("NTFS sistem meta verisi ({n}) bozuk LCN {lcn} ile örtüşüyor.")
                        }));
                    }
                }
            }
            ClusterOwner::Unallocated | ClusterOwner::UnknownAllocated { .. } => {}
        }
    }
    (files, Some(summary))
}

pub(super) fn fmt_scan_amount(bytes: u64) -> String {
    if bytes < 1_000_000_000 {
        format!("{:.1} MB", bytes as f64 / 1e6)
    } else {
        format!("{:.1} GB", bytes as f64 / 1e9)
    }
}

pub(super) fn parse_ext_superblock_block_size(sb: &[u8]) -> Option<u32> {
    if sb.len() < 60 {
        return None;
    }
    let magic = u16::from_le_bytes(sb[56..58].try_into().ok()?);
    if magic != 0xEF53 {
        return None;
    }
    let log_bs = u32::from_le_bytes(sb[24..28].try_into().ok()?);
    let bs = 1024u32.checked_shl(log_bs)?;
    matches!(bs, 1024 | 2048 | 4096).then_some(bs)
}

/// Checks ext2/3/4 superblock magic (`0xEF53`) at `part_start + 1024 + 56`, returning the
/// ext filesystem block size (`1024`, `2048`, or `4096`) when detected.
pub(super) fn detect_ext_block_size<R: ReadAt>(reader: &mut R, part_start: u64) -> Option<u32> {
    let aligned_start = part_start & !4095u64;
    let lead = (part_start - aligned_start) as usize;
    let total = (lead + 2048).div_ceil(4096) * 4096;
    let mut buf = vec![0u8; total];
    let n = reader.read_at(aligned_start, &mut buf).ok()?;
    if n < lead + 2048 {
        return None;
    }
    parse_ext_superblock_block_size(&buf[lead + 1024..lead + 2048])
}

pub(super) fn scan_progress_pct(done_bytes: u64, total_scan_bytes: u64) -> u64 {
    let total = u128::from(total_scan_bytes.max(1));
    (u128::from(done_bytes).saturating_mul(100) / total).min(99) as u64
}

pub(super) fn compute_zone_bounds(
    range_start: u64,
    total_scan_bytes: u64,
    total_zones: usize,
    index: usize,
    align: u64,
) -> (u64, u64) {
    let zones = total_zones.max(1) as u128;
    let a = u128::from(align.max(1));
    let start_rel = ((u128::from(total_scan_bytes) * (index as u128) / zones) / a) * a;
    let zone_start = range_start.saturating_add(u64::try_from(start_rel).unwrap_or(u64::MAX));
    let zone_end = if index + 1 >= total_zones {
        range_start.saturating_add(total_scan_bytes)
    } else {
        let end_rel = ((u128::from(total_scan_bytes) * ((index + 1) as u128) / zones) / a) * a;
        range_start.saturating_add(u64::try_from(end_rel).unwrap_or(u64::MAX))
    };
    (zone_start, zone_end)
}

/// Maps a partition-relative byte span `[rel_start, rel_start + byte_len)` to overlapping
/// NTFS `(start_lcn, cluster_count)`, preserving straddling tail clusters when `cluster_bytes > 4096`.
pub(super) fn byte_span_to_cluster_span(
    rel_start: u64,
    byte_len: u64,
    cluster_bytes: u64,
) -> (u64, u64) {
    let csize = cluster_bytes.max(1);
    let start_lcn = rel_start / csize;
    let end_lcn = rel_start.saturating_add(byte_len).div_ceil(csize);
    let count = end_lcn.saturating_sub(start_lcn).max(1);
    (start_lcn, count)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct MemReader(Vec<u8>);

    impl ReadAt for MemReader {
        fn read_at(&mut self, offset: u64, out: &mut [u8]) -> Result<usize, String> {
            let Ok(off) = usize::try_from(offset) else {
                return Ok(0);
            };
            if off >= self.0.len() {
                return Ok(0);
            }
            let n = out.len().min(self.0.len() - off);
            out[..n].copy_from_slice(&self.0[off..off + n]);
            Ok(n)
        }
    }

    #[test]
    fn detect_ext_block_size_handles_aligned_unaligned_and_truncated_images() {
        for (part_start, log_bs, expected) in [
            (4096u64, 0u32, Some(1024)),
            (4096u64, 1u32, Some(2048)),
            (4096u64, 2u32, Some(4096)),
            (512u64, 2u32, Some(4096)),
        ] {
            let mut img = vec![0u8; part_start as usize + 2048];
            let sb = part_start as usize + 1024;
            img[sb + 56..sb + 58].copy_from_slice(&0xEF53u16.to_le_bytes());
            img[sb + 24..sb + 28].copy_from_slice(&log_bs.to_le_bytes());
            let mut reader = MemReader(img);
            assert_eq!(detect_ext_block_size(&mut reader, part_start), expected);
        }

        let mut no_magic = MemReader(vec![0u8; 8192]);
        assert_eq!(detect_ext_block_size(&mut no_magic, 4096), None);

        let mut truncated = MemReader(vec![0u8; 4096 + 1500]);
        assert_eq!(detect_ext_block_size(&mut truncated, 4096), None);
    }

    #[test]
    fn mapping_helpers_clamp_zero_inputs_and_saturate_max_bounds() {
        assert_eq!(byte_span_to_cluster_span(0, 0, 0), (0, 1));
        assert_eq!(
            byte_span_to_cluster_span(u64::MAX, 4096, 4096),
            (u64::MAX / 4096, 1)
        );

        assert_eq!(compute_zone_bounds(4096, 0, 0, 0, 0), (4096, 4096));
        assert_eq!(compute_zone_bounds(8192, 0, 200, 10, 4096), (8192, 8192));
    }
}
