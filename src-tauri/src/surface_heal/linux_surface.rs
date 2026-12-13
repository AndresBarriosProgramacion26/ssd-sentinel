use super::ntfs_map::{ClusterOwner, NtfsMapSummary, NtfsVolumeMap, ReadAt};
use super::*;
use crate::linux_priv::{self, HelperOp};
use std::alloc::{alloc_zeroed, dealloc, Layout};
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::os::unix::io::AsRawFd;

/// Stop probing individual 4K sectors inside a 1 MiB chunk after this many consecutive hard
/// read errors, total hard errors, or seconds spent on one chunk (protects failing HDD heads
/// against both contiguous dead zones and striped/intermittent bad tracks).
const CONSECUTIVE_4K_ERROR_LIMIT: u32 = 8;
const TOTAL_CHUNK_ERROR_LIMIT: u32 = 16;
const MAX_CHUNK_PROBE_SECS: u64 = 20;
const SUB_PROBE_BYTES: u64 = 64 * 1024;
/// Abort raw sector remap immediately after this many consecutive hard write failures
/// (detects ATA Device Fault / ABRT, dead write heads, or exhausted spare pools in seconds).
const CONSECUTIVE_WRITE_FAIL_LIMIT: u32 = 8;

struct LinuxAlignedBuf {
    ptr: *mut u8,
    layout: Layout,
}

impl LinuxAlignedBuf {
    fn alloc(bytes: usize) -> Result<Self, String> {
        let size = bytes.max(4096).div_ceil(4096) * 4096;
        let layout = Layout::from_size_align(size, 4096).map_err(|e| e.to_string())?;
        let ptr = unsafe { alloc_zeroed(layout) };
        if ptr.is_null() {
            return Err("4K hizalı LBA arabelleği ayrılamadı.".into());
        }
        Ok(Self { ptr, layout })
    }

    fn as_mut_slice(&mut self) -> &mut [u8] {
        unsafe { std::slice::from_raw_parts_mut(self.ptr, self.layout.size()) }
    }
}

impl Drop for LinuxAlignedBuf {
    fn drop(&mut self) {
        unsafe { dealloc(self.ptr, self.layout) };
    }
}

enum RawDevReader {
    Direct(File, LinuxAlignedBuf),
    Helper(String),
}

fn to_off64(offset: u64) -> Result<libc::off64_t, String> {
    libc::off64_t::try_from(offset)
        .map_err(|_| format!("Invalid LBA offset {offset}: exceeds off64_t range"))
}

impl RawDevReader {
    fn open(device: &str, chunk_size: usize) -> Result<Self, String> {
        if linux_priv::has_direct_device_access(device) {
            let file = OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_DIRECT)
                .open(device)
                .or_else(|_| OpenOptions::new().read(true).open(device))
                .map_err(|e| format!("{device} açılamadı: {e}"))?;
            linux_priv::ensure_fd_is_block_device(&file, device)?;
            let buf = LinuxAlignedBuf::alloc(chunk_size)?;
            Ok(Self::Direct(file, buf))
        } else if linux_priv::is_helper_active() {
            Ok(Self::Helper(device.to_owned()))
        } else {
            Err(format!(
                "{device} ham okuma için Polkit yetkisi veya disk grubu erişimi gereklidir."
            ))
        }
    }

    fn device_bytes(&self, device: &str) -> Result<u64, String> {
        match self {
            Self::Direct(..) => linux_priv::query_block_device_size(device),
            Self::Helper(dev) => {
                let res = linux_priv::call(HelperOp::RawDeviceSize {
                    device: dev.clone(),
                })?;
                res["bytes"]
                    .as_u64()
                    .ok_or_else(|| "Disk boyutu okunamadı.".into())
            }
        }
    }

    fn read_timed(&mut self, offset: u64, len: usize) -> Result<f64, String> {
        match self {
            Self::Direct(file, buf) => {
                let raw_off = to_off64(offset)?;
                let slice = &mut buf.as_mut_slice()[..len];
                let t0 = Instant::now();
                let n = loop {
                    let rc = unsafe {
                        libc::pread64(
                            file.as_raw_fd(),
                            slice.as_mut_ptr().cast::<libc::c_void>(),
                            len,
                            raw_off,
                        )
                    };
                    if rc < 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR)
                    {
                        continue;
                    }
                    break rc;
                };
                let ms = t0.elapsed().as_secs_f64() * 1000.0;
                if n < 0 {
                    Err(format!(
                        "Ham okuma hatası: {}",
                        std::io::Error::last_os_error()
                    ))
                } else if (n as usize) < len {
                    Err("Eksik LBA sektör okuması.".into())
                } else {
                    Ok(ms)
                }
            }
            Self::Helper(dev) => {
                let res = linux_priv::call(HelperOp::RawDeviceRead {
                    device: dev.clone(),
                    offset,
                    len,
                    direct: true,
                    include_data: false,
                })?;
                let read = res["bytes_read"].as_u64().unwrap_or(0) as usize;
                if read < len {
                    return Err("Eksik LBA sektör okuması.".into());
                }
                Ok(res["latency_ms"].as_f64().unwrap_or(0.0))
            }
        }
    }
}

impl ReadAt for RawDevReader {
    fn read_at(&mut self, offset: u64, out: &mut [u8]) -> Result<usize, String> {
        if out.is_empty() {
            return Ok(0);
        }
        match self {
            Self::Direct(file, buf) => {
                let cap = buf.layout.size();
                let mut done = 0usize;
                while done < out.len() {
                    let want = (out.len() - done).min(cap);
                    let aligned_want = want.div_ceil(4096) * 4096;
                    let req = aligned_want.min(cap);
                    let cur_off = offset
                        .checked_add(done as u64)
                        .ok_or_else(|| "Read offset overflow.".to_string())?;
                    let raw_off = to_off64(cur_off)?;
                    let slice = &mut buf.as_mut_slice()[..req];
                    let rc = unsafe {
                        libc::pread64(
                            file.as_raw_fd(),
                            slice.as_mut_ptr().cast::<libc::c_void>(),
                            req,
                            raw_off,
                        )
                    };
                    if rc < 0 {
                        let err = std::io::Error::last_os_error();
                        if err.raw_os_error() == Some(libc::EINTR) {
                            continue;
                        }
                        return Err(format!("Ham okuma hatası: {err}"));
                    }
                    let got = (rc as usize).min(want);
                    if got == 0 {
                        break;
                    }
                    out[done..done + got].copy_from_slice(&slice[..got]);
                    done += got;
                    if (rc as usize) < req {
                        break;
                    }
                }
                Ok(done)
            }
            Self::Helper(dev) => {
                const MAX_RPC_CHUNK: usize = 1024 * 1024;
                let mut done = 0usize;
                while done < out.len() {
                    let want = (out.len() - done).min(MAX_RPC_CHUNK);
                    let res = linux_priv::call(HelperOp::RawDeviceRead {
                        device: dev.clone(),
                        offset: offset + done as u64,
                        len: want,
                        direct: true,
                        include_data: true,
                    })?;
                    let hex = res["data_hex"]
                        .as_str()
                        .ok_or_else(|| "Yardımcı ham veri döndürmedi.".to_string())?;
                    let bytes = linux_priv::decode_hex(hex)?;
                    let got = bytes.len().min(want);
                    if got == 0 {
                        break;
                    }
                    out[done..done + got].copy_from_slice(&bytes[..got]);
                    done += got;
                    if got < want {
                        break;
                    }
                }
                Ok(done)
            }
        }
    }
}

/// `(byte_offset, byte_len, latency_if_slow, error_if_unreadable)`
type ProbeHit = (u64, u64, Option<f64>, Option<String>);
type ProbeChunkResult = (Vec<ProbeHit>, u64);

fn probe_chunk_4k(
    core: &Core,
    reader: &mut RawDevReader,
    chunk_off: u64,
    chunk_len: u64,
) -> ProbeChunkResult {
    let mut hits = Vec::new();
    let mut probed = 0u64;
    let mut total_errors = 0u32;
    let probe_start = Instant::now();
    let end = chunk_off.saturating_add(chunk_len);
    let mut sub_off = chunk_off;

    // 2-level adaptive subdivision (64 KiB -> 4 KiB) with consecutive, total-error, and
    // wall-clock budgets so striped bad tracks never stall a scan for minutes per MiB.
    while sub_off < end {
        if cancelled(core).is_err() {
            break;
        }
        let sub_len = (end - sub_off).min(SUB_PROBE_BYTES);
        let sub_end = sub_off + sub_len;
        if total_errors >= TOTAL_CHUNK_ERROR_LIMIT
            || probe_start.elapsed() >= Duration::from_secs(MAX_CHUNK_PROBE_SECS)
        {
            let rest = end.saturating_sub(sub_off);
            if rest > 0 {
                hits.push((
                    sub_off,
                    rest,
                    None,
                    Some(format!(
                        "Ardışık okuma hatası; kalan {} KiB okunamaz kabul edildi",
                        rest.div_ceil(1024)
                    )),
                ));
            }
            break;
        }
        // Coarse 64 KiB check skips healthy 16x4K regions in a single read.
        if sub_len > 4096 {
            probed += 1;
            if let Ok(ms) = reader.read_timed(sub_off, sub_len as usize) {
                if ms <= SLOW_LBA_MS {
                    sub_off = sub_end;
                    continue;
                }
            }
        }
        // Subdivide this failing/slow 64 KiB block into exact 4 KiB sectors.
        let mut consecutive_errors = 0u32;
        let mut pos = sub_off;
        while pos < sub_end {
            if cancelled(core).is_err() {
                break;
            }
            let len = (sub_end - pos).min(4096) as usize;
            probed += 1;
            match reader.read_timed(pos, len) {
                Ok(ms) => {
                    consecutive_errors = 0;
                    if ms > SLOW_LBA_MS {
                        hits.push((pos, len as u64, Some(ms), None));
                    }
                }
                Err(e) => {
                    consecutive_errors += 1;
                    total_errors += 1;
                    hits.push((pos, len as u64, None, Some(e)));
                    if consecutive_errors >= CONSECUTIVE_4K_ERROR_LIMIT
                        || total_errors >= TOTAL_CHUNK_ERROR_LIMIT
                        || probe_start.elapsed() >= Duration::from_secs(MAX_CHUNK_PROBE_SECS)
                    {
                        let rest_start = pos.saturating_add(len as u64);
                        let rest_sub = sub_end.saturating_sub(rest_start);
                        if rest_sub > 0 {
                            hits.push((
                                rest_start,
                                rest_sub,
                                None,
                                Some(format!(
                                    "Ardışık okuma hatası; kalan {} KiB okunamaz kabul edildi",
                                    rest_sub.div_ceil(1024)
                                )),
                            ));
                        }
                        break;
                    }
                }
            }
            pos += 4096;
        }
        sub_off = sub_end;
    }
    (hits, probed)
}

