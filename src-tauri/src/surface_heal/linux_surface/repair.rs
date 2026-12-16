//! Unmounted rotational HDD sector remap engine, ext2/3/4 badblocks isolation, and atomic file refresh.

use super::super::ntfs_map::{ClusterOwner, NtfsVolumeMap};
use super::super::*;
use super::mapping::{byte_span_to_cluster_span, detect_ext_block_size};
use super::reader::RawDevReader;
use crate::linux_priv::{self, HelperOp};
use std::fs::OpenOptions;
use std::io::{Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::os::unix::io::AsRawFd;

/// Abort raw sector remap immediately after this many consecutive hard write failures
/// (detects ATA Device Fault / ABRT, dead write heads, or exhausted spare pools in seconds).
const CONSECUTIVE_WRITE_FAIL_LIMIT: u32 = 8;

/// Remaps a byte range `[disk_off, disk_off + total_len)` on an **unmounted rotational HDD**
/// in safe 4 KiB–64 KiB aligned steps via `HelperOp::RawDeviceRemapSector`, automatically
/// stepping down to individual 4 KiB sectors if a larger write hits an unplaceable dead LBA.
pub(super) struct RawRemapOutcome {
    pub(super) healed_bytes: u64,
    pub(super) slow_bytes: u64,
    pub(super) dead_bytes: u64,
    pub(super) written_bytes: u64,
    pub(super) after_ms_worst: Option<f64>,
    pub(super) dead_offsets: Vec<u64>,
    pub(super) errors: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Remap4kOutcome {
    Healed,
    Slow,
    Dead,
}

pub(super) fn classify_remap_4k_result(res: &Value) -> Remap4kOutcome {
    if res["verified"].as_bool() == Some(true) {
        Remap4kOutcome::Healed
    } else if res["read_ok"].as_bool() == Some(true) && res["data_match"].as_bool() == Some(true) {
        Remap4kOutcome::Slow
    } else {
        Remap4kOutcome::Dead
    }
}

pub(super) fn align_remap_bounds(disk_off: u64, total_len: u64) -> (u64, u64) {
    let start = disk_off & !4095u64;
    let raw_end = disk_off.saturating_add(total_len);
    let end = raw_end.div_ceil(4096).checked_mul(4096).unwrap_or(!4095u64);
    (start, end)
}

pub(super) fn remap_raw_hdd_span(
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

/// Whether a mounted-HDD region must be sent to the unmounted raw remap path.
/// Dead zones are probed past `DEAD_ZONE_MARGIN`, so a fast probe there proves nothing
/// about the failing edge; they (and explicit isolation requests) are never "verified".
pub(super) fn hdd_needs_raw_remap(
    isolate_mode: bool,
    dead_zone: bool,
    after_ms: Option<f64>,
    slow_ms: f64,
) -> bool {
    isolate_mode || dead_zone || after_ms.is_none_or(|a| a > slow_ms)
}

pub(super) fn rewrite_file_atomic(p: &Path, meta: &std::fs::Metadata) -> Result<u64, String> {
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
        // The refresh must not alter user-visible file times (backups, rsync, make and
        // "last used" heuristics would otherwise treat every healed file as modified).
        if let Some(t) = orig_mtime {
            dst.set_modified(t).map_err(|e| e.to_string())?;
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
pub(super) fn run_unmounted_raw_repair(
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
    use std::os::unix::fs::{symlink, PermissionsExt};

    fn has_temp_refresh_files(dir: &Path) -> bool {
        std::fs::read_dir(dir)
            .unwrap()
            .filter_map(Result::ok)
            .any(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with(".sentinel-refresh-")
            })
    }

    #[test]
    fn rewrite_file_atomic_preserves_content_and_mode_on_new_inode() {
        let dir = tempfile::tempdir().unwrap();
        let file_path = dir.path().join("sample.bin");
        let payload = b"ssd-sentinel atomic rewrite test payload";
        std::fs::write(&file_path, payload).unwrap();
        std::fs::set_permissions(&file_path, std::fs::Permissions::from_mode(0o640)).unwrap();

        let before_meta = std::fs::symlink_metadata(&file_path).unwrap();
        let copied = rewrite_file_atomic(&file_path, &before_meta).unwrap();
        assert_eq!(copied, payload.len() as u64);

        let after_meta = std::fs::symlink_metadata(&file_path).unwrap();
        assert_ne!(after_meta.ino(), before_meta.ino());
        assert_eq!(after_meta.permissions().mode() & 0o777, 0o640);
        assert_eq!(std::fs::read(&file_path).unwrap(), payload);
        assert!(!has_temp_refresh_files(dir.path()));
    }

    #[test]
    fn rewrite_file_atomic_preserves_modification_time() {
        let dir = tempfile::tempdir().unwrap();
        let file_path = dir.path().join("old.dat");
        std::fs::write(&file_path, b"unchanged payload").unwrap();
        let old = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1_500_000_000);
        std::fs::File::options()
            .write(true)
            .open(&file_path)
            .unwrap()
            .set_modified(old)
            .unwrap();

        let before_meta = std::fs::symlink_metadata(&file_path).unwrap();
        assert_eq!(before_meta.modified().unwrap(), old);
        rewrite_file_atomic(&file_path, &before_meta).unwrap();

        let after_meta = std::fs::symlink_metadata(&file_path).unwrap();
        assert_ne!(after_meta.ino(), before_meta.ino());
        assert_eq!(
            after_meta.modified().unwrap(),
            old,
            "a sector refresh must not change the file's mtime"
        );
    }

    #[test]
    fn rewrite_file_atomic_rejects_symlink_and_cleans_up_temp() {
        let dir = tempfile::tempdir().unwrap();
        let real_path = dir.path().join("real.txt");
        let link_path = dir.path().join("link.txt");
        std::fs::write(&real_path, b"target data").unwrap();
        symlink(&real_path, &link_path).unwrap();

        let meta = std::fs::metadata(&real_path).unwrap();
        assert!(rewrite_file_atomic(&link_path, &meta).is_err());
        assert!(!has_temp_refresh_files(dir.path()));
    }

    #[test]
    fn rewrite_file_atomic_aborts_on_concurrent_modification() {
        let dir = tempfile::tempdir().unwrap();
        let file_path = dir.path().join("concurrent.dat");
        std::fs::write(&file_path, b"initial").unwrap();
        let stale_meta = std::fs::symlink_metadata(&file_path).unwrap();

        let newer = b"updated concurrent bytes";
        std::fs::write(&file_path, newer).unwrap();

        let err = rewrite_file_atomic(&file_path, &stale_meta).unwrap_err();
        assert!(err.contains("File changed concurrently"), "err: {err}");
        assert_eq!(std::fs::read(&file_path).unwrap(), newer);
        assert!(!has_temp_refresh_files(dir.path()));
    }
}
