//! Raw LBA zone surface diagnostics, pinpoint sector refresh/relocation, and bad-zone isolation
//! with checkpoint resumption and default read-only guard enforcement.

#[cfg(windows)]
use crate::surface_triage::Action;
use crate::{
    core::{lock, Core, JobRequest},
    jobs::{add_block, cancelled, classify, phase_bi, OwnedArea, BLOCKS},
    model::Disk,
    platform, process,
    surface_triage::{self, Target, TargetKind},
};
mod checkpoint;
#[cfg(any(target_os = "linux", test))]
pub mod ntfs_map;
mod quarantine;
mod watchdog;
mod zbr;

#[cfg(target_os = "linux")]
use checkpoint::load_latest_full_scan;
#[cfg(any(windows, target_os = "linux", test))]
use checkpoint::zone_status_str;
pub use checkpoint::{checkpoint_summary, recover_if_needed, SavedZonePoint, SurfaceCheckpoint};
pub use quarantine::{quarantine_dir, release_quarantine_vault};
use serde_json::{json, Value};
#[cfg(windows)]
use std::sync::atomic::Ordering;
use std::{
    path::Path,
    time::{Duration, Instant},
};
#[cfg(any(windows, target_os = "linux"))]
use watchdog::{check_thermal_and_cascade, poll_smart_snapshot, SLOW_LBA_MS};
pub use watchdog::{evaluate_watchdog, fmt_eta, fmt_eta_lang, SmartSnapshot, WatchdogDecision};
pub use zbr::{compute_zbr_profile, pin_verify_limit_ms, ZbrZonePoint};

pub(crate) fn run(
    core: &Core,
    request: &JobRequest,
    disk: &Disk,
    root: &Path,
    area: &mut Option<OwnedArea>,
) -> Result<(), String> {
    let mode = request.options["mode"].as_str().unwrap_or("physical_scan");
    if !platform::is_admin() {
        return Err(core
            .t(
                "Fiziksel yüzey tarama ve kurtarma işlemleri yönetici yetkisi gerektirir.",
                "Physical surface scan and recovery operations require administrator rights.",
            )
            .into());
    }
    match mode {
        "physical_scan" => {
            #[cfg(windows)]
            {
                win::run_physical_scan(core, request, disk, root)
            }
            #[cfg(target_os = "linux")]
            {
                linux_surface::run_physical_scan(core, request, disk, root)
            }
            #[cfg(not(any(windows, target_os = "linux")))]
            {
                let _ = (core, request, disk, root);
                Err("Fiziksel LBA taraması bu platformda desteklenmiyor.".into())
            }
        }
        "magnetic_refresh" | "bad_zone_isolate" => {
            let isolate = mode == "bad_zone_isolate";
            if isolate && disk.kind != "HDD" {
                return Err(
                    "Ölü bölge kapatma yalnız mekanik HDD'lerde desteklenir; SSD'ler bozuk hücreleri kendisi değiştirir."
                        .into(),
                );
            }
            let _ = area;
            #[cfg(windows)]
            {
                win::run_targeted_repair(core, request, disk, root, isolate)
            }
            #[cfg(target_os = "linux")]
            {
                linux_surface::run_targeted_repair(core, request, disk, root, isolate)
            }
            #[cfg(not(any(windows, target_os = "linux")))]
            {
                let _ = (core, request, disk, root);
                Err("Nokta atışı onarım bu platformda desteklenmiyor.".into())
            }
        }
        _ => Err("Desteklenmeyen yüzey onarım modu.".into()),
    }
}

#[cfg(windows)]
mod win;

#[cfg(target_os = "linux")]
mod linux_surface;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pin_verify_limit_quarantines_weak_4k_sectors_and_scales_smoothly() {
        // 4 KiB on a standard 80 ms/MiB HDD: strict 36 ms limit, so a 60 ms sector is Quarantined.
        let lim_4k = pin_verify_limit_ms(80.0, 4096);
        assert!((lim_4k - 36.0).abs() < 1e-6, "lim_4k={lim_4k}");
        assert!(
            60.0 > lim_4k,
            "Weak 60 ms 4K sector must exceed verify limit"
        );