fn map_bad_offsets_to_files_fiemap(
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

fn merge_adjacent_lcns(mut lcns: Vec<u64>) -> Vec<(u64, u64)> {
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
fn map_bad_offsets_ntfs(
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

fn fmt_scan_amount(bytes: u64) -> String {
    if bytes < 1_000_000_000 {
        format!("{:.1} MB", bytes as f64 / 1e6)
    } else {
        format!("{:.1} GB", bytes as f64 / 1e9)
    }
}

fn parse_ext_superblock_block_size(sb: &[u8]) -> Option<u32> {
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
fn detect_ext_block_size(reader: &mut RawDevReader, part_start: u64) -> Option<u32> {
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

fn scan_progress_pct(done_bytes: u64, total_scan_bytes: u64) -> u64 {
    let total = u128::from(total_scan_bytes.max(1));
    (u128::from(done_bytes).saturating_mul(100) / total).min(99) as u64
}

fn compute_zone_bounds(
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

pub fn run_physical_scan(
    core: &Core,
    request: &JobRequest,
    disk: &Disk,
    root: &Path,
) -> Result<(), String> {
    const CHUNK: u64 = 1024 * 1024;
    const MAX_ERROR_CHUNKS: u64 = 2000;
    let mapped = platform::verify_disk_mapping(
        &core.disks()?,
        disk,
        &platform::inventory(&core.job_cancel)?,
    )?;
    let dev_path = mapped.device.clone();
    let mut reader = RawDevReader::open(&dev_path, CHUNK as usize)?;
    let disk_bytes = reader.device_bytes(&dev_path)?;
    let sector = mapped.logical_block_size.unwrap_or(512).clamp(512, 4096);
    // Zone and chunk boundaries stay 4 KiB aligned so O_DIRECT reads and the 4 KiB
    // sub-probes never straddle a physical sector on 512e drives. LBAs in options and
    // reports stay in 512-byte units.
    let align = sector.max(4096);
    let baseline = SmartSnapshot::from_disk(&mapped);
    let is_hdd = mapped.kind == "HDD";

    let opt_start_lba = request.options.get("start_lba").and_then(Value::as_u64);
    let opt_end_lba = request.options.get("end_lba").and_then(Value::as_u64);
    let is_range_scan = opt_start_lba.is_some() || opt_end_lba.is_some();

    let range_start = opt_start_lba
        .map(|l| l.saturating_mul(512).min(disk_bytes) / align * align)
        .unwrap_or(0);
    let range_end = opt_end_lba
        .map(|l| {
            l.saturating_mul(512)
                .div_ceil(align)
                .saturating_mul(align)
                .min(disk_bytes / align * align)
        })
        .unwrap_or(disk_bytes / align * align);
    if range_end <= range_start {
        return Err(
            "Geçersiz LBA tarama aralığı (end_lba > start_lba ve disk sınırları içinde olmalıdır)."
                .into(),
        );
    }
    let total_scan_bytes = range_end - range_start;
    let total_zones = if is_range_scan {
        ((total_scan_bytes / CHUNK) as usize).clamp(1, BLOCKS)
    } else {
        BLOCKS
    };

    let want_resume = !is_range_scan && request.options.get("resume") == Some(&json!(true));
    let resumed = if want_resume {
        lock(&core.store)
            .get_surface_checkpoint(&mapped.id)
            .ok()
            .flatten()
            .and_then(|v| serde_json::from_value::<SurfaceCheckpoint>(v).ok())
            .filter(|cp| {
                cp.disk_id == mapped.id
                    && cp.disk_bytes == disk_bytes
                    && cp.total_zones == BLOCKS
                    && cp.next_zone > 0
                    && cp.next_zone < BLOCKS
                    && cp.zones.len() == cp.next_zone
            })
    } else {
        None
    };

    let mut start_zone = 0usize;
    let mut lat_base = surface_triage::LatencyBaseline::new();
    let mut targets: Vec<Target> = Vec::new();
    let mut zones = Vec::with_capacity(total_zones);
    let mut bad_byte_offsets = Vec::new();
    let mut bad_lbas = Vec::new();
    let mut micro_probed_sectors = 0u64;
    let mut thermal_pauses = 0u64;
    let mut slow_chunks_total = 0u64;
    let mut transient_slow = 0u64;
    let mut error_chunks = 0u64;
    let mut unreadable_bytes = 0u64;
    let mut done_bytes = 0u64;
    let mut prior_elapsed = 0.0f64;

    lock(&core.job)["total"] = json!(total_zones);
    if let Some(cp) = resumed {
        start_zone = cp.next_zone;
        lat_base = cp.lat_base;
        targets = cp.targets;
        zones = cp
            .zones
            .iter()
            .map(|z| ZbrZonePoint {
                index: z.index,
                mb_s: z.mb_s,
                status: zone_status_str(&z.status),
            })
            .collect();
        bad_byte_offsets = cp.bad_byte_offsets;
        bad_lbas = cp.bad_lbas;
        micro_probed_sectors = cp.micro_probed_sectors;
        thermal_pauses = cp.thermal_pauses;
        slow_chunks_total = cp.slow_chunks_total;
        transient_slow = cp.transient_slow;
        error_chunks = cp.error_chunks;
        unreadable_bytes = cp.unreadable_bytes;
        done_bytes = cp.done_bytes;
        prior_elapsed = cp.elapsed_seconds.max(0.0);

        let latencies: Vec<f64> = cp
            .blocks
            .iter()
            .filter_map(|b| b["latency_ms"].as_f64())
            .collect();
        let mut job = lock(&core.job);
        job["read_bytes"] = json!(done_bytes);
        job["completed"] = json!(start_zone);
        job["progress"] = json!(scan_progress_pct(done_bytes, total_scan_bytes));
        job["summary"] = json!({
            "tested_blocks": cp.blocks.len(),
            "bad_blocks": cp.blocks.iter().filter(|b| b["status"] == "bad").count(),
            "warning_blocks": cp.blocks.iter().filter(|b| b["status"] == "warning").count(),
            "avg_latency_ms": if latencies.is_empty() { None } else { Some(latencies.iter().sum::<f64>() / latencies.len() as f64) },
            "max_latency_ms": latencies.iter().copied().reduce(f64::max)
        });
        job["blocks"] = json!(cp.blocks);
    }
    let resumed_bytes = done_bytes;
    let scan_start = Instant::now();
    let mut last_phase = Instant::now() - Duration::from_secs(5);
    let mut last_smart = Instant::now();

    struct ZoneBoundary {
        next_zone: usize,
        done_bytes: u64,
        targets_len: usize,
        bad_offsets_len: usize,
        bad_lbas_len: usize,
        slow_chunks_total: u64,
        transient_slow: u64,
        error_chunks: u64,
        unreadable_bytes: u64,
        micro_probed_sectors: u64,
        thermal_pauses: u64,
        lat_base: surface_triage::LatencyBaseline,
    }

    let persist_checkpoint = |b: &ZoneBoundary,
                              zones: &[ZbrZonePoint],
                              targets: &[Target],
                              bad_lbas: &[Value],
                              bad_byte_offsets: &[u64]| {
        if is_range_scan || b.next_zone == 0 || b.next_zone >= BLOCKS {
            return;
        }
        let blocks: Vec<Value> = lock(&core.job)["blocks"]
            .as_array()
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .take(b.next_zone)
            .collect();
        let cp = SurfaceCheckpoint {
            disk_id: mapped.id.clone(),
            disk_bytes,
            letter: request.letter.clone(),
            next_zone: b.next_zone,
            total_zones: BLOCKS,
            done_bytes: b.done_bytes,
            elapsed_seconds: prior_elapsed + scan_start.elapsed().as_secs_f64(),
            zones: zones
                .iter()
                .take(b.next_zone)
                .map(SavedZonePoint::from)
                .collect(),
            blocks,
            targets: targets[..b.targets_len.min(targets.len())].to_vec(),
            bad_lbas: bad_lbas[..b.bad_lbas_len.min(bad_lbas.len())].to_vec(),
            bad_byte_offsets: bad_byte_offsets[..b.bad_offsets_len.min(bad_byte_offsets.len())]
                .to_vec(),
            slow_chunks_total: b.slow_chunks_total,
            transient_slow: b.transient_slow,
            error_chunks: b.error_chunks,
            unreadable_bytes: b.unreadable_bytes,
            micro_probed_sectors: b.micro_probed_sectors,
            thermal_pauses: b.thermal_pauses,
            lat_base: b.lat_base.clone(),
            updated_at: String::new(),
        };
        if let Ok(val) = serde_json::to_value(&cp) {
            let _ = lock(&core.store).save_surface_checkpoint(&mapped.id, &val);
        }
    };

    for i in start_zone..total_zones {
        let boundary = ZoneBoundary {
            next_zone: i,
            done_bytes,
            targets_len: targets.len(),
            bad_offsets_len: bad_byte_offsets.len(),
            bad_lbas_len: bad_lbas.len(),
            slow_chunks_total,
            transient_slow,
            error_chunks,
            unreadable_bytes,
            micro_probed_sectors,
            thermal_pauses,
            lat_base: lat_base.clone(),
        };
        let (zone_start, zone_end) =
            compute_zone_bounds(range_start, total_scan_bytes, total_zones, i, align);
        let mut off = zone_start;
        let mut zone_read = 0u64;
        let mut zone_ms_total = 0.0f64;
        let mut worst_ms = 0.0f64;
        let mut zone_errors = 0u64;
        let mut zone_slow = 0u64;
        let mut first_error: Option<String> = None;

        while off < zone_end {
            if let Err(e) = cancelled(core) {
                persist_checkpoint(&boundary, &zones, &targets, &bad_lbas, &bad_byte_offsets);
                return Err(e);
            }
            if last_smart.elapsed() >= Duration::from_secs(60) {
                if let Err(e) =
                    check_thermal_and_cascade(core, &mapped, &baseline, 0, &mut thermal_pauses)
                {
                    if e == process::CANCELLED {
                        persist_checkpoint(
                            &boundary,
                            &zones,
                            &targets,
                            &bad_lbas,
                            &bad_byte_offsets,
                        );
                    }
                    return Err(e);
                }
                last_smart = Instant::now();
            }
            let len = (zone_end - off).min(CHUNK) / align * align;
            if len == 0 {
                break;
            }
            let slow_ms = surface_triage::slow_threshold_ms(&lat_base, is_hdd);
            let mut res = reader.read_timed(off, len as usize);
            let mut ms = res.as_ref().copied().unwrap_or(0.0);
            if res.is_ok() && ms > slow_ms {
                let retry = reader.read_timed(off, len as usize);
                let ms2 = retry.as_ref().copied().unwrap_or(ms);
                if retry.is_ok() && ms2 <= slow_ms {
                    transient_slow += 1;
                    ms = ms2;
                } else {
                    res = retry;
                    ms = ms.max(ms2);
                }
            }
            let failed = res.is_err();
            if !failed && ms <= slow_ms {
                lat_base.push(ms);
            }
            if failed || ms > slow_ms {
                if failed {
                    zone_errors += 1;
                    error_chunks += 1;
                    if first_error.is_none() {
                        first_error = res.as_ref().err().cloned();
                    }
                } else {
                    zone_slow += 1;
                    slow_chunks_total += 1;
                }
                let (hits, probed) = if !failed && !is_hdd {
                    (Vec::new(), 0)
                } else {
                    probe_chunk_4k(core, &mut reader, off, len)
                };
                micro_probed_sectors += probed;
                if hits.is_empty() && targets.len() < surface_triage::MAX_TARGETS {
                    targets.push(Target {
                        offset: off,
                        len,
                        kind: if failed {
                            TargetKind::Unreadable
                        } else {
                            TargetKind::SlowArea
                        },
                        latency_ms: (!failed).then_some(ms),
                    });
                }
                for (pos, hit_len, lat, err) in hits {
                    if err.is_some() {
                        unreadable_bytes += hit_len;
                    }
                    if targets.len() < surface_triage::MAX_TARGETS {
                        targets.push(Target {
                            offset: pos,
                            len: hit_len,
                            kind: if err.is_some() {
                                TargetKind::Unreadable
                            } else {
                                TargetKind::WeakSector
                            },
                            latency_ms: lat,
                        });
                    }
                    if bad_byte_offsets.len() < 4096 {
                        bad_byte_offsets.push(pos);
                    }
                    if bad_lbas.len() < 64 {
                        bad_lbas.push(json!({
                            "lba": pos / 512,
                            "offset_bytes": pos,
                            "bytes": hit_len,
                            "latency_ms": lat,
                            "error": err
                        }));
                    }
                }
                if error_chunks >= MAX_ERROR_CHUNKS {
                    return Err(format!(
                        "{error_chunks} bölgede okuma hatası bulundu; diski korumak için tarama durduruldu. Verilerinizi hemen başka bir diske yedekleyin."
                    ));
                }
            }
            if !failed {
                zone_read += len;
                zone_ms_total += ms;
            }
            worst_ms = worst_ms.max(ms);
            off += len;
            done_bytes += len;

            if last_phase.elapsed() >= Duration::from_secs(1) {
                last_phase = Instant::now();
                let session_done = done_bytes.saturating_sub(resumed_bytes);
                let secs = scan_start.elapsed().as_secs_f64().max(0.001);
                let mb_s = session_done as f64 / 1e6 / secs;
                let remaining = if mb_s > 0.0 {
                    (total_scan_bytes.saturating_sub(done_bytes)) as f64 / 1e6 / mb_s
                } else {
                    0.0
                };
                let title_tr = if is_range_scan {
                    "Aralıklı yüzey taraması"
                } else {
                    "Tam yüzey taraması"
                };
                let title_en = if is_range_scan {
                    "Ranged surface scan"
                } else {
                    "Full surface scan"
                };
                phase_bi(
                    core,
                    &format!(
                        "{title_tr} · Bölge {}/{total_zones} · {} / {} · {:.0} MB/sn · kalan {}",
                        i + 1,
                        fmt_scan_amount(done_bytes),
                        fmt_scan_amount(total_scan_bytes),
                        mb_s,
                        fmt_eta(remaining)
                    ),
                    &format!(
                        "{title_en} · Zone {}/{total_zones} · {} / {} · {:.0} MB/s · remaining {}",
                        i + 1,
                        fmt_scan_amount(done_bytes),
                        fmt_scan_amount(total_scan_bytes),
                        mb_s,
                        fmt_eta_lang(remaining, true)
                    ),
                );
                let mut job = lock(&core.job);
                job["progress"] = json!(scan_progress_pct(done_bytes, total_scan_bytes));
            }
        }

        // A cancel during the 4 KiB sub-probe ends the inner loop early; never record
        // that half-read zone as measured.
        if let Err(e) = cancelled(core) {
            persist_checkpoint(&boundary, &zones, &targets, &bad_lbas, &bad_byte_offsets);
            return Err(e);
        }

        let zone_mb_s = if zone_ms_total > 0.0 {
            Some((zone_read as f64 / 1e6) / (zone_ms_total / 1000.0))
        } else {
            None
        };
        let st = if zone_errors > 0 {
            "bad"
        } else {
            classify(worst_ms)
        };
        zones.push(ZbrZonePoint {
            index: i,
            mb_s: zone_mb_s,
            status: st,
        });
        add_block(
            core,
            json!({
                "index": i,
                "status": st,
                "latency_ms": worst_ms,
                "mb_s": zone_mb_s,
                "offset_bytes": zone_start,
                "bytes": zone_end - zone_start,
                "file": format!("{dev_path} · LBA {}–{}", zone_start / 512, zone_end / 512),
                "error": first_error.map(|e| format!("{zone_errors} okunamayan parça · {e}")).or_else(|| (zone_slow > 0).then(|| format!("{zone_slow} yavaş parça (>{SLOW_LBA_MS:.0} ms)"))),
                "slow_chunks": zone_slow,
                "error_chunks": zone_errors
            }),
            zone_end - zone_start,
            0,
        );
        let completed_zones = i + 1;
        if !is_range_scan && completed_zones.is_multiple_of(5) && completed_zones < BLOCKS {
            let done_boundary = ZoneBoundary {
                next_zone: completed_zones,
                done_bytes,
                targets_len: targets.len(),
                bad_offsets_len: bad_byte_offsets.len(),
                bad_lbas_len: bad_lbas.len(),
                slow_chunks_total,
                transient_slow,
                error_chunks,
                unreadable_bytes,
                micro_probed_sectors,
                thermal_pauses,
                lat_base: lat_base.clone(),
            };
            persist_checkpoint(
                &done_boundary,
                &zones,
                &targets,
                &bad_lbas,
                &bad_byte_offsets,
            );
        }
    }

    let zbr_profile = compute_zbr_profile(&zones);
    let vol_opt = mapped
        .volumes
        .iter()
        .find(|v| v["letter"] == request.letter);
    let mut mapped_files = Vec::new();
    let mut ntfs_summary: Option<NtfsMapSummary> = None;

    if !bad_byte_offsets.is_empty() {
        phase_bi(
            core,
            "Bozuk LBA'lar dosya sistemi ($MFT / FIEMAP) ile eşleniyor",
            "Mapping bad LBAs to files ($MFT / FIEMAP)",
        );
        if let Some(vol) = vol_opt {
            let vol_dev = vol["device"].as_str().unwrap_or("");
            let vol_fs = vol["filesystem"]
                .as_str()
                .unwrap_or("")
                .to_ascii_uppercase();
            if let Some((v_off, v_len)) = crate::platform_linux::volume_disk_span(vol_dev) {
                let is_ntfs = matches!(vol_fs.as_str(), "NTFS" | "NTFS3" | "FUSEBLK");
                if !is_ntfs {
                    mapped_files = map_bad_offsets_to_files_fiemap(
                        core,
                        root,
                        v_off,
                        v_len,
                        &bad_byte_offsets,
                    );
                }
                if is_ntfs || mapped_files.is_empty() {
                    let (ntfs_files, summary) =
                        map_bad_offsets_ntfs(core, &mut reader, v_off, v_len, &bad_byte_offsets);
                    if !ntfs_files.is_empty() {
                        mapped_files = ntfs_files;
                    }
                    ntfs_summary = summary;
                }
            }
        } else {
            // Unmounted raw physical disk target: inspect all partitions on the disk for NTFS.
            for (_pdev, p_start, p_len) in crate::platform_linux::disk_partition_spans(&dev_path) {
                let (ntfs_files, summary) =
                    map_bad_offsets_ntfs(core, &mut reader, p_start, p_len, &bad_byte_offsets);
                if !ntfs_files.is_empty() {
                    mapped_files.extend(ntfs_files);
                }
                if summary.is_some() && ntfs_summary.is_none() {
                    ntfs_summary = summary;
                }
            }
        }
    }

    let smart_after = poll_smart_snapshot(core, &mapped).unwrap_or_else(|_| baseline.clone());
    let elapsed = prior_elapsed + scan_start.elapsed().as_secs_f64();
    let diagnosis = surface_triage::diagnose(
        &targets,
        is_hdd,
        smart_after.pending_197,
        zbr_profile["tail_degraded"].as_bool().unwrap_or(false),
    );
    {
        let mut job = lock(&core.job);
        if !mapped_files.is_empty() {
            job["damaged_files"] = json!(mapped_files);
        }
        job["progress"] = json!(100);
        job["repair_summary"] = json!({
            "mode": "physical_scan",
            "full_surface": !is_range_scan,
            "range_scan": is_range_scan,
            "scan_start_lba": range_start / 512,
            "scan_end_lba": range_end / 512,
            "resumed_from_zone": (start_zone > 0).then_some(start_zone),
            "targets": targets,
            "diagnosis": diagnosis,
            "ntfs_allocation": ntfs_summary,
            "slow_threshold_ms": surface_triage::slow_threshold_ms(&lat_base, is_hdd),
            "median_chunk_ms": lat_base.median(),
            "disk_bytes": disk_bytes,
            "scanned_bytes": done_bytes,
            "elapsed_seconds": elapsed,
            "avg_mb_s": if elapsed > 0.0 { done_bytes as f64 / 1e6 / elapsed } else { 0.0 },
            "slow_chunks": slow_chunks_total,
            "transient_slow": transient_slow,
            "error_chunks": error_chunks,
            "unreadable_bytes": unreadable_bytes,
            "micro_probed_sectors": micro_probed_sectors,
            "bad_lbas": bad_lbas,
            "zbr_profile": zbr_profile,
            "thermal_pauses": thermal_pauses,
            "smart_before": baseline,
            "smart_after": smart_after,
            "scope": if core.is_en() {
                format!(
                    "{}: {} read · {} · {} slow, {} unreadable chunks.",
                    if is_range_scan { "Ranged surface scan" } else { "Full surface" },
                    fmt_scan_amount(done_bytes),
                    fmt_eta_lang(elapsed, true),
                    slow_chunks_total,
                    error_chunks
                )
            } else {
                format!(
                    "{}: {} okundu · {} · {} yavaş, {} okunamayan parça.",
                    if is_range_scan { "Aralıklı yüzey taraması" } else { "Tam yüzey" },
                    fmt_scan_amount(done_bytes),
                    fmt_eta_lang(elapsed, false),
                    slow_chunks_total,
                    error_chunks
                )
            }
        });
    }
    if !is_range_scan {
        let _ = lock(&core.store).clear_surface_checkpoint(&mapped.id);
    }
    Ok(())
}

/// Remaps a byte range `[disk_off, disk_off + total_len)` on an **unmounted rotational HDD**
/// in safe 4 KiB–64 KiB aligned steps via `HelperOp::RawDeviceRemapSector`, automatically
/// stepping down to individual 4 KiB sectors if a larger write hits an unplaceable dead LBA.
struct RawRemapOutcome {
    healed_bytes: u64,
    slow_bytes: u64,
    dead_bytes: u64,
    written_bytes: u64,
    after_ms_worst: Option<f64>,
    dead_offsets: Vec<u64>,
    errors: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Remap4kOutcome {
    Healed,
    Slow,
    Dead,
}

fn classify_remap_4k_result(res: &Value) -> Remap4kOutcome {
    if res["verified"].as_bool() == Some(true) {
        Remap4kOutcome::Healed
    } else if res["read_ok"].as_bool() == Some(true) && res["data_match"].as_bool() == Some(true) {
        Remap4kOutcome::Slow
    } else {
        Remap4kOutcome::Dead
    }
}

fn align_remap_bounds(disk_off: u64, total_len: u64) -> (u64, u64) {
    let start = disk_off & !4095u64;
    let raw_end = disk_off.saturating_add(total_len);
    let end = raw_end.div_ceil(4096).checked_mul(4096).unwrap_or(!4095u64);
    (start, end)
}

fn remap_raw_hdd_span(
    core: &Core,
    device: &str,
    disk_off: u64,
    total_len: u64,
    slow_ms_per_mib: f64,
) -> Result<RawRemapOutcome, String> {
    const STEP_MAX: usize = 64 * 1024;
    let mut out = RawRemapOutcome {
        healed_bytes: 0,
        slow_bytes: 0,
        dead_bytes: 0,
        written_bytes: 0,
        after_ms_worst: None,
        dead_offsets: Vec::new(),
        errors: Vec::new(),
    };
    let (start, end) = align_remap_bounds(disk_off, total_len);
    let mut pos = start;
    let mut consecutive_write_fails = 0u32;
    while pos < end {
        cancelled(core)?;
        let step = ((end - pos) as usize).min(STEP_MAX);
        let limit = pin_verify_limit_ms(slow_ms_per_mib, step);
        match linux_priv::call(HelperOp::RawDeviceRemapSector {
            device: device.to_owned(),
            offset: pos,
            len: step,
            verify_limit_ms: limit,
        }) {
            Ok(res) => {
                consecutive_write_fails = 0;
                out.written_bytes += res["bytes_written"].as_u64().unwrap_or(step as u64);
                if let Some(rm) = res["read_ms"].as_f64() {
                    out.after_ms_worst = Some(out.after_ms_worst.map_or(rm, |a| a.max(rm)));
                }
                if res["verified"].as_bool() == Some(true) {
                    out.healed_bytes += step as u64;
                } else if res["read_ok"].as_bool() == Some(true)
                    && res["data_match"].as_bool() == Some(true)
                {
                    out.slow_bytes += step as u64;
                } else if step > 4096 {
                    // Narrow down to exact 4 KiB sectors inside this failed 64 KiB span.
                    let mut sub = pos;
                    let sub_end = pos + step as u64;
                    while sub < sub_end {
                        cancelled(core)?;
                        let lim4k = pin_verify_limit_ms(slow_ms_per_mib, 4096);
                        match linux_priv::call(HelperOp::RawDeviceRemapSector {
                            device: device.to_owned(),
                            offset: sub,
                            len: 4096,
                            verify_limit_ms: lim4k,
                        }) {
                            Ok(r4) => {
                                consecutive_write_fails = 0;
                                out.written_bytes += r4["bytes_written"].as_u64().unwrap_or(4096);
                                if let Some(rm) = r4["read_ms"].as_f64() {
                                    out.after_ms_worst =
                                        Some(out.after_ms_worst.map_or(rm, |a| a.max(rm)));
                                }
                                match classify_remap_4k_result(&r4) {
                                    Remap4kOutcome::Healed => out.healed_bytes += 4096,
                                    Remap4kOutcome::Slow => out.slow_bytes += 4096,
                                    Remap4kOutcome::Dead => {
                                        out.dead_bytes += 4096;
                                        out.dead_offsets.push(sub);
                                    }
                                }
                            }
                            Err(e) => {
                                consecutive_write_fails += 1;
                                out.dead_bytes += 4096;
                                out.dead_offsets.push(sub);
                                if out.errors.len() < 4 {
                                    out.errors.push(e);
                                }
                                if consecutive_write_fails >= CONSECUTIVE_WRITE_FAIL_LIMIT {
                                    return Err(format!(
                                        "Ardışık {consecutive_write_fails} ham sektör yazma hatası: disk donanım yazma arızasına (Device Fault / ABRT) veya dolu yedek havuzuna girdi; onarım durduruldu."
                                    ));
                                }
                            }
                        }
                        sub += 4096;
                    }
                } else {
                    out.dead_bytes += 4096;
                    out.dead_offsets.push(pos);
                }
            }
            Err(e) => {
                // Mount-safety / permission errors abort immediately instead of retrying 4K sectors.
                if e.contains("Güvenlik engeli") || e.contains("SSD/NVMe") {
                    return Err(e);
                }
                if step > 4096 {
                    let mut sub = pos;
                    let sub_end = pos + step as u64;
                    while sub < sub_end {
                        cancelled(core)?;
                        let lim4k = pin_verify_limit_ms(slow_ms_per_mib, 4096);
                        match linux_priv::call(HelperOp::RawDeviceRemapSector {
                            device: device.to_owned(),
                            offset: sub,
                            len: 4096,
                            verify_limit_ms: lim4k,
                        }) {
                            Ok(r4) => {
                                consecutive_write_fails = 0;
                                out.written_bytes += r4["bytes_written"].as_u64().unwrap_or(4096);
                                if let Some(rm) = r4["read_ms"].as_f64() {
                                    out.after_ms_worst =
                                        Some(out.after_ms_worst.map_or(rm, |a| a.max(rm)));
                                }
                                match classify_remap_4k_result(&r4) {
                                    Remap4kOutcome::Healed => out.healed_bytes += 4096,
                                    Remap4kOutcome::Slow => out.slow_bytes += 4096,
                                    Remap4kOutcome::Dead => {
                                        out.dead_bytes += 4096;
                                        out.dead_offsets.push(sub);
                                    }
                                }
                            }
                            Err(e4) => {
                                consecutive_write_fails += 1;
                                out.dead_bytes += 4096;
                                out.dead_offsets.push(sub);
                                if out.errors.len() < 4 {
                                    out.errors.push(e4);
                                }
                                if consecutive_write_fails >= CONSECUTIVE_WRITE_FAIL_LIMIT {
                                    return Err(format!(
                                        "Ardışık {consecutive_write_fails} ham sektör yazma hatası: disk donanım yazma arızasına (Device Fault / ABRT) veya dolu yedek havuzuna girdi; onarım durduruldu."
                                    ));
                                }
                            }
                        }
                        sub += 4096;
                    }
                } else {
                    consecutive_write_fails += 1;
                    out.dead_bytes += 4096;
                    out.dead_offsets.push(pos);
                    if out.errors.len() < 4 {
                        out.errors.push(e);
                    }
                    if consecutive_write_fails >= CONSECUTIVE_WRITE_FAIL_LIMIT {
                        return Err(format!(
                            "Ardışık {consecutive_write_fails} ham sektör yazma hatası: disk donanım yazma arızasına (Device Fault / ABRT) veya dolu yedek havuzuna girdi; onarım durduruldu."
                        ));
                    }
                }
            }
        }
        pos += step as u64;
    }
    Ok(out)
}

/// Maps a partition-relative byte span `[rel_start, rel_start + byte_len)` to overlapping
/// NTFS `(start_lcn, cluster_count)`, preserving straddling tail clusters when `cluster_bytes > 4096`.
fn byte_span_to_cluster_span(rel_start: u64, byte_len: u64, cluster_bytes: u64) -> (u64, u64) {
    let csize = cluster_bytes.max(1);
    let start_lcn = rel_start / csize;
    let end_lcn = rel_start.saturating_add(byte_len).div_ceil(csize);
    let count = end_lcn.saturating_sub(start_lcn).max(1);
    (start_lcn, count)
}

pub fn run_targeted_repair(
    core: &Core,
    request: &JobRequest,
    disk: &Disk,
    root: &Path,
    isolate_mode: bool,
) -> Result<(), String> {
    let mapped = platform::verify_disk_mapping(
        &core.disks()?,
        disk,
        &platform::inventory(&core.job_cancel)?,
    )?;
    let en = core.is_en();
    let is_hdd = mapped.kind == "HDD";
    if isolate_mode && !is_hdd {
        return Err("Ölü bölge kapatma yalnız mekanik HDD'lerde anlamlıdır.".into());
    }
    let baseline = SmartSnapshot::from_disk(&mapped);
    phase_bi(
        core,
        "1/4 · Son yüzey taramasının hedef haritası yükleniyor",
        "1/4 · Loading the target map from the latest surface scan",
    );
    let (targets, scan_at, scan_zbr, scan_slow) = load_latest_full_scan(core, &mapped.id)?;
    let is_raw_target = request.letter == mapped.device && request.letter.starts_with("/dev/");
    let allow_raw_remap = request.options.get("allow_raw_remap") == Some(&json!(true));
    let mut reader = RawDevReader::open(&mapped.device, 1024 * 1024)?;
    let disk_bytes = reader.device_bytes(&mapped.device)?;
    let slow_ms = scan_slow.unwrap_or(if is_hdd { 80.0 } else { 30.0 });
    let cluster = 4096u64;
    let allowance = targets
        .iter()
        .filter(|t| t.kind == TargetKind::Unreadable)
        .count() as u64;

    if is_raw_target {
        return run_unmounted_raw_repair(
            core,
            &mapped,
            &mut reader,
            disk_bytes,
            &targets,
            &scan_at,
            scan_zbr,
            slow_ms,
            baseline,
            allowance,
            isolate_mode,
            allow_raw_remap,
        );
    }

    // Mounted volume workflow: first reject read-only mounts with clear actionable guidance.
    if crate::platform_linux::mount_is_read_only(&request.letter) == Some(true) {
        return Err(if en {
            format!(
                "Mount {} is read-only (e.g. dirty NTFS / Windows Fast Startup). Unmount it and target {} directly for raw sector remap, or run chkdsk in Windows.",
                request.letter, mapped.device
            )
        } else {
            format!(
                "{} bölümü salt-okunur (read-only) bağlı (ör. kirli NTFS / Windows Fast Startup). Ham sektör onarımı için bölümü ayırıp (umount) doğrudan {} aygıtını hedefleyin veya Windows'ta chkdsk çalıştırın.",
                request.letter, mapped.device
            )
        });
    }

    let vol = mapped
        .volumes
        .iter()
        .find(|v| v["letter"] == request.letter)
        .ok_or("Seçilen bağlama noktası bu fiziksel diske ait değil.")?;
    let vol_dev = vol["device"].as_str().unwrap_or("");
    let vol_fs = vol["filesystem"].as_str().unwrap_or("");
    let is_ntfs = matches!(
        vol_fs.to_ascii_uppercase().as_str(),
        "NTFS" | "NTFS3" | "FUSEBLK"
    );
    // FIEMAP physical offsets only equal disk offsets on a plain partition; device-mapper,
    // md RAID and btrfs remap them, so the walk would hit the wrong files.
    let vol_fs_lower = vol_fs.to_ascii_lowercase();
    let linear_fiemap_safe = !vol_fs_lower.contains("btrfs")
        && !vol_dev.contains("/dm-")
        && !vol_dev.contains("/mapper/")
        && !vol_dev.contains("/md");
    let Some((vol_start, vol_len)) = crate::platform_linux::volume_disk_span(vol_dev) else {
        return Err(
            "Cannot determine physical partition offset for this Linux volume; pinpoint repair refused to avoid coordinate mismatch."
                .into(),
        );
    };
    let (regions, outside) = surface_triage::plan_regions(&targets, vol_start, vol_len, cluster);

    let fs_check = if !vol_dev.is_empty() {
        phase_bi(
            core,
            "1/4 · Linux salt-okunur dosya sistemi bütünlük kontrolü",
            "1/4 · Linux read-only file system integrity check",
        );
        linux_priv::call(HelperOp::FsCheckReadOnly {
            device: vol_dev.to_owned(),
            fstype: vol_fs.to_owned(),
        })
        .ok()
    } else {
        None
    };

    // For mounted NTFS/FUSE where FIEMAP is unavailable, classify via raw $MFT/$Bitmap so we
    // report exact overlapping filenames instead of silently skipping everything.
    let ntfs_owners: Option<(Vec<ClusterOwner>, NtfsMapSummary)> = if is_ntfs && !regions.is_empty()
    {
        if let Ok(Some(mut map)) = NtfsVolumeMap::open(&mut reader, vol_start, vol_len) {
            let spans: Vec<(u64, u64)> = regions
                .iter()
                .map(|r| {
                    byte_span_to_cluster_span(
                        r.lcn.saturating_mul(cluster),
                        r.clusters.saturating_mul(cluster),
                        map.boot.cluster_bytes,
                    )
                })
                .collect();
            Some(map.classify_spans(&mut reader, &spans, &core.job_cancel))
        } else {
            None
        }
    } else {
        None
    };

    let total = regions.len();
    lock(&core.job)["total"] = json!(total.max(1));

    let mut repairs = Vec::new();
    let mut damaged = Vec::new();
    let mut advice = Vec::new();
    let mut healed = 0usize;
    let mut relocated_files = 0usize;
    let mut relocated_bytes = 0u64;
    let mut written = 0u64;
    let mut before_sum = 0.0f64;
    let mut after_sum = 0.0f64;
    let mut paired = 0usize;
    let mut thermal_pauses = 0u64;
    let mut last_smart = Instant::now();
    let root_dev = std::fs::metadata(root).map(|m| m.dev()).ok();
    let mut needs_unmount_for_raw = false;

    for (idx, r) in regions.iter().enumerate() {
        cancelled(core)?;
        if last_smart.elapsed() >= Duration::from_secs(60) {
            check_thermal_and_cascade(core, &mapped, &baseline, allowance, &mut thermal_pauses)?;
            last_smart = Instant::now();
        }
        let disk_off = vol_start.saturating_add(r.lcn.saturating_mul(cluster));
        let region_bytes = r.clusters.saturating_mul(cluster).max(4096);
        // Probe past the dead-zone margin so timing reflects the region, not the edge.
        let probe_off = if r.dead_zone && region_bytes > surface_triage::DEAD_ZONE_MARGIN {
            disk_off.saturating_add(surface_triage::DEAD_ZONE_MARGIN)
        } else {
            disk_off
        };
        let probe_len = region_bytes
            .saturating_sub(probe_off.saturating_sub(disk_off))
            .clamp(4096, 1024 * 1024) as usize;
        let before_ms = reader.read_timed(probe_off, probe_len).ok();
        let mut moved_files = Vec::new();
        let mut lost_files = Vec::new();

        // 1) Relocate overlapping user files safely to fresh extents.
        if let Some((ref owners, _)) = ntfs_owners {
            if let Some(ClusterOwner::UserFile { paths }) = owners.get(idx) {
                for rel in paths.iter().take(8) {
                    let p = root.join(rel);
                    if platform::reparse(&p) {
                        continue;
                    }
                    let Ok(meta) = std::fs::symlink_metadata(&p) else {
                        continue;
                    };
                    if !meta.is_file()
                        || meta.nlink() != 1
                        || meta.len() == 0
                        || meta.len() > 256 * 1024 * 1024
                        || crate::tiering::is_forbidden_path(&p)
                    {
                        continue;
                    }
                    match rewrite_file_atomic(&p, &meta) {
                        Ok(cp_bytes) => {
                            relocated_files += 1;
                            relocated_bytes += cp_bytes;
                            written += cp_bytes;
                            moved_files.push(p.to_string_lossy().into_owned());
                        }
                        Err(err) => {
                            lost_files.push(p.to_string_lossy().into_owned());
                            damaged.push(json!({
                                "path": rel,
                                "block": idx,
                                "error": err
                            }));
                        }
                    }
                }
            }
        } else if let (true, Some(r_dev)) = (linear_fiemap_safe, root_dev) {
            let rel_start = r.lcn.saturating_mul(cluster);
            let rel_end = rel_start.saturating_add(region_bytes);
            let mut stack = vec![root.to_path_buf()];
            let mut visited = 0usize;
            while let Some(dir) = stack.pop() {
                if cancelled(core).is_err() || visited > 8000 || moved_files.len() >= 8 {
                    break;
                }
                let Ok(entries) = std::fs::read_dir(&dir) else {
                    continue;
                };
                for entry in entries.filter_map(Result::ok) {
                    visited += 1;
                    if visited > 8000 {
                        break;
                    }
                    let p = entry.path();
                    if platform::reparse(&p) {
                        continue;
                    }
                    let Ok(meta) = std::fs::symlink_metadata(&p) else {
                        continue;
                    };
                    if meta.file_type().is_symlink() || meta.dev() != r_dev {
                        continue;
                    }
                    if meta.is_dir() {
                        let name = entry.file_name().to_string_lossy().to_string();
                        if !matches!(name.as_str(), "proc" | "sys" | "dev" | "run")
                            && !crate::tiering::is_forbidden_path(&p)
                            && stack.len() < 512
                        {
                            stack.push(p);
                        }
                    } else if meta.is_file()
                        && meta.len() > 0
                        && meta.len() <= 256 * 1024 * 1024
                        && meta.nlink() == 1
                        && !crate::tiering::is_forbidden_path(&p)
                    {
                        if let Some(exts) = crate::platform_linux::fiemap_extents(&p) {
                            let overlaps = exts.iter().any(|&(phys, elen)| {
                                let e_end = phys.saturating_add(elen);
                                phys < rel_end && e_end > rel_start
                            });
                            if overlaps {
                                match rewrite_file_atomic(&p, &meta) {
                                    Ok(cp_bytes) => {
                                        relocated_files += 1;
                                        relocated_bytes += cp_bytes;
                                        written += cp_bytes;
                                        moved_files.push(p.to_string_lossy().into_owned());
                                    }
                                    Err(err) => {
                                        lost_files.push(p.to_string_lossy().into_owned());
                                        damaged.push(json!({
                                            "path": p.to_string_lossy(),
                                            "block": idx,
                                            "error": err
                                        }));
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        // Honest reporting: never write fake .lock quarantine files on a mounted Linux FS.
        let after_ms = reader.read_timed(probe_off, probe_len).ok();
        let (action, status, result_str) = if !lost_files.is_empty() {
            (
                "relocate",
                "bad",
                if en {
                    "Data loss · file partly unreadable".to_string()
                } else {
                    "Veri kaybı · dosya kısmen okunamıyor".to_string()
                },
            )
        } else if !is_hdd && !moved_files.is_empty() {
            healed += 1;
            (
                "relocate",
                "ok",
                if en {
                    "Refreshed to fresh extents".to_string()
                } else {
                    "Taze bloklara taşındı".to_string()
                },
            )
        } else if is_hdd && hdd_needs_raw_remap(isolate_mode, r.dead_zone, after_ms, slow_ms) {
            needs_unmount_for_raw = true;
            (
                "unmount_required",
                if after_ms.is_none() { "bad" } else { "warning" },
                if en {
                    "Pending/slow sector requires unmounted raw remap".to_string()
                } else {
                    "Bekleyen/yavaş sektör için bölümü ayırıp (umount) ham onarım gerekir"
                        .to_string()
                },
            )
        } else {
            healed += 1;
            (
                "verify",
                "ok",
                if en {
                    "Verified healthy".to_string()
                } else {
                    "Sağlıklı doğrulandı".to_string()
                },
            )
        };

        if let (Some(b), Some(a)) = (before_ms, after_ms) {
            before_sum += b;
            after_sum += a;
            paired += 1;
        }
        repairs.push(json!({
            "lba": disk_off / 512,
            "offset_bytes": disk_off,
            "bytes": region_bytes,
            "kind": r.kind,
            "kind_label": r.kind.label_for(en),
            "dead_zone": r.dead_zone,
            "action": action,
            "result": result_str,
            "status": status,
            "scan_ms": before_ms,
            "before_ms": before_ms,
            "after_ms": after_ms,
            "moved_files": moved_files,
            "moved_count": moved_files.len(),
            "lost_files": lost_files,
        }));
        let mut job = lock(&core.job);
        job["completed"] = json!(idx + 1);
        job["progress"] = json!(((idx + 1) * 100 / total.max(1)).min(99));
    }

    let smart_after = poll_smart_snapshot(core, &mapped).unwrap_or_else(|_| baseline.clone());
    let recovered_pending = baseline.pending_197.saturating_sub(smart_after.pending_197);
    if needs_unmount_for_raw {
        advice.push(if en {
            format!(
                "Mounted Linux volumes cannot safely remap raw bad sectors online. Unmount {} and run sector repair targeting {} directly.",
                request.letter, mapped.device
            )
        } else {
            format!(
                "Bağlı Linux bölümlerinde ham bozuk sektör yeniden yazımı çevrimiçi yapılmaz. {} bölümünü ayırıp (umount) doğrudan {} hedefiyle onarım çalıştırın.",
                request.letter, mapped.device
            )
        });
    }
    if outside > 0 {
        advice.push(if en {
            format!("{outside} target(s) are on another volume; select that mount point or raw disk and run again.")
        } else {
            format!("{outside} hedef başka bir bölümde; o bağlama noktasını veya ham diski seçip tekrar çalıştırın.")
        });
    }
    if total == 0 {
        advice.push(if targets.is_empty() {
            core.t(
                "Son tam tarama sorun bulmadı; onarılacak bir şey yok.",
                "The last full scan found no problems; nothing to repair.",
            )
            .into()
        } else {
            core.t(
                "Taramanın bulduğu hedeflerin hiçbiri bu bölümde değil.",
                "None of the targets found by the scan are on this volume.",
            )
            .into()
        });
    }
    {
        let mut job = lock(&core.job);
        if !damaged.is_empty() {
            job["damaged_files"] = json!(damaged);
        }
        job["write_bytes"] = json!(written);
        job["progress"] = json!(100);
        job["repair_summary"] = json!({
            "mode": if isolate_mode { "bad_zone_isolate" } else { "magnetic_refresh" },
            "engine": "pinpoint-linux-mounted",
            "scan_finished_at": scan_at,
            "targets_total": targets.len(),
            "regions": total,
            "outside_volume": outside,
            "healed": healed,
            "quarantined_runs": 0,
            "unplaceable": 0,
            "relocated_files": relocated_files,
            "relocated_bytes": relocated_bytes,
            "isolated_clusters": 0,
            "isolated_bytes": 0,
            "data_loss_files": damaged.len(),
            "ntfs_allocation": ntfs_owners.as_ref().map(|(_, s)| s),
            "speed": {
                "before_avg_ms": if paired > 0 { Some(before_sum / paired as f64) } else { None },
                "after_avg_ms": if paired > 0 { Some(after_sum / paired as f64) } else { None },
                "measured": paired
            },
            "repairs": repairs.iter().take(400).collect::<Vec<_>>(),
            "advice": advice,
            "zbr_profile": scan_zbr,
            "filesystem_check": fs_check,
            "thermal_pauses": thermal_pauses,
            "smart_before": baseline,
            "smart_after": smart_after,
            "recovered_pending": recovered_pending,
            "scope": if en {
                format!("Mounted Linux repair: {total} target zones · {healed} verified/refreshed · {relocated_files} files relocated.")
            } else {
                format!("Bağlı Linux onarım: {total} hedef bölge · {healed} doğrulandı/tazelendi · {relocated_files} dosya taşındı.")
            }
        });
    }
    Ok(())
}

/// Whether a mounted-HDD region must be sent to the unmounted raw remap path.
/// Dead zones are probed past `DEAD_ZONE_MARGIN`, so a fast probe there proves nothing
/// about the failing edge; they (and explicit isolation requests) are never "verified".
fn hdd_needs_raw_remap(
    isolate_mode: bool,
    dead_zone: bool,
    after_ms: Option<f64>,
    slow_ms: f64,
) -> bool {
    isolate_mode || dead_zone || after_ms.is_none_or(|a| a > slow_ms)
}

fn rewrite_file_atomic(p: &Path, meta: &std::fs::Metadata) -> Result<u64, String> {
    let parent = p
        .parent()
        .ok_or_else(|| "Dosyanın üst klasörü bulunamadı.".to_string())?;
    let tmp = parent.join(format!(
        ".sentinel-refresh-{}",
        uuid::Uuid::new_v4().simple()
    ));
    let orig_ino = meta.ino();
    let orig_len = meta.len();
    let orig_mtime = meta.modified().ok();
    let res = (|| -> Result<u64, String> {
        // O_NOFOLLOW + create_new: a symlink swapped in mid-repair or a pre-planted temp
        // path can never redirect the copy or the rename.
        let mut src = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(p)
            .map_err(|e| e.to_string())?;
        let mut dst = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)
            .map_err(|e| e.to_string())?;
        let mut buf = vec![0u8; 256 * 1024];
        let mut total_cp = 0u64;
        loop {
            let n = src.read(&mut buf).map_err(|e| e.to_string())?;
            if n == 0 {
                break;
            }
            dst.write_all(&buf[..n]).map_err(|e| e.to_string())?;
            total_cp += n as u64;
        }
        dst.sync_all().map_err(|e| e.to_string())?;
        if linux_priv::is_root() {
            // Keep the original owner when running as root (best effort, like chmod below).
            unsafe {
                libc::fchown(dst.as_raw_fd(), meta.uid(), meta.gid());
            }
        }
        let _ = std::fs::set_permissions(&tmp, meta.permissions());
        let after_meta = std::fs::symlink_metadata(p).map_err(|e| e.to_string())?;
        if after_meta.file_type().is_symlink()
            || after_meta.ino() != orig_ino
            || after_meta.len() != orig_len
            || after_meta.modified().ok() != orig_mtime
        {
            return Err("File changed concurrently during refresh; skipped safely.".into());
        }
        std::fs::rename(&tmp, p).map_err(|e| e.to_string())?;
        Ok(total_cp)
    })();
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    res
}

/// Real unmounted-HDD pinpoint sector remap & ext2/3/4 badblocks isolation engine on Linux.
#[allow(clippy::too_many_arguments)]
fn run_unmounted_raw_repair(
    core: &Core,
    mapped: &Disk,
    reader: &mut RawDevReader,
    disk_bytes: u64,
    targets: &[Target],
    scan_at: &str,
    scan_zbr: Value,
    slow_ms: f64,
    baseline: SmartSnapshot,
    allowance: u64,
    isolate_mode: bool,
    allow_raw_remap: bool,
) -> Result<(), String> {
    let en = core.is_en();
    if mapped.kind != "HDD" {
        return Err(if en {
            "Raw block-level sector remap is restricted to mechanical HDDs (S6 SSD wear protection).".into()
        } else {
            "Ham blok düzeyinde sektör yeniden yazımı yalnızca mekanik HDD'lerde desteklenir (S6 SSD koruması).".into()
        });
    }
    let mounted =
        crate::platform_linux::overlapping_mounts_for_disk_range(&mapped.device, 0, disk_bytes)?;
    if !mounted.is_empty() {
        let mps: Vec<String> = mounted
            .iter()
            .map(|(mp, src, _)| format!("{mp} ({src})"))
            .collect();
        return Err(if en {
            format!(
                "Safety lock: {} has active mounted partition(s): {}. Unmount them before running raw sector repair.",
                mapped.device,
                mps.join(", ")
            )
        } else {
            format!(
                "Güvenlik engeli: {} üzerinde bağlı bölüm(ler) var: {}. Ham sektör onarımı için önce bölümü ayırın (umount).",
                mapped.device,
                mps.join(", ")
            )
        });
    }

    let cluster = 4096u64;
    let (regions, _outside) = surface_triage::plan_regions(targets, 0, disk_bytes, cluster);
    let total = regions.len();
    lock(&core.job)["total"] = json!(total.max(1));

    // Discover partitions to classify NTFS ownership ($Bitmap + $MFT) and detect ext2/3/4.
    let part_spans = crate::platform_linux::disk_partition_spans(&mapped.device);
    let mut ntfs_summaries: Vec<Value> = Vec::new();
    let mut region_owners: Vec<Option<ClusterOwner>> = vec![None; regions.len()];

    if !regions.is_empty() {
        phase_bi(
            core,
            "1/4 · Bölüm tabloları ve NTFS $Bitmap / $MFT sahipliği denetleniyor",
            "1/4 · Verifying partition spans and NTFS $Bitmap / $MFT ownership",
        );
        for (pdev, p_start, p_len) in &part_spans {
            let mut part_region_indices = Vec::new();
            let mut spans = Vec::new();
            if let Ok(Some(mut map)) = NtfsVolumeMap::open(reader, *p_start, *p_len) {
                let csize = map.boot.cluster_bytes;
                for (r_idx, r) in regions.iter().enumerate() {
                    let r_start = r.phys_offset;
                    let r_len = r.clusters.saturating_mul(cluster);
                    if crate::platform_linux::ranges_overlap(r_start, r_len, *p_start, *p_len) {
                        let clamped_s = r_start.max(*p_start);
                        let clamped_e = r_start
                            .saturating_add(r_len)
                            .min(p_start.saturating_add(*p_len));
                        let (lcn, cnt) = byte_span_to_cluster_span(
                            clamped_s.saturating_sub(*p_start),
                            clamped_e.saturating_sub(clamped_s),
                            csize,
                        );
                        part_region_indices.push(r_idx);
                        spans.push((lcn, cnt));
                    }
                }
                if !spans.is_empty() {
                    let (owners, summary) = map.classify_spans(reader, &spans, &core.job_cancel);
                    for (local_i, owner) in owners.into_iter().enumerate() {
                        region_owners[part_region_indices[local_i]] = Some(owner);
                    }
                    ntfs_summaries.push(json!({
                        "partition": pdev,
                        "summary": summary
                    }));
                }
            }
        }
    }

    let mut repairs = Vec::new();
    let mut damaged = Vec::new();
    let mut advice = Vec::new();
    let mut healed = 0u64;
    let mut skipped_protected = 0u64;
    let mut unplaceable = 0u64;
    let mut remapped_sectors = 0u64;
    let mut written = 0u64;
    let mut before_sum = 0.0f64;
    let mut after_sum = 0.0f64;
    let mut paired = 0u64;
    let mut thermal_pauses = 0u64;
    let mut last_smart = Instant::now();
    let mut unrecovered_offsets: Vec<u64> = Vec::new();

    for (idx, r) in regions.iter().enumerate() {
        cancelled(core)?;
        if last_smart.elapsed() >= Duration::from_secs(60) {
            check_thermal_and_cascade(core, mapped, &baseline, allowance, &mut thermal_pauses)?;
            last_smart = Instant::now();
        }
        let disk_off = r.phys_offset;
        let span = r.clusters.saturating_mul(cluster).max(4096);
        phase_bi(
            core,
            &format!(
                "2/4 · Hedef {}/{total} · LBA {} ({} KiB) · ham sektör onarımı",
                idx + 1,
                disk_off / 512,
                span / 1024
            ),
            &format!(
                "2/4 · Target {}/{total} · LBA {} ({} KiB) · raw sector remap",
                idx + 1,
                disk_off / 512,
                span / 1024
            ),
        );

        let before_ms = reader
            .read_timed(disk_off, (span.min(1024 * 1024)) as usize)
            .ok();
        let owner = region_owners[idx].clone();
        let can_write = match &owner {
            None => allow_raw_remap,
            Some(ClusterOwner::Unallocated) => true,
            Some(ClusterOwner::UserFile { .. })
            | Some(ClusterOwner::SystemMetadata { .. })
            | Some(ClusterOwner::UnknownAllocated { .. }) => allow_raw_remap,
        };

        if !can_write {
            skipped_protected += 1;
            let detail = match &owner {
                Some(ClusterOwner::UserFile { paths }) => {
                    for p in paths.iter().take(4) {
                        damaged.push(json!({
                            "path": p,
                            "block": idx,
                            "error": "Aktif kullanıcı dosyası korunduğu için ham sektör yazımı atlandı."
                        }));
                    }
                    if en {
                        format!("Protected active file ({}) · skipped", paths.join(", "))
                    } else {
                        format!("Aktif dosya korundu ({}) · atlandı", paths.join(", "))
                    }
                }
                Some(ClusterOwner::SystemMetadata { names }) => {
                    if en {
                        format!("Protected NTFS metadata ({}) · skipped", names.join(", "))
                    } else {
                        format!("NTFS sistem alanı korundu ({}) · atlandı", names.join(", "))
                    }
                }
                Some(ClusterOwner::UnknownAllocated { reason }) => {
                    if en {
                        format!("Allocated/uncertain cluster protected · {reason}")
                    } else {
                        format!("Ayrılmış/belirsiz küme korundu · {reason}")
                    }
                }
                None => {
                    if en {
                        "Non-NTFS partition (free space unverified) · pass allow_raw_remap to overwrite".into()
                    } else {
                        "NTFS dışı bölüm (boş alan doğrulanamadı) · ham yazım için allow_raw_remap gerekli".into()
                    }
                }
                Some(ClusterOwner::Unallocated) => unreachable!(),
            };
            repairs.push(json!({
                "lba": disk_off / 512,
                "offset_bytes": disk_off,
                "bytes": span,
                "kind": r.kind,
                "kind_label": r.kind.label_for(en),
                "dead_zone": r.dead_zone,
                "owner": owner,
                "action": "skipped_protected",
                "result": detail,
                "status": "warning",
                "before_ms": before_ms,
                "after_ms": null,
            }));
            let mut job = lock(&core.job);
            job["completed"] = json!(idx + 1);
            job["progress"] = json!(((idx + 1) * 100 / total.max(1)).min(99));
            continue;
        }

        // If allow_raw_remap overwrites previously occupied user/system sectors, log honestly.
        if let Some(ClusterOwner::UserFile { ref paths }) = owner {
            for p in paths.iter().take(4) {
                damaged.push(json!({
                    "path": p,
                    "block": idx,
                    "error": "Ham sektör sıfırlandı (allow_raw_remap); dosya bütünlüğü bozulmuş olabilir."
                }));
            }
        }

        let outcome = remap_raw_hdd_span(core, &mapped.device, disk_off, span, slow_ms)?;
        written += outcome.written_bytes;
        remapped_sectors += outcome.healed_bytes / 512;
        if !outcome.dead_offsets.is_empty() {
            unrecovered_offsets.extend_from_slice(&outcome.dead_offsets);
        }

        let (status, result_str) = if outcome.dead_bytes > 0 {
            unplaceable += 1;
            (
                "bad",
                if en {
                    format!(
                        "Permanent dead sector ({} KiB unplaceable, {} KiB healed)",
                        outcome.dead_bytes / 1024,
                        outcome.healed_bytes / 1024
                    )
                } else {
                    format!(
                        "Kalıcı ölü sektör ({} KiB yazılamadı, {} KiB onarıldı)",
                        outcome.dead_bytes / 1024,
                        outcome.healed_bytes / 1024
                    )
                },
            )
        } else if outcome.slow_bytes > 0 {
            (
                "warning",
                if en {
                    "Rewritten but remains slow on read-back".to_string()
                } else {
                    "Yeniden yazıldı ancak geri okumada hâlâ yavaş".to_string()
                },
            )
        } else {
            healed += 1;
            (
                "ok",
                if en {
                    "Healed (direct-sync rewritten & verified)".to_string()
                } else {
                    "Onarıldı (doğrudan yazıldı ve doğrulandı)".to_string()
                },
            )
        };

        if let (Some(b), Some(a)) = (before_ms, outcome.after_ms_worst) {
            before_sum += b;
            after_sum += a;
            paired += 1;
        }
        repairs.push(json!({
            "lba": disk_off / 512,
            "offset_bytes": disk_off,
            "bytes": span,
            "kind": r.kind,
            "kind_label": r.kind.label_for(en),
            "dead_zone": r.dead_zone,
            "owner": owner,
            "action": if isolate_mode { "remap_and_isolate" } else { "raw_remap" },
            "result": result_str,
            "status": status,
            "before_ms": before_ms,
            "after_ms": outcome.after_ms_worst,
            "healed_bytes": outcome.healed_bytes,
            "dead_bytes": outcome.dead_bytes,
            "dead_errors": outcome.errors,
        }));
        let mut job = lock(&core.job);
        job["completed"] = json!(idx + 1);
        job["progress"] = json!(((idx + 1) * 100 / total.max(1)).min(99));
    }

    // 3) Real ext2/3/4 bad-block quarantine (e2fsck -p -l) for unrecovered/isolated blocks.
    let mut quarantined_runs = 0u64;
    let mut isolated_clusters = 0u64;
    let mut ext_quarantine_logs = Vec::new();
    let mut ntfs_needs_chkdsk_quarantine = false;

    let quarantine_offsets: Vec<u64> = if isolate_mode {
        let mut all = unrecovered_offsets.clone();
        for r in &regions {
            if r.dead_zone {
                let mut p = r.phys_offset;
                let end = r
                    .phys_offset
                    .saturating_add(r.clusters.saturating_mul(cluster));
                while p < end && all.len() < 65536 {
                    all.push(p);
                    p += 4096;
                }
            }
        }
        all.sort_unstable();
        all.dedup();
        all
    } else {
        unrecovered_offsets.clone()
    };

    if !quarantine_offsets.is_empty() {
        phase_bi(
            core,
            "3/4 · Kalıcı ölü bloklar dosya sistemi bazında değerlendiriliyor",
            "3/4 · Evaluating permanent bad blocks per filesystem",
        );
        for (pdev, p_start, p_len) in &part_spans {
            let rel: Vec<u64> = quarantine_offsets
                .iter()
                .copied()
                .filter(|&o| o >= *p_start && o < p_start.saturating_add(*p_len))
                .map(|o| o - *p_start)
                .collect();
            if rel.is_empty() {
                continue;
            }
            if let Some(bs) = detect_ext_block_size(reader, *p_start) {
                let mut blocks: Vec<u64> = rel.iter().map(|&o| o / u64::from(bs)).collect();
                blocks.sort_unstable();
                blocks.dedup();
                if let Ok(res) = linux_priv::call(HelperOp::ExtBadBlocksMark {
                    device: pdev.clone(),
                    block_size: bs,
                    blocks,
                }) {
                    if res["ok"].as_bool() == Some(true) {
                        let marked = res["marked_blocks"].as_u64().unwrap_or(0);
                        quarantined_runs += 1;
                        isolated_clusters += marked;
                    }
                    ext_quarantine_logs.push(json!({"partition": pdev, "result": res}));
                }
            } else if NtfsVolumeMap::open(reader, *p_start, *p_len)
                .ok()
                .flatten()
                .is_some()
            {
                ntfs_needs_chkdsk_quarantine = true;
            }
        }
    }

    phase_bi(
        core,
        "4/4 · SMART değişimi ve onarım raporu hazırlanıyor",
        "4/4 · Measuring SMART delta and preparing repair report",
    );
    let smart_after = poll_smart_snapshot(core, mapped).unwrap_or_else(|_| baseline.clone());
    let recovered_pending = baseline.pending_197.saturating_sub(smart_after.pending_197);
    let reallocated_delta = smart_after
        .reallocated_5
        .saturating_sub(baseline.reallocated_5);

    if skipped_protected > 0 {
        advice.push(if en {
            format!("{skipped_protected} region(s) contained active files/metadata and were protected (not overwritten). Back up data first and re-run with allow_raw_remap if you want to force-zero pending sectors.")
        } else {
            format!("{skipped_protected} bölge aktif dosya/sistem verisi içerdiği için korundu (üzerine yazılmadı). Önemli verileri yedeklediyseniz bekleyen sektörleri zorla sıfırlamak için allow_raw_remap ile yeniden çalıştırabilirsiniz.")
        });
    }
    if ntfs_needs_chkdsk_quarantine {
        advice.push(if en {
            "Permanent NTFS bad-cluster pinning ($BadClus) is not mutated from Linux; run Windows chkdsk /r or reformat the partition to fence remaining dead sectors.".into()
        } else {
            "Kalıcı NTFS bozuk küme kilitlemesi ($BadClus) Linux'tan değiştirilmez; kalan kalıcı ölü sektörleri işaretlemek için Windows'ta chkdsk /r çalıştırın veya bölümü yeniden biçimlendirin.".into()
        });
    }
    if unplaceable > 0 {
        advice.push(if en {
            format!("{unplaceable} region(s) could not be written at all; the drive's spare sector pool may be exhausted. Plan to replace the disk.")
        } else {
            format!("{unplaceable} bölgeye hiç yazılamadı; diskin yedek sektör havuzu dolmuş olabilir. Diski değiştirmeyi planlayın.")
        });
    }
    if allow_raw_remap && !damaged.is_empty() {
        advice.push(if en {
            "allow_raw_remap zeroed pending sectors inside existing files; run chkdsk or recreate the filesystem before reusing the disk.".into()
        } else {
            "allow_raw_remap mevcut dosya alanlarındaki bekleyen sektörleri sıfırladı; diski tekrar kullanmadan önce chkdsk çalıştırın veya yeniden biçimlendirin.".into()
        });
    }

    {
        let mut job = lock(&core.job);
        if !damaged.is_empty() {
            job["damaged_files"] = json!(damaged);
        }
        job["write_bytes"] = json!(written);
        job["progress"] = json!(100);
        job["repair_summary"] = json!({
            "mode": if isolate_mode { "bad_zone_isolate" } else { "magnetic_refresh" },
            "engine": "pinpoint-linux-raw",
            "allow_raw_remap": allow_raw_remap,
            "scan_finished_at": scan_at,
            "targets_total": targets.len(),
            "regions": total,
            "outside_volume": 0,
            "healed": healed,
            "skipped_protected": skipped_protected,
            "remapped_sectors": remapped_sectors,
            "quarantined_runs": quarantined_runs,
            "unplaceable": unplaceable,
            "relocated_files": 0,
            "relocated_bytes": 0,
            "isolated_clusters": isolated_clusters,
            "isolated_bytes": isolated_clusters.saturating_mul(cluster),
            "data_loss_files": damaged.len(),
            "ntfs_partitions": ntfs_summaries,
            "ext_quarantine": ext_quarantine_logs,
            "speed": {
                "before_avg_ms": if paired > 0 { Some(before_sum / paired as f64) } else { None },
                "after_avg_ms": if paired > 0 { Some(after_sum / paired as f64) } else { None },
                "measured": paired
            },
            "repairs": repairs.iter().take(400).collect::<Vec<_>>(),
            "advice": advice,
            "zbr_profile": scan_zbr,
            "filesystem_check": Value::Null,
            "thermal_pauses": thermal_pauses,
            "smart_before": baseline,
            "smart_after": smart_after,
            "recovered_pending": recovered_pending,
            "reallocated_delta": reallocated_delta,
            "scope": if en {
                format!("Pinpoint Linux raw repair: {total} regions · {healed} healed · {skipped_protected} protected · {unplaceable} dead · pending recovered {recovered_pending} (ID 5 +{reallocated_delta}).")
            } else {
                format!("Nokta atışı Linux ham onarım: {total} bölge · {healed} onarıldı · {skipped_protected} korundu · {unplaceable} ölü · kurtarılan pending {recovered_pending} (ID 5 +{reallocated_delta}).")
            }
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn byte_span_to_cluster_span_covers_straddling_end_clusters() {
        // 8 KiB span starting at 60 KiB on a 64 KiB NTFS cluster volume straddles LCN 0 and 1.
        assert_eq!(byte_span_to_cluster_span(61440, 8192, 65536), (0, 2));
        // Aligned span on 4 KiB clusters stays exact.
        assert_eq!(byte_span_to_cluster_span(8192, 12288, 4096), (2, 3));
        // Zero-length probe still covers at least 1 cluster.
        assert_eq!(byte_span_to_cluster_span(8192, 0, 4096), (2, 1));
    }

    #[test]
    fn fmt_scan_amount_and_aligned_buf_format_and_align_cleanly() {
        assert_eq!(fmt_scan_amount(0), "0.0 MB");
        assert_eq!(fmt_scan_amount(500_000), "0.5 MB");
        assert_eq!(fmt_scan_amount(999_999_999), "1000.0 MB");
        assert_eq!(fmt_scan_amount(1_000_000_000), "1.0 GB");
        assert_eq!(fmt_scan_amount(2_500_000_000), "2.5 GB");

        let mut small = LinuxAlignedBuf::alloc(100).unwrap();
        assert_eq!((small.ptr as usize) % 4096, 0);
        assert_eq!(small.as_mut_slice().len(), 4096);
        assert!(small.as_mut_slice().iter().all(|&b| b == 0));

        let mut larger = LinuxAlignedBuf::alloc(5000).unwrap();
        assert_eq!((larger.ptr as usize) % 4096, 0);
        assert_eq!(larger.as_mut_slice().len(), 8192);
    }

    #[test]
    fn parse_ext_superblock_block_size_validates_magic_and_shift() {
        assert!(parse_ext_superblock_block_size(&[0u8; 59]).is_none());

        let mut sb = [0u8; 64];
        assert!(parse_ext_superblock_block_size(&sb).is_none());

        sb[56..58].copy_from_slice(&0xEF53u16.to_le_bytes());
        for (log_bs, expected) in [
            (0u32, Some(1024)),
            (1, Some(2048)),
            (2, Some(4096)),
            (3, None),
            (32, None),
        ] {
            sb[24..28].copy_from_slice(&log_bs.to_le_bytes());
            assert_eq!(parse_ext_superblock_block_size(&sb), expected);
        }
    }

    #[test]
    fn merge_adjacent_lcns_sorts_dedups_and_avoids_overflow() {
        assert!(merge_adjacent_lcns(Vec::new()).is_empty());
        assert_eq!(
            merge_adjacent_lcns(vec![12, 10, 11, 10, 20, 21]),
            vec![(10, 3), (20, 2)]
        );
        assert_eq!(
            merge_adjacent_lcns(vec![u64::MAX - 1, u64::MAX]),
            vec![(u64::MAX - 1, 2)]
        );
    }

    #[test]
    fn zone_bounds_and_progress_arithmetic_avoid_overflow() {
        assert_eq!(scan_progress_pct(0, 0), 0);
        assert_eq!(scan_progress_pct(500, 1000), 50);
        assert_eq!(scan_progress_pct(1000, 1000), 99);
        assert_eq!(scan_progress_pct(u64::MAX / 2, u64::MAX), 49);

        let (s0, e0) = compute_zone_bounds(0, 200 * 1024 * 1024, 200, 0, 4096);
        assert_eq!((s0, e0), (0, 1024 * 1024));
        let (s199, e199) = compute_zone_bounds(0, 200 * 1024 * 1024, 200, 199, 4096);
        assert_eq!((s199, e199), (199 * 1024 * 1024, 200 * 1024 * 1024));

        // Very large scan span stays 4K-aligned and non-overflowing.
        let (sl, el) = compute_zone_bounds(4096, u64::MAX / 4, 200, 199, 4096);
        assert_eq!(sl % 4096, 0);
        assert_eq!(el, 4096u64.saturating_add(u64::MAX / 4));
    }

    #[test]
    fn align_remap_bounds_handles_unaligned_and_overflow_bounds() {
        assert_eq!(align_remap_bounds(4096, 4096), (4096, 8192));
        assert_eq!(align_remap_bounds(5000, 4096), (4096, 12288));
        assert_eq!(align_remap_bounds(4096, 0), (4096, 4096));
        let (s, e) = align_remap_bounds(u64::MAX - 100, 4096);
        assert_eq!(s, !4095u64);
        assert_eq!(e, !4095u64);
        assert_eq!(e % 4096, 0);
    }

    #[test]
    fn classify_remap_4k_result_distinguishes_healed_slow_and_dead() {
        assert_eq!(
            classify_remap_4k_result(
                &json!({ "verified": true, "read_ok": true, "data_match": true })
            ),
            Remap4kOutcome::Healed
        );
        assert_eq!(
            classify_remap_4k_result(
                &json!({ "verified": false, "read_ok": true, "data_match": true })
            ),
            Remap4kOutcome::Slow
        );
        assert_eq!(
            classify_remap_4k_result(
                &json!({ "verified": false, "read_ok": true, "data_match": false })
            ),
            Remap4kOutcome::Dead
        );
        assert_eq!(
            classify_remap_4k_result(
                &json!({ "verified": false, "read_ok": false, "data_match": false })
            ),
            Remap4kOutcome::Dead
        );
    }

    #[test]
    fn to_off64_rejects_overflowing_byte_offsets() {
        assert_eq!(to_off64(0).unwrap(), 0);
        assert_eq!(to_off64(i64::MAX as u64).unwrap(), i64::MAX);
        assert!(to_off64((i64::MAX as u64) + 1).is_err());
        assert!(to_off64(u64::MAX).is_err());
    }

    #[test]
    fn hdd_dead_zone_or_isolation_is_never_verified_healthy() {
        // Fast probe past the dead-zone margin must not hide the failing edge.
        assert!(hdd_needs_raw_remap(false, true, Some(1.0), 80.0));
        assert!(hdd_needs_raw_remap(true, false, Some(1.0), 80.0));
        // Unreadable or slow regions still need the raw path.
        assert!(hdd_needs_raw_remap(false, false, None, 80.0));
        assert!(hdd_needs_raw_remap(false, false, Some(80.1), 80.0));
        // Only a fast, ordinary region on a normal run counts as verified.
        assert!(!hdd_needs_raw_remap(false, false, Some(80.0), 80.0));
        assert!(!hdd_needs_raw_remap(false, false, Some(3.0), 80.0));
    }
}
