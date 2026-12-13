//! Read-only NTFS `$MFT` and `$Bitmap` LBA mapper for Linux surface diagnostics & repair.
//!
//! When Linux `FS_IOC_FIEMAP` is unavailable (e.g. `ntfs-3g` / `fuseblk` mounts or unmounted
//! raw NTFS partitions), this module parses the NTFS boot sector, `$MFT` (record #0), and
//! `$Bitmap` (record #6) strictly read-only to:
//! 1. Map bad/weak physical LBA spans back to owning active user files or NTFS system records.
//! 2. Verify whether a target cluster span is provably unallocated (`$Bitmap` bit = 0 and no
//!    overlapping active `$MFT` data run) before allowing raw HDD sector remap.
//!
//! Every ambiguity or I/O error fails closed (`UnknownAllocated`), never classifying an
//! uncertain cluster as free space.

use crate::recovery::decode_ntfs_data_runs;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// Maximum `$MFT` bytes scanned during reverse owner lookup (caps runtime while covering
/// up to ~1,048,576 MFT records on large multi-terabyte volumes).
const MAX_MFT_SCAN_BYTES: u64 = 1024 * 1024 * 1024;
const MAX_MFT_READ_ERRORS: u64 = 8;
const MAX_MFT_SCAN_SECS: u64 = 20;
const MFT_READ_CHUNK: usize = 1024 * 1024;
const BITMAP_PAGE_BYTES: usize = 4096;
const MAX_BITMAP_CACHE_PAGES: usize = 256;

/// Strictly read-only random-access byte reader abstraction (implemented by both raw Linux
/// block readers / Polkit helper and in-memory/file unit test fixtures).
pub trait ReadAt {
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> Result<usize, String>;
}

/// Parsed NTFS Volume Boot Record (VBR) geometry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NtfsBootInfo {
    pub part_start_bytes: u64,
    pub part_len_bytes: u64,
    pub bytes_per_sector: u64,
    pub cluster_bytes: u64,
    pub total_clusters: u64,
    pub mft_lcn: u64,
    pub mft_record_size: usize,
}

impl NtfsBootInfo {
    /// Parses the 512-byte NTFS boot sector at `part_start_bytes`.
    pub fn parse(sector0: &[u8], part_start_bytes: u64, part_len_bytes: u64) -> Option<Self> {
        if sector0.len() < 80 || &sector0[3..11] != b"NTFS    " {
            return None;
        }
        let bps = u64::from(u16::from_le_bytes(sector0[11..13].try_into().ok()?));
        if !(512..=4096).contains(&bps) || !bps.is_power_of_two() {
            return None;
        }
        let spc_raw = sector0[13];
        let spc: u64 = if spc_raw == 0 {
            return None;
        } else if spc_raw <= 128 {
            if !spc_raw.is_power_of_two() {
                return None;
            }
            u64::from(spc_raw)
        } else {
            // NTFS encodes large cluster counts (>128 sectors) as 2^(256 - raw).
            let shift = 256u32.saturating_sub(u32::from(spc_raw));
            if shift > 16 {
                return None;
            }
            1u64 << shift
        };
        let cluster_bytes = bps.checked_mul(spc)?;
        if !(512..=2 * 1024 * 1024).contains(&cluster_bytes) {
            return None;
        }
        let total_sectors = u64::from_le_bytes(sector0[40..48].try_into().ok()?);
        let total_clusters = total_sectors.checked_div(spc)?;
        if total_clusters < 16 {
            return None;
        }
        let mft_lcn = u64::from_le_bytes(sector0[48..56].try_into().ok()?);
        if mft_lcn >= total_clusters {
            return None;
        }
        let raw_rec = sector0[64] as i8;
        let rec_size_u64 = if raw_rec < 0 {
            let shift = (-i32::from(raw_rec)) as u32;
            if !(9..=16).contains(&shift) {
                return None;
            }
            1u64 << shift
        } else if raw_rec > 0 {
            u64::from(raw_rec as u8).checked_mul(cluster_bytes)?
        } else {
            return None;
        };
        let mft_record_size = usize::try_from(rec_size_u64).ok()?;
        if !(512..=16384).contains(&mft_record_size) || !mft_record_size.is_power_of_two() {
            return None;
        }
        Some(Self {
            part_start_bytes,
            part_len_bytes,
            bytes_per_sector: bps,
            cluster_bytes,
            total_clusters,
            mft_lcn,
            mft_record_size,
        })
    }

    pub fn lcn_to_disk_offset(&self, lcn: u64) -> Option<u64> {
        lcn.checked_mul(self.cluster_bytes)?
            .checked_add(self.part_start_bytes)
    }
}

/// Classification of a target LCN span on an NTFS volume.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ClusterOwner {
    /// Provably unallocated in `$Bitmap` (all bits = 0) and unclaimed by active `$MFT` runs.
    Unallocated,
    /// Owned by one or more active user files or directories.
    UserFile { paths: Vec<String> },
    /// Owned by NTFS system metadata (`$MFT`, `$Bitmap`, `$LogFile`, `$BadClus`, etc.).
    SystemMetadata { names: Vec<String> },
    /// Allocated in `$Bitmap` (or unreadable `$Bitmap` / incomplete MFT), owner uncertain.
    UnknownAllocated { reason: String },
}

impl ClusterOwner {
    pub fn is_provably_unallocated(&self) -> bool {
        matches!(self, Self::Unallocated)
    }
}

/// Summary of an NTFS LBA ownership analysis pass.
#[derive(Clone, Debug, Default, Serialize)]
pub struct NtfsMapSummary {
    pub cluster_bytes: u64,
    pub total_clusters: u64,
    pub mft_records_scanned: u64,
    pub mft_read_errors: u64,
    pub mft_complete: bool,
    pub unallocated_regions: usize,
    pub user_file_regions: usize,
    pub system_metadata_regions: usize,
    pub unknown_allocated_regions: usize,
}

/// Read-only handle to an NTFS volume's `$MFT` and `$Bitmap` data runs.
pub struct NtfsVolumeMap {
    pub boot: NtfsBootInfo,
    pub mft_runs: Vec<(i64, u64)>,
    pub mft_size_bytes: u64,
    pub bitmap_runs: Vec<(i64, u64)>,
    pub bitmap_size_bytes: u64,
    bitmap_cache: HashMap<u64, Vec<u8>>,
}