        // Even on a slow 150 ms/MiB USB HDD, 4K limit caps at 45 ms so 60 ms is still Quarantined.
        assert!((pin_verify_limit_ms(150.0, 4096) - 45.0).abs() < 1e-6);
        assert!(60.0 > pin_verify_limit_ms(150.0, 4096));

        // 128 KiB stays at small limit; 576 KiB (midpoint) interpolates; 1 MiB equals base; 4 MiB scales 4x.
        assert!((pin_verify_limit_ms(80.0, 128 * 1024) - 36.0).abs() < 1e-6);
        assert!((pin_verify_limit_ms(80.0, 576 * 1024) - 58.0).abs() < 1e-6);
        assert!((pin_verify_limit_ms(80.0, 1_048_576) - 80.0).abs() < 1e-6);
        assert!((pin_verify_limit_ms(80.0, 4 * 1_048_576) - 320.0).abs() < 1e-6);

        // Floor clamp for fast drives, and monotonic across all sizes.
        assert!((pin_verify_limit_ms(30.0, 4096) - 18.0).abs() < 1e-6);
        let sizes = [
            4096, 65_536, 131_072, 262_144, 524_288, 1_048_576, 2_097_152,
        ];
        for pair in sizes.windows(2) {
            assert!(pin_verify_limit_ms(80.0, pair[0]) <= pin_verify_limit_ms(80.0, pair[1]));
        }
        // Invalid threshold falls back safely to SLOW_LBA_MS (80 ms).
        assert!((pin_verify_limit_ms(f64::NAN, 4096) - 36.0).abs() < 1e-6);
    }

    #[test]
    fn surface_checkpoint_roundtrip_with_store_and_summary() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = crate::store::Store::open(&dir.path().join("scan.sqlite3")).unwrap();
        let mut base = surface_triage::LatencyBaseline::new();
        for _ in 0..300 {
            base.push(9.5);
        }
        let cp = SurfaceCheckpoint {
            disk_id: "723ba7cbb815e46c1c2a90a8".into(),
            disk_bytes: 1_000_000_000_000,
            letter: "D".into(),
            next_zone: 45,
            total_zones: BLOCKS,
            done_bytes: 225_000_000_000,
            elapsed_seconds: 312.5,
            zones: (0..45)
                .map(|idx| SavedZonePoint {
                    index: idx,
                    mb_s: Some(150.0),
                    status: "normal".into(),
                })
                .collect(),
            blocks: vec![json!({"index": 0, "status": "normal", "latency_ms": 9.5})],
            targets: vec![Target {
                offset: 100 * 1024 * 1024,
                len: 4096,
                kind: TargetKind::WeakSector,
                latency_ms: Some(92.0),
            }],
            bad_lbas: vec![json!({"lba": 204800, "offset_bytes": 104_857_600u64})],
            bad_byte_offsets: vec![104_857_600],
            slow_chunks_total: 3,
            transient_slow: 1,
            error_chunks: 1,
            unreadable_bytes: 4096,
            micro_probed_sectors: 256,
            thermal_pauses: 0,
            lat_base: base.clone(),
            updated_at: String::new(),
        };
        let encoded = serde_json::to_value(&cp).unwrap();
        store
            .save_surface_checkpoint(&cp.disk_id, &encoded)
            .unwrap();

        let stored = store.get_surface_checkpoint(&cp.disk_id).unwrap().unwrap();
        let summary = checkpoint_summary(&stored);
        assert_eq!(summary["disk_id"], cp.disk_id);
        assert_eq!(summary["letter"], "D");
        assert_eq!(summary["next_zone"], 45);
        assert_eq!(summary["total_zones"], BLOCKS);
        assert_eq!(summary["progress_percent"], 22);
        assert_eq!(summary["targets_count"], 1);
        assert_eq!(summary["slow_chunks"], 3);
        assert_eq!(summary["error_chunks"], 1);
        assert!(summary["updated_at"]
            .as_str()
            .is_some_and(|s| !s.is_empty()));

        let decoded: SurfaceCheckpoint = serde_json::from_value(stored).unwrap();
        assert_eq!(decoded.lat_base, base);
        assert_eq!(decoded.targets.len(), 1);
        assert_eq!(zone_status_str(&decoded.zones[0].status), "normal");

        store.clear_surface_checkpoint(&cp.disk_id).unwrap();
        assert!(store.get_surface_checkpoint(&cp.disk_id).unwrap().is_none());
    }

    #[test]
    fn eta_text_is_human_turkish() {
        assert_eq!(fmt_eta(12.0), "<1 dk");
        assert_eq!(fmt_eta(f64::NAN), "<1 dk");
        assert_eq!(fmt_eta(4.0 * 60.0), "~4 dk");
        assert_eq!(fmt_eta(2.0 * 3600.0 + 5.0 * 60.0), "~2 sa 05 dk");
    }

    #[test]
    fn thermal_and_cascade_watchdog_throttles_heat_and_aborts_platter_cascade() {
        let base = SmartSnapshot {
            health_percent: Some(95),
            temperature_c: Some(40.0),
            reallocated_5: 2,
            pending_197: 1,
            uncorrectable_198: 0,
            nvme_media_errors: 0,
            nvme_critical_warning: 0,
        };
        assert_eq!(
            evaluate_watchdog(
                &base,
                &SmartSnapshot {
                    temperature_c: Some(46.0),
                    ..base.clone()
                }
            ),
            WatchdogDecision::Continue
        );
        assert_eq!(
            evaluate_watchdog(
                &base,
                &SmartSnapshot {
                    temperature_c: Some(53.0),
                    ..base.clone()
                }
            ),
            WatchdogDecision::CoolDown { temp_c: 53.0 }
        );
        assert_eq!(
            evaluate_watchdog(
                &base,
                &SmartSnapshot {
                    reallocated_5: 10,
                    ..base.clone()
                }
            ),
            WatchdogDecision::AbortCascade {
                delta_reallocated: 8
            }
        );
    }

    #[test]
    fn zbr_profiler_detects_outer_inner_drop_and_tail_degradation() {
        let mut zones = Vec::new();
        for i in 0..200 {
            let speed = if i < 20 {
                190.0
            } else if i >= 180 {
                95.0
            } else {
                140.0
            };
            let status = if (185..190).contains(&i) {
                "warning"
            } else {
                "normal"
            };
            zones.push(ZbrZonePoint {
                index: i,
                mb_s: Some(speed),
                status,
            });
        }
        let zbr = compute_zbr_profile(&zones);
        assert_eq!(zbr["outer_mb_s"], 190.0);
        assert_eq!(zbr["inner_mb_s"], 95.0);
        assert_eq!(zbr["drop_percent"], 50.0);
        assert_eq!(zbr["tail_degraded"], true);
        assert_eq!(zbr["suggested_tail_guard_pct"], 10);
    }

    #[test]
    fn quarantine_vault_lifecycle_creates_and_releases_cleanly_in_tempdir() {
        let root = tempfile::tempdir().unwrap();
        let qdir = quarantine_dir(root.path());
        std::fs::create_dir_all(&qdir).unwrap();
        let shield = qdir.join("qzone_000.qbin");
        std::fs::write(&shield, vec![0xFFu8; 4096]).unwrap();
        #[cfg(windows)]
        {
            let w: Vec<u16> = shield
                .to_string_lossy()
                .encode_utf16()
                .chain(Some(0))
                .collect();
            unsafe {
                windows_sys::Win32::Storage::FileSystem::SetFileAttributesW(
                    w.as_ptr(),
                    windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_READONLY
                        | windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_HIDDEN
                        | windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_SYSTEM,
                );
            }
        }
        let removed = release_quarantine_vault(root.path()).unwrap();
        assert_eq!(removed, 1);
        assert!(!qdir.exists());
    }
}
