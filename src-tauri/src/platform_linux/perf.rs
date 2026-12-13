//! `/proc/diskstats` and sysfs throughput/queue-depth performance sampling on Linux.

use super::parsers::{is_physical_block_name, parse_diskstats_str};
use super::{monotonic_ns, read_u64};
use crate::process;
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    fs,
    sync::atomic::{AtomicBool, Ordering},
};

pub fn performance(previous: &mut Value, cancel: &AtomicBool) -> Result<Value, String> {
    if cancel.load(Ordering::SeqCst) {
        return Err(process::CANCELLED.into());
    }
    let stats_txt = fs::read_to_string("/proc/diskstats")
        .map_err(|e| format!("/proc/diskstats okunamadı: {e}"))?;
    let rows = parse_diskstats_str(&stats_txt);
    let now_ns = monotonic_ns();
    let prev_ns = previous["timestamp_ns"].as_u64();

    let mut phys_names: Vec<String> = Vec::new();
    if let Ok(entries) = fs::read_dir("/sys/block") {
        for entry in entries.filter_map(Result::ok) {
            let name = entry.file_name().to_string_lossy().into_owned();
            if is_physical_block_name(&name)
                && read_u64(&entry.path().join("size")).unwrap_or(0) > 0
            {
                phys_names.push(name);
            }
        }
    }
    phys_names.sort();
    let phys_index: HashMap<String, usize> = phys_names
        .iter()
        .enumerate()
        .map(|(i, n)| (n.clone(), i))
        .collect();

    let mut raw_disks = Vec::new();
    let mut out_disks = Vec::new();
    for row in rows {
        let Some(&disk_num) = phys_index.get(&row.name) else {
            continue;
        };
        let curr_raw = json!({
            "number": disk_num as u64,
            "name": row.name,
            "reads_completed": row.reads_completed,
            "sectors_read": row.sectors_read,
            "ms_reading": row.ms_reading,
            "writes_completed": row.writes_completed,
            "sectors_written": row.sectors_written,
            "ms_writing": row.ms_writing,
            "ms_doing_io": row.ms_doing_io,
            "queue_length": row.ios_in_progress,
        });
        let old = previous["disks"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|r| r["name"] == row.name);

        let (read_bps, write_bps, read_iops, write_iops, busy_percent, read_lat, write_lat) =
            if let (Some(old), Some(p_ns)) = (old, prev_ns) {
                let dt_ns = now_ns.saturating_sub(p_ns);
                if dt_ns > 0 {
                    let dt = dt_ns as f64 / 1_000_000_000.0;
                    let dt_ms = dt_ns as f64 / 1_000_000.0;
                    let d_reads = row
                        .reads_completed
                        .saturating_sub(old["reads_completed"].as_u64().unwrap_or(0));
                    let d_writes = row
                        .writes_completed
                        .saturating_sub(old["writes_completed"].as_u64().unwrap_or(0));
                    let d_sec_r = row
                        .sectors_read
                        .saturating_sub(old["sectors_read"].as_u64().unwrap_or(0));
                    let d_sec_w = row
                        .sectors_written
                        .saturating_sub(old["sectors_written"].as_u64().unwrap_or(0));
                    let d_ms_r = row
                        .ms_reading
                        .saturating_sub(old["ms_reading"].as_u64().unwrap_or(0));
                    let d_ms_w = row
                        .ms_writing
                        .saturating_sub(old["ms_writing"].as_u64().unwrap_or(0));
                    let d_busy_ms = row
                        .ms_doing_io
                        .saturating_sub(old["ms_doing_io"].as_u64().unwrap_or(0));
                    let r_lat = (d_reads > 0).then(|| d_ms_r as f64 / d_reads as f64);
                    let w_lat = (d_writes > 0).then(|| d_ms_w as f64 / d_writes as f64);
                    let busy = ((d_busy_ms as f64 / dt_ms) * 100.0).clamp(0.0, 100.0);
                    (
                        (d_sec_r as f64) * 512.0 / dt,
                        (d_sec_w as f64) * 512.0 / dt,
                        d_reads as f64 / dt,
                        d_writes as f64 / dt,
                        busy,
                        r_lat,
                        w_lat,
                    )
                } else {
                    (0.0, 0.0, 0.0, 0.0, 0.0, None, None)
                }
            } else {
                (0.0, 0.0, 0.0, 0.0, 0.0, None, None)
            };

        raw_disks.push(curr_raw);
        out_disks.push(json!({
            "number": disk_num as u64,
            "name": row.name,
            "read_bps": read_bps,
            "write_bps": write_bps,
            "read_iops": read_iops,
            "write_iops": write_iops,
            "read_latency_ms": read_lat,
            "write_latency_ms": write_lat,
            "busy_percent": busy_percent,
            "queue_length": row.ios_in_progress,
        }));
    }

    *previous = json!({
        "timestamp_ns": now_ns,
        "disks": raw_disks
    });
    Ok(json!({ "disks": out_disks, "error": null }))
}