fn apply_usa_fixup(record: &[u8]) -> Option<Vec<u8>> {
    if record.len() < 512 || &record[0..4] != b"FILE" {
        return None;
    }
    let mut buf = record.to_vec();
    let usa_off = u16::from_le_bytes(buf[4..6].try_into().ok()?) as usize;
    let usa_cnt = u16::from_le_bytes(buf[6..8].try_into().ok()?) as usize;
    if usa_cnt >= 2 && usa_off + usa_cnt * 2 <= buf.len() {
        let usn = [buf[usa_off], buf[usa_off + 1]];
        for s in 1..usa_cnt {
            let end = s * 512 - 2;
            if end + 2 <= buf.len() && buf[end..end + 2] == usn {
                let seq_off = usa_off + s * 2;
                buf[end] = buf[seq_off];
                buf[end + 1] = buf[seq_off + 1];
            }
        }
    }
    Some(buf)
}

fn decode_utf16le_slice(bytes: &[u8]) -> String {
    let words: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes(*c))
        .collect();
    String::from_utf16_lossy(&words)
        .trim_end_matches('\0')
        .to_owned()
}

/// Extracts unnamed non-resident `$DATA` runs and logical data size from an MFT record.
fn extract_primary_data_runs(record: &[u8], cluster_bytes: u64) -> Option<(Vec<(i64, u64)>, u64)> {
    let buf = apply_usa_fixup(record)?;
    let mut attr_off = u16::from_le_bytes(buf[20..22].try_into().ok()?) as usize;
    while attr_off + 16 <= buf.len() {
        let attr_type = u32::from_le_bytes(buf[attr_off..attr_off + 4].try_into().ok()?);
        if attr_type == 0xFFFF_FFFF {
            break;
        }
        let attr_len =
            u32::from_le_bytes(buf[attr_off + 4..attr_off + 8].try_into().ok()?) as usize;
        let Some(attr_end) = attr_off
            .checked_add(attr_len)
            .filter(|&end| attr_len >= 16 && end <= buf.len())
        else {
            break;
        };
        let non_resident = buf[attr_off + 8] != 0;
        let name_len = buf[attr_off + 9];
        if attr_type == 0x80
            && name_len == 0
            && non_resident
            && attr_end.saturating_sub(attr_off) >= 56
        {
            let run_off =
                u16::from_le_bytes(buf[attr_off + 32..attr_off + 34].try_into().ok()?) as usize;
            let real_size = u64::from_le_bytes(buf[attr_off + 48..attr_off + 56].try_into().ok()?);
            if let Some(run_start) = attr_off.checked_add(run_off).filter(|&s| s <= attr_end) {
                let runs = decode_ntfs_data_runs(&buf[run_start..attr_end]);
                if !runs.is_empty() {
                    let alloc_bytes: u64 = runs.iter().fold(0u64, |acc, (_, c)| {
                        acc.saturating_add(c.saturating_mul(cluster_bytes))
                    });
                    let size = if real_size > 0 && real_size <= alloc_bytes {
                        real_size
                    } else {
                        alloc_bytes
                    };
                    return Some((runs, size));
                }
            }
        }
        attr_off = attr_end;
    }
    None
}

struct ParsedActiveRecord {
    record_index: u64,
    base_record: Option<u64>,
    is_dir: bool,
    parent_record: u64,
    name: String,
    runs: Vec<(u64, u64)>,
}

/// Parses an **in-use** MFT record (base or extension) extracting filename/parent and all
/// non-resident `$DATA` (`0x80`) + `$INDEX_ALLOCATION` (`0xA0`) cluster runs `(lcn, len)`.
fn parse_active_mft_record(record: &[u8], record_index: u64) -> Option<ParsedActiveRecord> {
    let buf = apply_usa_fixup(record)?;
    let flags = u16::from_le_bytes(buf[22..24].try_into().ok()?);
    let in_use = (flags & 0x0001) != 0;
    if !in_use {
        return None;
    }
    let is_dir = (flags & 0x0002) != 0;
    let base_raw = u64::from_le_bytes(buf[32..40].try_into().ok()?);
    let base_idx = base_raw & 0x0000_FFFF_FFFF_FFFF;
    let base_record = (base_idx != 0 && base_idx != record_index).then_some(base_idx);

    let mut attr_off = u16::from_le_bytes(buf[20..22].try_into().ok()?) as usize;
    let mut best_name = String::new();
    let mut best_ns = u8::MAX;
    let mut parent_record = 5u64;
    let mut runs: Vec<(u64, u64)> = Vec::new();

    while attr_off + 16 <= buf.len() {
        let attr_type = u32::from_le_bytes(buf[attr_off..attr_off + 4].try_into().ok()?);
        if attr_type == 0xFFFF_FFFF {
            break;
        }
        let attr_len =
            u32::from_le_bytes(buf[attr_off + 4..attr_off + 8].try_into().ok()?) as usize;
        let Some(attr_end) = attr_off
            .checked_add(attr_len)
            .filter(|&end| attr_len >= 16 && end <= buf.len())
        else {
            break;
        };
        let non_resident = buf[attr_off + 8] != 0;

        if attr_type == 0x30 && !non_resident && attr_end.saturating_sub(attr_off) >= 22 {
            let val_off =
                u16::from_le_bytes(buf[attr_off + 20..attr_off + 22].try_into().ok()?) as usize;
            if let Some(base) = attr_off.checked_add(val_off) {
                if base.checked_add(66).is_some_and(|e| e <= attr_end) {
                    let p_raw = u64::from_le_bytes(buf[base..base + 8].try_into().ok()?);
                    let p_idx = p_raw & 0x0000_FFFF_FFFF_FFFF;
                    let fn_chars = buf[base + 64] as usize;
                    let ns = buf[base + 65];
                    let name_start = base + 66;
                    let name_end = name_start
                        .saturating_add(fn_chars.saturating_mul(2))
                        .min(attr_end);
                    let decoded = decode_utf16le_slice(&buf[name_start..name_end]);
                    if !decoded.is_empty() && (best_ns == u8::MAX || best_ns == 2 || ns != 2) {
                        best_name = decoded;
                        best_ns = ns;
                        parent_record = p_idx;
                    }
                }
            }
        } else if matches!(attr_type, 0x80 | 0xA0)
            && non_resident
            && attr_end.saturating_sub(attr_off) >= 56
        {
            let run_off =
                u16::from_le_bytes(buf[attr_off + 32..attr_off + 34].try_into().ok()?) as usize;
            if let Some(run_start) = attr_off.checked_add(run_off).filter(|&s| s <= attr_end) {
                for (lcn, count) in decode_ntfs_data_runs(&buf[run_start..attr_end]) {
                    if lcn >= 0 && count > 0 {
                        runs.push((lcn as u64, count));
                    }
                }
            }
        }
        attr_off = attr_end;
    }

    if best_name.is_empty() && runs.is_empty() && !is_dir {
        return None;
    }
    Some(ParsedActiveRecord {
        record_index,
        base_record,
        is_dir,
        parent_record,
        name: best_name,
        runs,
    })
}

