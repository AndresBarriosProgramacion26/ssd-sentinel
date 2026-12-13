//! Linux physical surface scan and targeted/unmounted sector repair orchestration.

use super::ntfs_map::{ClusterOwner, NtfsMapSummary, NtfsVolumeMap};
use super::*;
use crate::linux_priv::{self, HelperOp};
use std::os::unix::fs::MetadataExt;

mod mapping;
mod reader;
mod repair;
use mapping::*;
use reader::*;
use repair::*;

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
