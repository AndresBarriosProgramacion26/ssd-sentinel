use super::zbr::ZbrZonePoint;
#[cfg(target_os = "linux")]
use crate::core::{lock, Core};
use crate::{
    jobs::BLOCKS,
    surface_triage::{self, Target},
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::Path;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SavedZonePoint {
    pub index: usize,
    pub mb_s: Option<f64>,
    pub status: String,
}

impl From<&ZbrZonePoint> for SavedZonePoint {
    fn from(z: &ZbrZonePoint) -> Self {
        Self {
            index: z.index,
            mb_s: z.mb_s,
            status: z.status.to_owned(),
        }
    }
}

#[cfg(any(windows, target_os = "linux", test))]
pub(super) fn zone_status_str(s: &str) -> &'static str {
    match s {
        "fast" => "fast",
        "normal" => "normal",
        "slow" => "slow",
        "warning" => "warning",
        "bad" => "bad",
        _ => "normal",
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SurfaceCheckpoint {
    pub disk_id: String,
    pub disk_bytes: u64,
    pub letter: String,
    pub next_zone: usize,
    pub total_zones: usize,
    pub done_bytes: u64,
    #[serde(default)]
    pub elapsed_seconds: f64,
    pub zones: Vec<SavedZonePoint>,
    pub blocks: Vec<Value>,
    pub targets: Vec<Target>,
    pub bad_lbas: Vec<Value>,
    pub bad_byte_offsets: Vec<u64>,
    pub slow_chunks_total: u64,
    #[serde(default)]
    pub transient_slow: u64,
    pub error_chunks: u64,
    pub unreadable_bytes: u64,
    pub micro_probed_sectors: u64,
    #[serde(default)]
    pub thermal_pauses: u64,
    pub lat_base: surface_triage::LatencyBaseline,
    #[serde(default)]
    pub updated_at: String,
}

/// Lightweight UI summary of a stored `surface_checkpoints` row.
pub fn checkpoint_summary(checkpoint: &Value) -> Value {
    let next_zone = checkpoint["next_zone"].as_u64().unwrap_or(0);
    let total_zones = checkpoint["total_zones"]
        .as_u64()
        .unwrap_or(BLOCKS as u64)
        .max(1);
    let disk_bytes = checkpoint["disk_bytes"].as_u64().unwrap_or(0);
    let done_bytes = checkpoint["done_bytes"].as_u64().unwrap_or(0);
    let progress_percent = done_bytes
        .saturating_mul(100)
        .checked_div(disk_bytes)
        .unwrap_or_else(|| next_zone.saturating_mul(100) / total_zones)
        .min(99);
    let targets_count = checkpoint["targets"].as_array().map_or(0, Vec::len);
    json!({
        "disk_id": checkpoint["disk_id"],
        "letter": checkpoint["letter"],
        "next_zone": next_zone,
        "total_zones": total_zones,
        "progress_percent": progress_percent,
        "done_bytes": done_bytes,
        "disk_bytes": disk_bytes,
        "elapsed_seconds": checkpoint["elapsed_seconds"].as_f64().unwrap_or(0.0),
        "slow_chunks": checkpoint["slow_chunks_total"].as_u64().unwrap_or(0),
        "error_chunks": checkpoint["error_chunks"].as_u64().unwrap_or(0),
        "targets_count": targets_count,
        "updated_at": checkpoint["updated_at"]
    })
}

/// Legacy WAL undo journal removed in v1.7.0 (pinpoint repair uses crash-safe NTFS
/// `FSCTL_MOVE_FILE` without in-place user data overwrites); kept as minimal no-op
/// for startup compatibility until `core.rs` drops the call.
pub fn recover_if_needed(_data_dir: &Path) -> Result<Option<String>, String> {
    Ok(None)
}

#[cfg(target_os = "linux")]
pub(super) type ScanMap = (Vec<Target>, String, Value, Option<f64>);

#[cfg(target_os = "linux")]
pub(super) fn load_latest_full_scan(core: &Core, disk_id: &str) -> Result<ScanMap, String> {
    let jobs = lock(&core.store).jobs("surface", Some(disk_id))?;
    for j in jobs.as_array().into_iter().flatten() {
        let rs = &j["repair_summary"];
        if j["options"]["mode"] == "physical_scan"
            && j["status"] == "completed"
            && (rs["full_surface"] == true || rs["range_scan"] == true)
        {
            let targets: Vec<Target> =
                serde_json::from_value(rs["targets"].clone()).unwrap_or_default();
            return Ok((
                targets,
                j["finished_at"].as_str().unwrap_or("").to_string(),
                rs["zbr_profile"].clone(),
                rs["slow_threshold_ms"].as_f64(),
            ));
        }
    }
    Err("Önce “Tam yüzey taraması” yapın. Onarım, taramanın bulduğu bozuk ve yavaş sektörleri nokta atışı hedefler.".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zone_status_and_checkpoint_summary_handle_fallbacks_and_caps() {
        assert_eq!(zone_status_str("fast"), "fast");
        assert_eq!(zone_status_str("bad"), "bad");
        assert_eq!(zone_status_str("unknown"), "normal");

        let cap = json!({
            "disk_id": "d1",
            "letter": "C",
            "next_zone": 100,
            "total_zones": 100,
            "done_bytes": 1000,
            "disk_bytes": 1000,
            "slow_chunks_total": 3,
            "error_chunks": 1,
            "targets": [{"id": 1}]
        });
        let s = checkpoint_summary(&cap);
        assert_eq!(s["progress_percent"], 99);
        assert_eq!(s["targets_count"], 1);
        assert_eq!(s["slow_chunks"], 3);

        let fallback = json!({
            "next_zone": 25,
            "total_zones": 50,
            "done_bytes": 0,
            "disk_bytes": 0
        });
        assert_eq!(checkpoint_summary(&fallback)["progress_percent"], 50);
        assert_eq!(recover_if_needed(Path::new(".")).unwrap(), None);
    }
}