fn read_aligned_exact<R: ReadAt>(
    reader: &mut R,
    offset: u64,
    out: &mut [u8],
) -> Result<(), String> {
    // Align reads to 4096 bytes so O_DIRECT raw Linux block readers always succeed.
    let aligned_start = offset & !4095u64;
    let lead = (offset - aligned_start) as usize;
    let total_aligned = (lead + out.len()).div_ceil(4096) * 4096;
    let mut tmp = vec![0u8; total_aligned];
    let n = reader.read_at(aligned_start, &mut tmp)?;
    if n < lead + out.len() {
        return Err(format!(
            "Eksik NTFS ham okuması (ofset {offset}, beklenen {}, okunan {n}).",
            lead + out.len()
        ));
    }
    out.copy_from_slice(&tmp[lead..lead + out.len()]);
    Ok(())
}

/// Translates a logical byte offset inside a non-resident attribute stream into a physical
/// disk byte offset `(disk_offset, contiguous_bytes_remaining)`.
fn translate_stream_offset(
    boot: &NtfsBootInfo,
    runs: &[(i64, u64)],
    stream_byte_off: u64,
) -> Option<(u64, u64)> {
    let mut vcn_byte = 0u64;
    for &(lcn, count) in runs {
        let run_bytes = count.checked_mul(boot.cluster_bytes)?;
        let next_vcn = vcn_byte.checked_add(run_bytes)?;
        if stream_byte_off < next_vcn {
            if lcn < 0 {
                return None;
            }
            let in_run = stream_byte_off - vcn_byte;
            let phys_start = boot.lcn_to_disk_offset(lcn as u64)?;
            let phys = phys_start.checked_add(in_run)?;
            return Some((phys, run_bytes - in_run));
        }
        vcn_byte = next_vcn;
    }
    None
}

impl NtfsVolumeMap {
    /// Opens an NTFS volume strictly read-only from `part_start_bytes` on the underlying
    /// physical disk reader. Returns `Ok(None)` if the partition is not NTFS.
    pub fn open<R: ReadAt>(
        reader: &mut R,
        part_start_bytes: u64,
        part_len_bytes: u64,
    ) -> Result<Option<Self>, String> {
        let mut boot_buf = [0u8; 512];
        read_aligned_exact(reader, part_start_bytes, &mut boot_buf)?;
        let Some(boot) = NtfsBootInfo::parse(&boot_buf, part_start_bytes, part_len_bytes) else {
            return Ok(None);
        };

        // Read MFT record #0 ($MFT) to get all MFT extents.
        let mft_start = boot
            .lcn_to_disk_offset(boot.mft_lcn)
            .ok_or_else(|| "NTFS $MFT ofseti taştı.".to_string())?;
        let mut rec0 = vec![0u8; boot.mft_record_size];
        read_aligned_exact(reader, mft_start, &mut rec0)?;
        let (mft_runs, mft_size_bytes) = extract_primary_data_runs(&rec0, boot.cluster_bytes)
            .ok_or_else(|| "NTFS $MFT veri çalıştırmaları okunamadı.".to_string())?;

        // Read MFT record #6 ($Bitmap) via $MFT stream translation.
        let rec6_stream_off = 6u64.saturating_mul(boot.mft_record_size as u64);
        let (rec6_phys, avail) = translate_stream_offset(&boot, &mft_runs, rec6_stream_off)
            .ok_or_else(|| "NTFS $Bitmap kaydı (#6) bulunamadı.".to_string())?;
        if avail < boot.mft_record_size as u64 {
            return Err("NTFS $Bitmap kaydı birden fazla parçaya bölünmüş.".into());
        }
        let mut rec6 = vec![0u8; boot.mft_record_size];
        read_aligned_exact(reader, rec6_phys, &mut rec6)?;
        let (bitmap_runs, bitmap_size_bytes) = extract_primary_data_runs(&rec6, boot.cluster_bytes)
            .ok_or_else(|| "NTFS $Bitmap veri çalıştırmaları okunamadı.".to_string())?;

        Ok(Some(Self {
            boot,
            mft_runs,
            mft_size_bytes,
            bitmap_runs,
            bitmap_size_bytes,
            bitmap_cache: HashMap::new(),
        }))
    }

    /// Reads one 4 KiB page of `$Bitmap` at logical byte offset `page_off` (4K-aligned),
    /// spanning fragmented `$Bitmap` extents when a volume uses sub-4 KiB clusters.
    fn load_bitmap_page<R: ReadAt>(
        &mut self,
        reader: &mut R,
        page_off: u64,
    ) -> Result<&[u8], String> {
        if !self.bitmap_cache.contains_key(&page_off) {
            if self.bitmap_cache.len() >= MAX_BITMAP_CACHE_PAGES {
                self.bitmap_cache.clear();
            }
            let target_len = (BITMAP_PAGE_BYTES as u64)
                .min(self.bitmap_size_bytes.saturating_sub(page_off))
                as usize;
            let mut page = vec![0xFFu8; BITMAP_PAGE_BYTES]; // fail-closed default = allocated
            let mut filled = 0usize;
            while filled < target_len {
                let cur_off = page_off + filled as u64;
                let (phys, avail) = translate_stream_offset(&self.boot, &self.bitmap_runs, cur_off)
                    .ok_or_else(|| format!("Failed to map $Bitmap stream offset {cur_off}."))?;
                let to_read = (target_len - filled).min(avail as usize);
                if to_read == 0 {
                    break;
                }
                read_aligned_exact(reader, phys, &mut page[filled..filled + to_read])?;
                filled += to_read;
            }
            self.bitmap_cache.insert(page_off, page);
        }
        Ok(self.bitmap_cache[&page_off].as_slice())
    }

    /// Returns `Ok(true)` if cluster `lcn` is marked allocated in `$Bitmap`, `Ok(false)` if free.
    /// Any out-of-range LCN or I/O error returns `Err` (fail-closed).
    pub fn is_cluster_allocated<R: ReadAt>(
        &mut self,
        reader: &mut R,
        lcn: u64,
    ) -> Result<bool, String> {
        if lcn >= self.boot.total_clusters {
            return Err(format!(
                "LCN {lcn} bölüm sınırını ({}) aşıyor.",
                self.boot.total_clusters
            ));
        }
        let byte_idx = lcn / 8;
        if byte_idx >= self.bitmap_size_bytes {
            return Err(format!("LCN {lcn} $Bitmap boyutunu aşıyor."));
        }
        let page_off = byte_idx & !(BITMAP_PAGE_BYTES as u64 - 1);
        let in_page = (byte_idx - page_off) as usize;
        let page = self.load_bitmap_page(reader, page_off)?;
        Ok(((page[in_page] >> (lcn % 8)) & 1) != 0)
    }

    /// Checks whether EVERY cluster in `[start_lcn, start_lcn + count)` is free (`0`) in `$Bitmap`.
    /// Returns `Ok(false)` if any cluster is allocated, `Ok(true)` if every cluster is free,
    /// or `Err` on any read/bounds error (fail-closed).
    pub fn is_span_unallocated_in_bitmap<R: ReadAt>(
        &mut self,
        reader: &mut R,
        start_lcn: u64,
        count: u64,
    ) -> Result<bool, String> {
        if count == 0 {
            return Ok(false);
        }
        let end = start_lcn
            .checked_add(count)
            .ok_or_else(|| "LCN aralığı taştı.".to_string())?;
        for lcn in start_lcn..end {
            if self.is_cluster_allocated(reader, lcn)? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Classifies each target `(start_lcn, count)` span by cross-checking BOTH `$Bitmap` and
    /// active `$MFT` records (user files, directories, and NTFS system metadata).
    pub fn classify_spans<R: ReadAt>(
        &mut self,
        reader: &mut R,
        spans: &[(u64, u64)],
        cancel: &AtomicBool,
    ) -> (Vec<ClusterOwner>, NtfsMapSummary) {
        let mut summary = NtfsMapSummary {
            cluster_bytes: self.boot.cluster_bytes,
            total_clusters: self.boot.total_clusters,
            ..Default::default()
        };
        if spans.is_empty() {
            summary.mft_complete = true;
            return (Vec::new(), summary);
        }

        // 1) Fast O(1)-per-page $Bitmap check for every target span.
        let mut bitmap_free: Vec<Result<bool, String>> = Vec::with_capacity(spans.len());
        for &(start, count) in spans {
            bitmap_free.push(self.is_span_unallocated_in_bitmap(reader, start, count));
        }

        // 2) Sequential scan of $MFT to locate active user/system records overlapping ANY span
        //    (including double-checking spans $Bitmap reported free as defense-in-depth).
        let rec_size = self.boot.mft_record_size;
        let max_scan_bytes = self.mft_size_bytes.min(MAX_MFT_SCAN_BYTES);
        let mut mft_complete = self.mft_size_bytes <= MAX_MFT_SCAN_BYTES;

        // Track directory tree and base record names so extension records resolve cleanly.
        let mut dirs: HashMap<u64, (u64, String)> = HashMap::new();
        let mut names_by_record: HashMap<u64, (u64, String)> = HashMap::new();
        // Hits per span index -> Vec<(effective_record_id, inline_name_if_known)>
        let mut hits: Vec<HashSet<u64>> = vec![HashSet::new(); spans.len()];

        let mut chunk_buf = vec![0u8; MFT_READ_CHUNK];
        let mut stream_off = 0u64;
        let mut record_index = 0u64;
        let mft_started = Instant::now();

        for &(lcn, clusters) in &self.mft_runs {
            if stream_off >= max_scan_bytes
                || cancel.load(Ordering::SeqCst)
                || summary.mft_read_errors >= MAX_MFT_READ_ERRORS
                || mft_started.elapsed() >= Duration::from_secs(MAX_MFT_SCAN_SECS)
            {
                if stream_off < self.mft_size_bytes {
                    mft_complete = false;
                }
                break;
            }
            if lcn < 0 || clusters == 0 {
                continue;
            }
            let run_bytes = clusters.saturating_mul(self.boot.cluster_bytes);
            let Some(phys_base) = self.boot.lcn_to_disk_offset(lcn as u64) else {
                mft_complete = false;
                break;
            };
            let mut in_run = 0u64;
            while in_run < run_bytes && stream_off < max_scan_bytes {
                if cancel.load(Ordering::SeqCst)
                    || summary.mft_read_errors >= MAX_MFT_READ_ERRORS
                    || mft_started.elapsed() >= Duration::from_secs(MAX_MFT_SCAN_SECS)
                {
                    mft_complete = false;
                    break;
                }
                let want = (run_bytes - in_run)
                    .min(max_scan_bytes - stream_off)
                    .min(MFT_READ_CHUNK as u64) as usize;
                let aligned_want = (want / rec_size) * rec_size;
                if aligned_want == 0 {
                    break;
                }
                let Some(read_off) = phys_base.checked_add(in_run) else {
                    mft_complete = false;
                    break;
                };
                let read_res = reader.read_at(read_off, &mut chunk_buf[..aligned_want]);
                let valid_len = match read_res {
                    Ok(n) => (n / rec_size) * rec_size,
                    Err(_) => {
                        // A bad sector inside $MFT itself: record error and skip this chunk.
                        summary.mft_read_errors = summary.mft_read_errors.saturating_add(1);
                        mft_complete = false;
                        record_index =
                            record_index.saturating_add((aligned_want / rec_size) as u64);
                        in_run = in_run.saturating_add(aligned_want as u64);
                        stream_off = stream_off.saturating_add(aligned_want as u64);
                        continue;
                    }
                };
                if valid_len < aligned_want {
                    mft_complete = false;
                }
                let mut pos = 0usize;
                while pos + rec_size <= valid_len {
                    let rec = &chunk_buf[pos..pos + rec_size];
                    if let Some(parsed) = parse_active_mft_record(rec, record_index) {
                        let owner_id = parsed.base_record.unwrap_or(parsed.record_index);
                        if !parsed.name.is_empty() && parsed.base_record.is_none() {
                            if parsed.is_dir {
                                dirs.insert(
                                    parsed.record_index,
                                    (parsed.parent_record, parsed.name.clone()),
                                );
                            }
                            names_by_record.insert(
                                parsed.record_index,
                                (parsed.parent_record, parsed.name.clone()),
                            );
                        }
                        if !parsed.runs.is_empty() {
                            for (span_idx, &(s_lcn, s_cnt)) in spans.iter().enumerate() {
                                let s_end = s_lcn.saturating_add(s_cnt);
                                if parsed.runs.iter().any(|&(r_lcn, r_cnt)| {
                                    r_lcn < s_end && r_lcn.saturating_add(r_cnt) > s_lcn
                                }) {
                                    hits[span_idx].insert(owner_id);
                                }
                            }
                        }
                    }
                    summary.mft_records_scanned = summary.mft_records_scanned.saturating_add(1);
                    record_index = record_index.saturating_add(1);
                    pos += rec_size;
                }
                in_run = in_run.saturating_add(aligned_want as u64);
                stream_off = stream_off.saturating_add(aligned_want as u64);
            }
        }
        summary.mft_complete = mft_complete && summary.mft_read_errors == 0;

        // 3) Combine $Bitmap status + MFT owners into final fail-closed classifications.
        let mut owners = Vec::with_capacity(spans.len());
        for (idx, bm_res) in bitmap_free.into_iter().enumerate() {
            let mut user_paths = Vec::new();
            let mut sys_names = Vec::new();
            for &rec_id in &hits[idx] {
                if rec_id < 16 {
                    let label = names_by_record
                        .get(&rec_id)
                        .map(|(_, n)| n.clone())
                        .unwrap_or_else(|| format!("$Meta#{rec_id}"));
                    sys_names.push(label);
                } else if let Some((parent, name)) = names_by_record.get(&rec_id) {
                    if name.starts_with('$') {
                        sys_names.push(name.clone());
                    } else {
                        user_paths.push(reconstruct_posix_path(*parent, name, &dirs));
                    }
                } else {
                    user_paths.push(format!("MFT#{rec_id}"));
                }
            }
            user_paths.sort();
            user_paths.dedup();
            sys_names.sort();
            sys_names.dedup();

            let owner = if !sys_names.is_empty() {
                summary.system_metadata_regions += 1;
                ClusterOwner::SystemMetadata { names: sys_names }
            } else if !user_paths.is_empty() {
                summary.user_file_regions += 1;
                ClusterOwner::UserFile { paths: user_paths }
            } else {
                match bm_res {
                    Ok(true) if summary.mft_complete => {
                        summary.unallocated_regions += 1;
                        ClusterOwner::Unallocated
                    }
                    Ok(true) => {
                        summary.unknown_allocated_regions += 1;
                        ClusterOwner::UnknownAllocated {
                            reason: "$Bitmap boş gösteriyor ancak $MFT taraması tam tamamlanamadı (güvenlik gereği atlandı).".into(),
                        }
                    }
                    Ok(false) => {
                        summary.unknown_allocated_regions += 1;
                        ClusterOwner::UnknownAllocated {
                            reason: "$Bitmap üzerinde ayrılmış görünüyor (dizin/sistem veya $MFT dışı küme).".into(),
                        }
                    }
                    Err(e) => {
                        summary.unknown_allocated_regions += 1;
                        ClusterOwner::UnknownAllocated {
                            reason: format!("$Bitmap okunamadı: {e}"),
                        }
                    }
                }
            };
            owners.push(owner);
        }

        (owners, summary)
    }
}

fn reconstruct_posix_path(
    parent_record: u64,
    file_name: &str,
    dirs: &HashMap<u64, (u64, String)>,
) -> String {
    let mut parts = Vec::new();
    let mut cur = parent_record;
    let mut seen = HashSet::new();
    let mut reached_root = cur == 5;
    for _ in 0..16 {
        if cur == 5 {
            reached_root = true;
            break;
        }
        if !seen.insert(cur) {
            break;
        }
        let Some((next_parent, dir_name)) = dirs.get(&cur) else {
            break;
        };
        parts.push(dir_name.clone());
        if *next_parent == cur || *next_parent == 5 {
            reached_root = *next_parent == 5;
            break;
        }
        cur = *next_parent;
    }
    parts.reverse();
    if parts.is_empty() {
        return file_name.to_owned();
    }
    let joined = parts.join("/");
    if reached_root {
        format!("{joined}/{file_name}")
    } else {
        format!(".../{joined}/{file_name}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct MemDisk(Vec<u8>);

    impl ReadAt for MemDisk {
        fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> Result<usize, String> {
            let start = offset as usize;
            if start >= self.0.len() {
                return Ok(0);
            }
            let n = buf.len().min(self.0.len() - start);
            buf[..n].copy_from_slice(&self.0[start..start + n]);
            Ok(n)
        }
    }

    fn encode_run_1b_len_2b_lcn(len: u8, lcn: u16) -> Vec<u8> {
        let mut v = vec![0x21, len];
        v.extend_from_slice(&lcn.to_le_bytes());
        v.push(0x00);
        v
    }

    fn make_mft_record(
        in_use: bool,
        is_dir: bool,
        parent: u64,
        name: &str,
        non_resident_runs: Option<(&[u8], u64)>,
    ) -> Vec<u8> {
        let mut rec = vec![0u8; 1024];
        rec[0..4].copy_from_slice(b"FILE");
        rec[4..6].copy_from_slice(&48u16.to_le_bytes()); // USA offset
        rec[6..8].copy_from_slice(&3u16.to_le_bytes()); // USA count (header + 2 sectors)
        rec[20..22].copy_from_slice(&56u16.to_le_bytes()); // first attribute offset
        let flags = u16::from(in_use) | (u16::from(is_dir) << 1);
        rec[22..24].copy_from_slice(&flags.to_le_bytes());
        // USA sequence number = 0x1234
        rec[48..50].copy_from_slice(&0x1234u16.to_le_bytes());
        rec[510..512].copy_from_slice(&0x1234u16.to_le_bytes());
        rec[1022..1024].copy_from_slice(&0x1234u16.to_le_bytes());

        let mut off = 56usize;
        // 0x30 $FILE_NAME resident attribute
        let name_u16: Vec<u16> = name.encode_utf16().collect();
        let val_len = 66 + name_u16.len() * 2;
        let attr_len = (24 + val_len).div_ceil(8) * 8;
        rec[off..off + 4].copy_from_slice(&0x30u32.to_le_bytes());
        rec[off + 4..off + 8].copy_from_slice(&(attr_len as u32).to_le_bytes());
        rec[off + 8] = 0; // resident
        rec[off + 16..off + 20].copy_from_slice(&(val_len as u32).to_le_bytes());
        rec[off + 20..off + 22].copy_from_slice(&24u16.to_le_bytes());
        let base = off + 24;
        rec[base..base + 8].copy_from_slice(&parent.to_le_bytes());
        rec[base + 64] = name_u16.len() as u8;
        rec[base + 65] = 1; // Win32 namespace
        for (i, w) in name_u16.iter().enumerate() {
            rec[base + 66 + i * 2..base + 68 + i * 2].copy_from_slice(&w.to_le_bytes());
        }
        off += attr_len;

        // 0x80 $DATA non-resident attribute
        if let Some((runs, real_size)) = non_resident_runs {
            let attr_len = (64 + runs.len()).div_ceil(8) * 8;
            rec[off..off + 4].copy_from_slice(&0x80u32.to_le_bytes());
            rec[off + 4..off + 8].copy_from_slice(&(attr_len as u32).to_le_bytes());
            rec[off + 8] = 1; // non-resident
            rec[off + 9] = 0; // unnamed
            rec[off + 32..off + 34].copy_from_slice(&64u16.to_le_bytes());
            rec[off + 48..off + 56].copy_from_slice(&real_size.to_le_bytes());
            rec[off + 64..off + 64 + runs.len()].copy_from_slice(runs);
            off += attr_len;
        }
        rec[off..off + 4].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
        rec
    }

    fn build_synthetic_ntfs_disk() -> MemDisk {
        // 1 MiB partition offset + 256 clusters (1 MiB volume), cluster = 4096 bytes.
        let part_start = 1024 * 1024usize;
        let cluster = 4096usize;
        let total_clusters = 256u64;
        let mut disk = vec![0u8; part_start + (total_clusters as usize) * cluster];

        // Boot sector at part_start
        disk[part_start + 3..part_start + 11].copy_from_slice(b"NTFS    ");
        disk[part_start + 11..part_start + 13].copy_from_slice(&512u16.to_le_bytes());
        disk[part_start + 13] = 8; // 8 * 512 = 4096 byte clusters
        disk[part_start + 40..part_start + 48].copy_from_slice(&(total_clusters * 8).to_le_bytes());
        disk[part_start + 48..part_start + 56].copy_from_slice(&4u64.to_le_bytes()); // $MFT at LCN 4
        disk[part_start + 64] = (-10i8) as u8; // 1024-byte MFT records

        // $MFT sits at LCN 4..12 (8 clusters = 32 KiB = 32 records)
        let mft_base = part_start + 4 * cluster;
        let mft_run = encode_run_1b_len_2b_lcn(8, 4);
        let rec0 = make_mft_record(true, false, 5, "$MFT", Some((&mft_run, 32 * 1024)));
        disk[mft_base..mft_base + 1024].copy_from_slice(&rec0);

        // $Bitmap sits at LCN 20 (1 cluster = 4096 bytes) -> record #6
        let bm_run = encode_run_1b_len_2b_lcn(1, 20);
        let rec6 = make_mft_record(true, false, 5, "$Bitmap", Some((&bm_run, 32)));
        disk[mft_base + 6 * 1024..mft_base + 7 * 1024].copy_from_slice(&rec6);

        // Directory record #20: "Projeler" under root (5)
        let rec20 = make_mft_record(true, true, 5, "Projeler", None);
        disk[mft_base + 20 * 1024..mft_base + 21 * 1024].copy_from_slice(&rec20);

        // Active user file record #21: "Projeler/song.mp3" at LCN 50..54
        let file_run = encode_run_1b_len_2b_lcn(4, 50);
        let rec21 = make_mft_record(
            true,
            false,
            20,
            "song.mp3",
            Some((&file_run, 4 * cluster as u64)),
        );
        disk[mft_base + 21 * 1024..mft_base + 22 * 1024].copy_from_slice(&rec21);

        // Deleted file record #22 at LCN 100..102 (must NOT block Unallocated!)
        let del_run = encode_run_1b_len_2b_lcn(2, 100);
        let rec22 = make_mft_record(
            false,
            false,
            20,
            "deleted.bin",
            Some((&del_run, 2 * cluster as u64)),
        );
        disk[mft_base + 22 * 1024..mft_base + 23 * 1024].copy_from_slice(&rec22);

        // Populate $Bitmap at LCN 20:
        // Mark LCN 0, 4..12 ($MFT), 20 ($Bitmap), 50..54 (song.mp3), and 80 (orphan allocated)
        let bm_off = part_start + 20 * cluster;
        let mark = |d: &mut [u8], lcn: usize| {
            d[bm_off + lcn / 8] |= 1u8 << (lcn % 8);
        };
        mark(&mut disk, 0);
        for c in 4..12 {
            mark(&mut disk, c);
        }
        mark(&mut disk, 20);
        for c in 50..54 {
            mark(&mut disk, c);
        }
        mark(&mut disk, 80); // allocated in $Bitmap with no MFT owner -> UnknownAllocated

        MemDisk(disk)
    }

    #[test]
    fn ntfs_volume_map_classifies_user_system_unallocated_and_unknown_clusters() {
        let mut disk = build_synthetic_ntfs_disk();
        let part_start = 1024 * 1024u64;
        let part_len = 256 * 4096u64;
        let mut map = NtfsVolumeMap::open(&mut disk, part_start, part_len)
            .unwrap()
            .expect("valid NTFS volume");
        assert_eq!(map.boot.cluster_bytes, 4096);
        assert_eq!(map.boot.mft_lcn, 4);
        assert!(map.is_cluster_allocated(&mut disk, 50).unwrap());
        assert!(!map.is_cluster_allocated(&mut disk, 100).unwrap());
        assert!(map.is_cluster_allocated(&mut disk, 80).unwrap());

        let spans = vec![
            (51, 2),  // Projeler/song.mp3
            (6, 1),   // $MFT system metadata
            (100, 2), // unallocated (even though deleted rec #22 pointed here)
            (80, 1),  // allocated in $Bitmap without MFT owner -> UnknownAllocated
        ];
        let cancel = AtomicBool::new(false);
        let (owners, summary) = map.classify_spans(&mut disk, &spans, &cancel);
        assert!(summary.mft_complete);
        assert_eq!(summary.user_file_regions, 1);
        assert_eq!(summary.system_metadata_regions, 1);
        assert_eq!(summary.unallocated_regions, 1);
        assert_eq!(summary.unknown_allocated_regions, 1);

        assert_eq!(
            owners[0],
            ClusterOwner::UserFile {
                paths: vec!["Projeler/song.mp3".into()]
            }
        );
        assert_eq!(
            owners[1],
            ClusterOwner::SystemMetadata {
                names: vec!["$MFT".into()]
            }
        );
        assert!(owners[2].is_provably_unallocated());
        assert!(matches!(owners[3], ClusterOwner::UnknownAllocated { .. }));
    }

    #[test]
    fn non_ntfs_boot_sector_returns_none() {
        let mut disk = MemDisk(vec![0u8; 64 * 1024]);
        let res = NtfsVolumeMap::open(&mut disk, 0, 64 * 1024).unwrap();
        assert!(res.is_none());
    }

    #[test]
    fn extract_primary_data_runs_saturates_huge_run_allocation() {
        let mut runs = Vec::new();
        for lcn_delta in [1u8, 2u8] {
            runs.push(0x18); // 8-byte cluster count + 1-byte LCN delta
            runs.extend_from_slice(&(u64::MAX / 4096).to_le_bytes());
            runs.push(lcn_delta);
        }
        runs.push(0x00);
        let rec = make_mft_record(true, false, 5, "huge.bin", Some((&runs, 0)));
        let (parsed_runs, size) = extract_primary_data_runs(&rec, 4096).unwrap();
        assert_eq!(parsed_runs.len(), 2);
        assert_eq!(size, u64::MAX);
    }

    #[test]
    fn mft_attribute_overflow_bounds_return_cleanly_without_panic() {
        let mut rec = make_mft_record(true, false, 5, "ok.txt", None);
        // Set huge u32::MAX attribute length at offset 56.
        rec[60..64].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(extract_primary_data_runs(&rec, 4096).is_none());
        assert!(parse_active_mft_record(&rec, 10).is_none());

        // Valid attribute length, malformed val_off = u16::MAX in 0x30 attribute.
        let mut rec2 = make_mft_record(true, false, 5, "ok.txt", None);
        rec2[56 + 20..56 + 22].copy_from_slice(&u16::MAX.to_le_bytes());
        assert!(parse_active_mft_record(&rec2, 11).is_none());
    }

    #[test]
    fn load_bitmap_page_reads_fragmented_sub4k_runs() {
        let part_start = 4096usize;
        let cluster = 512usize;
        let total_clusters = 8192u64;
        let mut disk = vec![0u8; part_start + (total_clusters as usize) * cluster];

        disk[part_start + 3..part_start + 11].copy_from_slice(b"NTFS    ");
        disk[part_start + 11..part_start + 13].copy_from_slice(&512u16.to_le_bytes());
        disk[part_start + 13] = 1; // 512-byte clusters
        disk[part_start + 40..part_start + 48].copy_from_slice(&total_clusters.to_le_bytes());
        disk[part_start + 48..part_start + 56].copy_from_slice(&8u64.to_le_bytes()); // $MFT at LCN 8
        disk[part_start + 64] = (-10i8) as u8; // 1024-byte MFT records

        // $MFT uses 64 clusters (32 KiB = 32 records) starting at LCN 8.
        let mft_base = part_start + 8 * cluster;
        let mft_run = encode_run_1b_len_2b_lcn(64, 8);
        let rec0 = make_mft_record(true, false, 5, "$MFT", Some((&mft_run, 32 * 1024)));
        disk[mft_base..mft_base + 1024].copy_from_slice(&rec0);

        // Fragmented $Bitmap: 1 cluster (512B) at LCN 200, then 1 cluster (512B) at LCN 300.
        let mut bm_run = Vec::new();
        bm_run.extend_from_slice(&[0x21, 1]);
        bm_run.extend_from_slice(&200u16.to_le_bytes());
        bm_run.extend_from_slice(&[0x21, 1]);
        bm_run.extend_from_slice(&100u16.to_le_bytes()); // +100 -> LCN 300
        bm_run.push(0x00);
        let rec6 = make_mft_record(true, false, 5, "$Bitmap", Some((&bm_run, 1024)));
        disk[mft_base + 6 * 1024..mft_base + 7 * 1024].copy_from_slice(&rec6);

        // In second fragment (LCN 300 -> bytes 512..1024), mark cluster 5001 (byte 625, bit 1) = 1
        // while keeping cluster 5000 (byte 625, bit 0) = 0.
        let frag2_off = part_start + 300 * cluster;
        disk[frag2_off + (5001 / 8 - 512)] = 1 << (5001 % 8);

        let mut reader = MemDisk(disk);
        let mut map = NtfsVolumeMap::open(&mut reader, part_start as u64, total_clusters * 512)
            .unwrap()
            .unwrap();
        assert!(!map.is_cluster_allocated(&mut reader, 5000).unwrap());
        assert!(map.is_cluster_allocated(&mut reader, 5001).unwrap());
    }

    #[test]
    fn lcn_and_stream_translation_handle_overflow_and_sparse_runs() {
        let boot = NtfsBootInfo {
            part_start_bytes: 1024 * 1024,
            part_len_bytes: 1024 * 1024 * 1024,
            bytes_per_sector: 512,
            cluster_bytes: 4096,
            total_clusters: 262_144,
            mft_lcn: 4,
            mft_record_size: 1024,
        };
        assert_eq!(boot.lcn_to_disk_offset(2), Some(1024 * 1024 + 8192));
        assert_eq!(boot.lcn_to_disk_offset(u64::MAX), None);
        assert_eq!(boot.lcn_to_disk_offset(u64::MAX / 4096), None);

        let runs = [(10i64, 2u64), (-1i64, 3u64), (20i64, 2u64)];
        // Inside first run
        assert_eq!(
            translate_stream_offset(&boot, &runs, 4096),
            Some((1024 * 1024 + 11 * 4096, 4096))
        );
        // Inside sparse hole -> None
        assert_eq!(translate_stream_offset(&boot, &runs, 2 * 4096), None);
        // Inside third run after hole
        assert_eq!(
            translate_stream_offset(&boot, &runs, 5 * 4096 + 512),
            Some((1024 * 1024 + 20 * 4096 + 512, 2 * 4096 - 512))
        );
        // Past stream end or overflowing run bytes
        assert_eq!(translate_stream_offset(&boot, &runs, 100 * 4096), None);
        assert_eq!(translate_stream_offset(&boot, &[(1, u64::MAX)], 0), None);
    }

    #[test]
    fn ntfs_boot_info_parse_validates_all_geometry_bounds() {
        let s = [0u8; 512];
        assert!(NtfsBootInfo::parse(&s[..60], 0, 0).is_none());
        assert!(NtfsBootInfo::parse(&s, 0, 0).is_none());

        let base_sector = || {
            let mut b = [0u8; 512];
            b[3..11].copy_from_slice(b"NTFS    ");
            b[11..13].copy_from_slice(&512u16.to_le_bytes());
            b[13] = 8; // 4096B cluster
            b[40..48].copy_from_slice(&1024u64.to_le_bytes()); // 128 clusters
            b[48..56].copy_from_slice(&4u64.to_le_bytes());
            b[64] = (-10i8) as u8; // 1024B MFT record
            b
        };

        let ok = NtfsBootInfo::parse(&base_sector(), 4096, 524_288).unwrap();
        assert_eq!(ok.bytes_per_sector, 512);
        assert_eq!(ok.cluster_bytes, 4096);
        assert_eq!(ok.mft_record_size, 1024);

        let mut pos_rec = base_sector();
        pos_rec[64] = 1;
        assert_eq!(
            NtfsBootInfo::parse(&pos_rec, 0, 0).unwrap().mft_record_size,
            4096
        );
        pos_rec[64] = (-12i8) as u8;
        assert_eq!(
            NtfsBootInfo::parse(&pos_rec, 0, 0).unwrap().mft_record_size,
            4096
        );

        let mut big_spc = base_sector();
        big_spc[13] = 247; // 2^(256-247) = 512 sectors * 512 = 256 KiB cluster
        big_spc[40..48].copy_from_slice(&(512u64 * 32).to_le_bytes());
        assert_eq!(
            NtfsBootInfo::parse(&big_spc, 0, 0).unwrap().cluster_bytes,
            256 * 1024
        );

        let mut bad_bps = base_sector();
        bad_bps[11..13].copy_from_slice(&1000u16.to_le_bytes());
        assert!(NtfsBootInfo::parse(&bad_bps, 0, 0).is_none());

        let mut bad_spc0 = base_sector();
        bad_spc0[13] = 0;
        assert!(NtfsBootInfo::parse(&bad_spc0, 0, 0).is_none());

        let mut bad_spc_nonpow2 = base_sector();
        bad_spc_nonpow2[13] = 3;
        assert!(NtfsBootInfo::parse(&bad_spc_nonpow2, 0, 0).is_none());

        let mut bad_spc_shift = base_sector();
        bad_spc_shift[13] = 200;
        assert!(NtfsBootInfo::parse(&bad_spc_shift, 0, 0).is_none());

        let mut too_few_clusters = base_sector();
        too_few_clusters[40..48].copy_from_slice(&64u64.to_le_bytes());
        assert!(NtfsBootInfo::parse(&too_few_clusters, 0, 0).is_none());

        let mut bad_mft_lcn = base_sector();
        bad_mft_lcn[48..56].copy_from_slice(&128u64.to_le_bytes());
        assert!(NtfsBootInfo::parse(&bad_mft_lcn, 0, 0).is_none());

        let mut bad_rec0 = base_sector();
        bad_rec0[64] = 0;
        assert!(NtfsBootInfo::parse(&bad_rec0, 0, 0).is_none());

        let mut bad_rec_shift = base_sector();
        bad_rec_shift[64] = (-17i8) as u8;
        assert!(NtfsBootInfo::parse(&bad_rec_shift, 0, 0).is_none());
    }

    #[test]
    fn apply_usa_fixup_and_utf16_decode_handle_valid_and_malformed_inputs() {
        assert!(apply_usa_fixup(&[0u8; 511]).is_none());
        let bad_sig = [0u8; 1024];
        assert!(apply_usa_fixup(&bad_sig).is_none());

        let mut rec = vec![0u8; 1024];
        rec[0..4].copy_from_slice(b"FILE");
        rec[4..6].copy_from_slice(&48u16.to_le_bytes());
        rec[6..8].copy_from_slice(&3u16.to_le_bytes());
        rec[48..50].copy_from_slice(&0xAA55u16.to_le_bytes()); // USN
        rec[50..52].copy_from_slice(&0x1122u16.to_le_bytes()); // sector 1 orig bytes
        rec[52..54].copy_from_slice(&0x3344u16.to_le_bytes()); // sector 2 orig bytes
        rec[510..512].copy_from_slice(&0xAA55u16.to_le_bytes()); // matches USN
        rec[1022..1024].copy_from_slice(&0x9999u16.to_le_bytes()); // mismatch -> keep as-is

        let fixed = apply_usa_fixup(&rec).unwrap();
        assert_eq!(&fixed[510..512], &0x1122u16.to_le_bytes());
        assert_eq!(&fixed[1022..1024], &0x9999u16.to_le_bytes());

        assert_eq!(decode_utf16le_slice(b"a\0b\0\0\0"), "ab");
        // Trailing odd byte is safely ignored by as_chunks::<2>().
        assert_eq!(decode_utf16le_slice(b"X\0\xFF"), "X");
    }

    #[test]
    fn reconstruct_posix_path_handles_root_nesting_orphans_and_cycles() {
        let mut dirs = HashMap::new();
        dirs.insert(20, (5, "Users".to_string()));
        dirs.insert(21, (20, "omer".to_string()));
        dirs.insert(30, (99, "orphan_sub".to_string())); // parent 99 missing
        dirs.insert(40, (40, "self_loop".to_string()));
        dirs.insert(50, (51, "cycle_a".to_string()));
        dirs.insert(51, (50, "cycle_b".to_string()));

        assert_eq!(reconstruct_posix_path(5, "root.bin", &dirs), "root.bin");
        assert_eq!(
            reconstruct_posix_path(21, "notes.txt", &dirs),
            "Users/omer/notes.txt"
        );
        assert_eq!(
            reconstruct_posix_path(30, "lost.dat", &dirs),
            ".../orphan_sub/lost.dat"
        );
        assert_eq!(
            reconstruct_posix_path(40, "x.bin", &dirs),
            ".../self_loop/x.bin"
        );
        assert_eq!(
            reconstruct_posix_path(50, "y.bin", &dirs),
            ".../cycle_b/cycle_a/y.bin"
        );
    }
}
