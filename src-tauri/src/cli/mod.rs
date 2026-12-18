//! Cross-platform headless CLI dispatcher (`--cli <SUBCOMMAND>` / `ssd-sentinel-cli`)
//! sharing the core safety model, ephemeral write-unlock guards, and snapshot replay mode.

use crate::{
    core::{Config, Core, JobRequest},
    dev_workspace, exporter, monitor, paths, platform, report, space_map, tiering,
};
mod args;

use args::positional_args;
pub(crate) use args::{
    find_flag_value, has_flag, parse_byte_size_flag, parse_check_thresholds, parse_u64_flag,
};
pub use args::{parse_byte_size, print_help, CliCommon};
use serde_json::{json, Value};
use std::{
    fs,
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
};

static REPLAY_DIR_SEQ: AtomicU64 = AtomicU64::new(0);

pub(crate) struct ReplayDirGuard(Option<tempfile::TempDir>);

impl Drop for ReplayDirGuard {
    fn drop(&mut self) {
        let _ = self.0.take();
    }
}

struct EphemeralWriteUnlock<'a> {
    core: &'a Core,
    prev: bool,
}

impl<'a> EphemeralWriteUnlock<'a> {
    fn acquire(core: &'a Core) -> Self {
        let prev = core.read_only_guard.swap(false, Ordering::SeqCst);
        Self { core, prev }
    }
}

impl Drop for EphemeralWriteUnlock<'_> {
    fn drop(&mut self) {
        self.core.read_only_guard.store(self.prev, Ordering::SeqCst);
    }
}

fn resolve_cli_data_dir(
    snapshot_dir: Option<&PathBuf>,
    explicit_data_dir: Option<PathBuf>,
    portable_flag: bool,
) -> (PathBuf, bool, bool) {
    let exe_dir = paths::current_exe_dir();
    let env_portable = std::env::var("SSD_SENTINEL_PORTABLE").ok();
    if snapshot_dir.is_some() && explicit_data_dir.is_none() {
        let seq = REPLAY_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "ssd-sentinel-cli-replay-{}-{seq}",
            std::process::id()
        ));
        return (dir, true, false);
    }
    let default_local = paths::default_user_data_dir();
    match paths::resolve_storage_paths(
        exe_dir.as_deref(),
        Some(&default_local),
        explicit_data_dir,
        portable_flag,
        env_portable.as_deref(),
        None,
    ) {
        Ok(resolved) => (resolved.data_dir, false, resolved.portable),
        Err(_) => (default_local, false, false),
    }
}

pub(crate) fn build_core(
    snapshot_dir: Option<PathBuf>,
    explicit_data_dir: Option<PathBuf>,
    explicit_smartctl: Option<PathBuf>,
    portable_flag: bool,
) -> Result<(std::sync::Arc<Core>, ReplayDirGuard), String> {
    if explicit_smartctl.is_some() && platform::is_admin() {
        return Err(
            "Custom --smartctl path is disabled when running with elevated privileges.".into(),
        );
    }
    let (data_dir, cleanup, is_portable) = if snapshot_dir.is_some() && explicit_data_dir.is_none()
    {
        let tmp = tempfile::Builder::new()
            .prefix("ssd-sentinel-cli-replay-")
            .tempdir()
            .map_err(|e| format!("data_dir: {e}"))?;
        let p = tmp.path().to_path_buf();
        (p, ReplayDirGuard(Some(tmp)), false)
    } else {
        let (dir, _, is_p) =
            resolve_cli_data_dir(snapshot_dir.as_ref(), explicit_data_dir, portable_flag);
        fs::create_dir_all(&dir).map_err(|e| format!("data_dir: {e}"))?;
        (dir, ReplayDirGuard(None), is_p)
    };
    let core = Core::new(Config {
        smartctl: paths::resolve_smartctl(explicit_smartctl, None, None),
        data_dir,
        snapshot_dir,
    })?;
    core.set_portable(is_portable);
    let _ = core.refresh_now();
    Ok((core, cleanup))
}

pub fn evaluate_health_check(
    state: &Value,
    warn_temp: f64,
    crit_temp: f64,
    min_health: f64,
) -> (i32, Value) {
    let stale = state["stale"].as_bool().unwrap_or(false);
    let disks = state["disks"].as_array().cloned().unwrap_or_default();
    let mut max_sev = i32::from(stale || disks.is_empty()) * 2;
    let mut drives = Vec::with_capacity(disks.len());

    for d in &disks {
        let id = d["id"].as_str().unwrap_or("");
        let model = d["model"].as_str().unwrap_or("Unknown");
        let device = d["device"].as_str().unwrap_or("");
        let kind = d["type"].as_str().unwrap_or("Unknown");
        let read_incomplete = d["read_incomplete"].as_bool().unwrap_or(false);
        let health_status = d["health"]["status"].as_str().unwrap_or("unknown");
        let health_pct = d["health"]["percent"].as_f64();
        let temp_c = d["metrics"]["temperature_c"].as_f64();

        let mut sev = 0;
        let mut reasons = Vec::new();
        if matches!(health_status, "critical" | "failing") {
            sev = sev.max(2);
            reasons.push(format!("health_status={health_status}"));
        }
        if let Some(t) = temp_c {
            if t >= crit_temp {
                sev = sev.max(2);
                reasons.push(format!("temp {t}C >= crit {crit_temp}C"));
            } else if t >= warn_temp {
                sev = sev.max(1);
                reasons.push(format!("temp {t}C >= warn {warn_temp}C"));
            }
        }
        if read_incomplete {
            sev = sev.max(1);
            reasons.push("smart_read_incomplete".into());
        }
        if matches!(health_status, "warning" | "unknown") {
            sev = sev.max(1);
            reasons.push(format!("health_status={health_status}"));
        }
        if let Some(p) = health_pct {
            if p < min_health {
                sev = sev.max(1);
                reasons.push(format!("health {p}% < min {min_health}%"));
            }
        }
        max_sev = max_sev.max(sev);
        let status = match sev {
            2 => "critical",
            1 => "warning",
            _ => "ok",
        };
        drives.push(json!({
            "id": id,
            "model": model,
            "device": device,
            "type": kind,
            "status": status,
            "health_status": health_status,
            "health_percent": health_pct,
            "temperature_c": temp_c,
            "read_incomplete": read_incomplete,
            "reasons": reasons,
        }));
    }

    let overall_status = match max_sev {
        2 => "critical",
        1 => "warning",
        _ => "ok",
    };
    let report = json!({
        "status": overall_status,
        "exit_code": max_sev,
        "stale": stale,
        "thresholds": {
            "warn_temp_c": warn_temp,
            "crit_temp_c": crit_temp,
            "min_health_percent": min_health,
        },
        "drives": drives,
    });
    (max_sev, report)
}

pub fn run(args: &[String]) -> i32 {
    if args.is_empty() || has_flag(args, "--help") || has_flag(args, "-h") {
        print_help();
        return 0;
    }
    if has_flag(args, "--version") || has_flag(args, "-V") {
        println!("ssd-sentinel {}", env!("CARGO_PKG_VERSION"));
        return 0;
    }

    let pos = positional_args(args);
    let Some(sub) = pos.first().map(String::as_str) else {
        print_help();
        return 2;
    };
    let flag_err_code = if sub == "check" { 3 } else { 2 };

    let json_mode = has_flag(args, "--json");
    let redact = has_flag(args, "--redact");
    let confirm = has_flag(args, "--confirm");
    let portable_flag = has_flag(args, "--portable");
    let snap = match find_flag_value(args, "--snapshot-dir") {
        Ok(s) => s.map(PathBuf::from),
        Err(e) => {
            eprintln!("{e}");
            return flag_err_code;
        }
    };
    let explicit_data_dir = match find_flag_value(args, "--data-dir") {
        Ok(s) => s.map(PathBuf::from),
        Err(e) => {
            eprintln!("{e}");
            return flag_err_code;
        }
    };
    let explicit_smartctl = match find_flag_value(args, "--smartctl") {
        Ok(s) => s.map(PathBuf::from),
        Err(e) => {
            eprintln!("{e}");
            return flag_err_code;
        }
    };
    let size_mib: u64 = match find_flag_value(args, "--size-mib") {
        Ok(Some(v)) => match v.parse() {
            Ok(n) if matches!(n, 256 | 1024 | 4096) => n,
            Ok(_) => {
                eprintln!("--size-mib must be 256, 1024, or 4096");
                return flag_err_code;
            }
            Err(_) => {
                eprintln!("Invalid --size-mib value: {v}");
                return flag_err_code;
            }
        },
        Ok(None) => 256,
        Err(e) => {
            eprintln!("{e}");
            return flag_err_code;
        }
    };
    let check_thresholds = if sub == "check" {
        match parse_check_thresholds(args) {
            Ok(t) => Some(t),
            Err(e) => {
                if json_mode {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&json!({
                            "status": "error",
                            "exit_code": 3,
                            "error": e,
                        }))
                        .unwrap_or_default()
                    );
                } else {
                    eprintln!("ERROR: {e}");
                }
                return 3;
            }
        }
    } else {
        None
    };

    let mut code = 0;
    let mut temp_cleanup: Option<ReplayDirGuard> = None;

    match sub {
        "watch" => {
            let common = CliCommon {
                snapshot_dir: snap,
                data_dir: explicit_data_dir,
                smartctl: explicit_smartctl,
                portable: portable_flag,
                json: json_mode,
            };
            code = monitor::run_watch(&common, args);
        }
        "exporter" => {
            let common = CliCommon {
                snapshot_dir: snap,
                data_dir: explicit_data_dir,
                smartctl: explicit_smartctl,
                portable: portable_flag,
                json: json_mode,
            };
            code = exporter::run_exporter(&common, args);
        }
        "perf" => {
            let mut prev = Value::Null;
            match platform::performance(&mut prev, &std::sync::atomic::AtomicBool::new(false)) {
                Ok(v) => {
                    if json_mode {
                        println!("{}", serde_json::to_string_pretty(&v).unwrap_or_default());
                    } else {
                        for d in v["disks"].as_array().into_iter().flatten() {
                            println!(
                                "{}: read {:.1} MB/s · write {:.1} MB/s · IOPS {:.0} · queue {}",
                                d["device"].as_str().unwrap_or("—"),
                                d["read_mb_s"].as_f64().unwrap_or(0.0),
                                d["write_mb_s"].as_f64().unwrap_or(0.0),
                                d["iops"].as_f64().unwrap_or(0.0),
                                d["queue_depth"].as_u64().unwrap_or(0),
                            );
                        }
                    }
                }
                Err(e) => {
                    eprintln!("perf failed: {e}");
                    code = 1;
                }
            }
        }
        "space" => {
            let path_opt = match find_flag_value(args, "--path") {
                Ok(v) => v,
                Err(e) => {
                    eprintln!("{e}");
                    return 2;
                }
            };
            let target = path_opt
                .as_deref()
                .or_else(|| pos.get(1).map(String::as_str))
                .unwrap_or(".");
            let depth = match parse_u64_flag(args, "--depth", 3) {
                Ok(n) if n >= 1 => usize::try_from(n).unwrap_or(64),
                Ok(_) => {
                    eprintln!("--depth must be >= 1");
                    return 2;
                }
                Err(e) => {
                    eprintln!("{e}");
                    return 2;
                }
            };
            let top = match parse_u64_flag(args, "--top", 15) {
                Ok(n) if n >= 1 => usize::try_from(n).unwrap_or(256),
                Ok(_) => {
                    eprintln!("--top must be >= 1");
                    return 2;
                }
                Err(e) => {
                    eprintln!("{e}");
                    return 2;
                }
            };
            let same_fs = has_flag(args, "--same-fs");
            let min_file_bytes = match parse_byte_size_flag(args, "--min-size") {
                Ok(v) => v,
                Err(e) => {
                    eprintln!("{e}");
                    return 2;
                }
            };
            let category_filter = match find_flag_value(args, "--category") {
                Ok(Some(raw)) => match space_map::normalize_category_filter(&raw) {
                    Ok(norm) => Some(norm),
                    Err(e) => {
                        eprintln!("{e}");
                        return 2;
                    }
                },
                Ok(None) => None,
                Err(e) => {
                    eprintln!("{e}");
                    return 2;
                }
            };
            match space_map::analyze_space(
                std::path::Path::new(target),
                space_map::SpaceScanOptions {
                    max_depth: depth,
                    top_limit: top,
                    same_filesystem: same_fs,
                    min_file_bytes,
                    category_filter,
                    ..Default::default()
                },
            ) {
                Ok(report) => {
                    if json_mode {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&report).unwrap_or_default()
                        );
                    } else {
                        print!("{}", space_map::format_text_report(&report));
                    }
                }
                Err(e) => {
                    eprintln!("space breakdown failed: {e}");
                    code = 1;
                }
            }
        }
        "dev" => {
            let target = pos.get(1).map(String::as_str).unwrap_or(".");
            let root = PathBuf::from(target);
            if !root.exists() {
                eprintln!("Path does not exist: {target}");
                code = 1;
            } else {
                let projs = dev_workspace::scan_directory_projects(&root);
                let total_bytes: u64 = projs.iter().map(|p| p.artifact_bytes).sum();
                let out = json!({
                    "root": target,
                    "projects": projs.len(),
                    "reclaimable_bytes": total_bytes,
                    "items": projs,
                });
                if json_mode {
                    println!("{}", serde_json::to_string_pretty(&out).unwrap_or_default());
                } else {
                    println!(
                        "{}: {} project(s), {} reclaimable bytes",
                        target, out["projects"], out["reclaimable_bytes"]
                    );
                }
            }
        }
        "status" | "check" | "smart" | "report" | "tier" | "bench" | "surface" => {
            let (core, cleanup) =
                match build_core(snap, explicit_data_dir, explicit_smartctl, portable_flag) {
                    Ok(pair) => pair,
                    Err(e) => {
                        if sub == "check" && json_mode {
                            println!(
                                "{}",
                                serde_json::to_string_pretty(&json!({
                                    "status": "error",
                                    "exit_code": 3,
                                    "error": e,
                                }))
                                .unwrap_or_default()
                            );
                        } else {
                            eprintln!("{e}");
                        }
                        return if sub == "check" { 3 } else { 1 };
                    }
                };
            temp_cleanup = Some(cleanup);
            let state = core.state();

            match sub {
                "check" => {
                    let (warn_temp, crit_temp, min_health) =
                        check_thresholds.unwrap_or((55.0, 65.0, 50.0));
                    let (check_code, report) =
                        evaluate_health_check(&state, warn_temp, crit_temp, min_health);
                    code = check_code;
                    if json_mode {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&report).unwrap_or_default()
                        );
                    } else {
                        let label = match check_code {
                            2 => "CRITICAL",
                            1 => "WARNING",
                            _ => "OK",
                        };
                        let drives = report["drives"].as_array().cloned().unwrap_or_default();
                        let parts: Vec<String> = drives
                            .iter()
                            .map(|d| {
                                let dev = d["device"].as_str().unwrap_or("?");
                                let pct = d["health_percent"]
                                    .as_f64()
                                    .map_or_else(|| "—".into(), |p| format!("{p:.0}%"));
                                let temp = d["temperature_c"]
                                    .as_f64()
                                    .map_or_else(|| "—".into(), |t| format!("{t:.0}C"));
                                format!("{dev}={pct}/{temp}")
                            })
                            .collect();
                        if drives.is_empty() || report["stale"] == true {
                            println!("{label} - stale or no drives detected");
                        } else {
                            println!(
                                "{label} - {} drive(s) checked: {}",
                                drives.len(),
                                parts.join(", ")
                            );
                        }
                        for d in &drives {
                            if d["status"].as_str() != Some("ok") {
                                let reasons: Vec<&str> = d["reasons"]
                                    .as_array()
                                    .into_iter()
                                    .flatten()
                                    .filter_map(Value::as_str)
                                    .collect();
                                println!(
                                    "  [{}] {} ({}) - {}",
                                    d["status"].as_str().unwrap_or("unknown").to_uppercase(),
                                    d["model"].as_str().unwrap_or(""),
                                    d["device"].as_str().unwrap_or(""),
                                    reasons.join("; ")
                                );
                            }
                        }
                    }
                }
                "status" => {
                    if json_mode {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&state).unwrap_or_default()
                        );
                    } else {
                        for d in state["disks"].as_array().into_iter().flatten() {
                            println!("{}", status_line(d));
                        }
                    }
                }
                "smart" => {
                    if let Some(id) = pos.get(1) {
                        let found = state["disks"].as_array().and_then(|arr| {
                            arr.iter().find(|d| {
                                d["id"].as_str() == Some(id.as_str())
                                    || d["device"].as_str() == Some(id.as_str())
                            })
                        });
                        match found {
                            Some(d) => {
                                if json_mode {
                                    println!(
                                        "{}",
                                        serde_json::to_string_pretty(d).unwrap_or_default()
                                    );
                                } else {
                                    println!(
                                        "{} ({})",
                                        d["model"].as_str().unwrap_or(""),
                                        d["device"].as_str().unwrap_or("")
                                    );
                                    for r in d["smart"].as_array().into_iter().flatten() {
                                        println!(
                                            "  {:>4} {:<32} raw={:<16} val={}",
                                            r["id"].as_str().unwrap_or(""),
                                            r["original"]
                                                .as_str()
                                                .or_else(|| r["name"].as_str())
                                                .unwrap_or(""),
                                            r["raw"].as_str().unwrap_or(""),
                                            r["value"]
                                        );
                                    }
                                }
                            }
                            None => {
                                eprintln!("Disk not found: {id}");
                                code = 1;
                            }
                        }
                    } else {
                        eprintln!("Usage: --cli smart <DISK_ID>");
                        code = 2;
                    }
                }
                "report" => {
                    if let Some(out_path) = pos.get(1) {
                        let content = if out_path.ends_with(".json") || json_mode {
                            let mut s = state.clone();
                            if redact {
                                report::redact_value(&mut s);
                            }
                            serde_json::to_string_pretty(&s).unwrap_or_default()
                        } else {
                            report::render_html_report("snapshot", &state, None, redact)
                        };
                        if let Err(e) = fs::write(out_path, content) {
                            eprintln!("Failed to write {out_path}: {e}");
                            code = 1;
                        } else {
                            println!("Report written to {out_path}");
                        }
                    } else {
                        eprintln!("Usage: --cli report <OUT_PATH.html|json> [--redact]");
                        code = 2;
                    }
                }
                "tier" => {
                    if let (Some(disk_id), Some(mount)) = (pos.get(1), pos.get(2)) {
                        match core.analyze_storage_tiering(disk_id, mount) {
                            Ok(v) => {
                                if json_mode {
                                    println!(
                                        "{}",
                                        serde_json::to_string_pretty(&v).unwrap_or_default()
                                    );
                                } else {
                                    let summary = if core.is_en() {
                                        v["summary_en"]
                                            .as_str()
                                            .or_else(|| v["summary"].as_str())
                                            .or_else(|| v["summary_tr"].as_str())
                                    } else {
                                        v["summary_tr"]
                                            .as_str()
                                            .or_else(|| v["summary"].as_str())
                                            .or_else(|| v["summary_en"].as_str())
                                    }
                                    .unwrap_or("OK");
                                    println!("{summary}");
                                    println!("Reclaimable: {} bytes", v["total_reclaimable_bytes"]);
                                }
                            }
                            Err(e) => {
                                let _ = tiering::is_forbidden_path(std::path::Path::new(mount));
                                eprintln!("tier analysis failed: {e}");
                                code = 1;
                            }
                        }
                    } else {
                        eprintln!("Usage: --cli tier <DISK_ID> <MOUNT>");
                        code = 2;
                    }
                }
                "bench" => {
                    if let Some(mount) = pos.get(1) {
                        if !confirm {
                            eprintln!("Safety lock S1 active: pass --confirm to write temporary benchmark file on {mount}");
                            code = 2;
                        } else {
                            let disk_id = state["disks"]
                                .as_array()
                                .and_then(|ds| {
                                    ds.iter().find(|d| {
                                        d["volumes"].as_array().is_some_and(|vs| {
                                            vs.iter().any(|v| {
                                                v["letter"].as_str() == Some(mount.as_str())
                                            })
                                        })
                                    })
                                })
                                .and_then(|d| d["id"].as_str())
                                .unwrap_or("")
                                .to_owned();
                            if disk_id.is_empty() {
                                eprintln!("No disk owns mount {mount}");
                                code = 1;
                            } else {
                                let _unlock = EphemeralWriteUnlock::acquire(&core);
                                let conf = format!("benchmark:{disk_id}:{mount}");
                                match core.start_job(JobRequest {
                                    kind: "benchmark".into(),
                                    disk_id,
                                    letter: mount.clone(),
                                    options: crate::jobs::benchmark_options(
                                        "standard", "read", size_mib, 1,
                                    ),
                                    confirmation: conf,
                                }) {
                                    Ok(_) => loop {
                                        std::thread::sleep(std::time::Duration::from_millis(200));
                                        let j = core.state()["job"].clone();
                                        if !matches!(
                                            j["status"].as_str(),
                                            Some("preparing" | "running" | "cancelling")
                                        ) {
                                            println!(
                                                "{}",
                                                serde_json::to_string_pretty(&j)
                                                    .unwrap_or_default()
                                            );
                                            if j["status"].as_str() != Some("completed") {
                                                code = 1;
                                            }
                                            break;
                                        }
                                    },
                                    Err(e) => {
                                        eprintln!("bench failed: {e}");
                                        code = 1;
                                    }
                                }
                            }
                        }
                    } else {
                        eprintln!("Usage: --cli bench <MOUNT> [--size-mib <N>] [--confirm]");
                        code = 2;
                    }
                }
                "surface" => {
                    if let Some(target_arg) = pos.get(1) {
                        let mode = match find_flag_value(args, "--mode") {
                            Ok(Some(m)) => m,
                            Ok(None) => "physical_scan".to_owned(),
                            Err(e) => {
                                eprintln!("{e}");
                                core.shutdown();
                                drop(temp_cleanup);
                                return 2;
                            }
                        };
                        if !matches!(
                            mode.as_str(),
                            "physical_scan" | "magnetic_refresh" | "bad_zone_isolate"
                        ) {
                            eprintln!(
                                "Unsupported --mode '{mode}' (expected physical_scan, magnetic_refresh, or bad_zone_isolate)"
                            );
                            code = 2;
                        } else {
                            let is_mutating = mode != "physical_scan";
                            if is_mutating && !confirm {
                                eprintln!(
                                    "Safety lock S1 active: pass --confirm to run mutating surface mode '{mode}' on {target_arg}"
                                );
                                code = 2;
                            } else {
                                let mount_opt = match find_flag_value(args, "--mount") {
                                    Ok(v) => v,
                                    Err(e) => {
                                        eprintln!("{e}");
                                        core.shutdown();
                                        drop(temp_cleanup);
                                        return 2;
                                    }
                                };
                                let start_lba = match find_flag_value(args, "--start-lba") {
                                    Ok(Some(v)) => match v.parse::<u64>() {
                                        Ok(n) => Some(n),
                                        Err(_) => {
                                            eprintln!("Invalid --start-lba value: {v}");
                                            core.shutdown();
                                            drop(temp_cleanup);
                                            return 2;
                                        }
                                    },
                                    Ok(None) => None,
                                    Err(e) => {
                                        eprintln!("{e}");
                                        core.shutdown();
                                        drop(temp_cleanup);
                                        return 2;
                                    }
                                };
                                let end_lba = match find_flag_value(args, "--end-lba") {
                                    Ok(Some(v)) => match v.parse::<u64>() {
                                        Ok(n) => Some(n),
                                        Err(_) => {
                                            eprintln!("Invalid --end-lba value: {v}");
                                            core.shutdown();
                                            drop(temp_cleanup);
                                            return 2;
                                        }
                                    },
                                    Ok(None) => None,
                                    Err(e) => {
                                        eprintln!("{e}");
                                        core.shutdown();
                                        drop(temp_cleanup);
                                        return 2;
                                    }
                                };
                                let resume_flag = has_flag(args, "--resume");
                                let allow_raw_remap = has_flag(args, "--allow-raw-remap");
                                let found = state["disks"].as_array().and_then(|arr| {
                                    arr.iter().find(|d| {
                                        d["id"].as_str() == Some(target_arg.as_str())
                                            || d["device"].as_str() == Some(target_arg.as_str())
                                    })
                                });
                                let Some(disk_val) = found else {
                                    eprintln!("Disk not found: {target_arg}");
                                    core.shutdown();
                                    drop(temp_cleanup);
                                    return 1;
                                };
                                let disk_id = disk_val["id"].as_str().unwrap_or("").to_owned();
                                let letter = mount_opt.unwrap_or_else(|| {
                                    if cfg!(target_os = "linux") {
                                        disk_val["device"].as_str().unwrap_or(target_arg).to_owned()
                                    } else {
                                        disk_val["volumes"]
                                            .as_array()
                                            .and_then(|vs| vs.first())
                                            .and_then(|v| v["letter"].as_str())
                                            .unwrap_or("")
                                            .to_owned()
                                    }
                                });
                                let mut opts = crate::jobs::surface_options(
                                    &mode,
                                    resume_flag.then_some(true),
                                );
                                if let Some(obj) = opts.as_object_mut() {
                                    if let Some(s) = start_lba {
                                        obj.insert("start_lba".into(), json!(s));
                                    }
                                    if let Some(e) = end_lba {
                                        obj.insert("end_lba".into(), json!(e));
                                    }
                                    if allow_raw_remap {
                                        obj.insert("allow_raw_remap".into(), json!(true));
                                    }
                                }
                                let _unlock =
                                    is_mutating.then(|| EphemeralWriteUnlock::acquire(&core));
                                let conf = format!("surface:{disk_id}:{letter}:{mode}");
                                match core.start_job(JobRequest {
                                    kind: "surface".into(),
                                    disk_id,
                                    letter,
                                    options: opts,
                                    confirmation: conf,
                                }) {
                                    Ok(_) => {
                                        let mut last_phase = String::new();
                                        loop {
                                            std::thread::sleep(std::time::Duration::from_millis(
                                                250,
                                            ));
                                            let j = core.state()["job"].clone();
                                            let phase =
                                                j["phase"].as_str().unwrap_or("").to_owned();
                                            if !phase.is_empty() && phase != last_phase {
                                                eprintln!("[surface] {phase}");
                                                last_phase = phase;
                                            }
                                            if !matches!(
                                                j["status"].as_str(),
                                                Some("preparing" | "running" | "cancelling")
                                            ) {
                                                if json_mode {
                                                    println!(
                                                        "{}",
                                                        serde_json::to_string_pretty(&j)
                                                            .unwrap_or_default()
                                                    );
                                                } else {
                                                    let rs = &j["repair_summary"];
                                                    println!(
                                                        "Status: {} · {}",
                                                        j["status"].as_str().unwrap_or("unknown"),
                                                        rs["scope"].as_str().unwrap_or("")
                                                    );
                                                    if let Some(err) = j["error"].as_str() {
                                                        eprintln!("Error: {err}");
                                                    }
                                                }
                                                if j["status"].as_str() != Some("completed") {
                                                    code = 1;
                                                }
                                                break;
                                            }
                                        }
                                    }
                                    Err(e) => {
                                        eprintln!("surface failed: {e}");
                                        code = 1;
                                    }
                                }
                            }
                        }
                    } else {
                        eprintln!("Usage: --cli surface <DISK_ID_OR_DEV> [--mode physical_scan|magnetic_refresh|bad_zone_isolate] [--mount <MOUNT>] [--start-lba <N>] [--end-lba <N>] [--allow-raw-remap] [--confirm]");
                        code = 2;
                    }
                }
                _ => {}
            }
            core.shutdown();
        }
        other => {
            eprintln!("Unknown CLI subcommand: {other}");
            print_help();
            code = 2;
        }
    }

    drop(temp_cleanup);
    code
}

/// One disk's line in the plain `status` output.
fn status_line(d: &Value) -> String {
    let pct = d["health"]["percent"]
        .as_f64()
        .map_or_else(|| "—".into(), |p| format!("{p:.0}%"));
    let temp = d["metrics"]["temperature_c"]
        .as_f64()
        .map_or_else(|| "—".into(), |t| format!("{t:.0}°C"));
    format!(
        "[{}] {} ({}) · health {} · temp {} · written {} · dev {}",
        d["id"].as_str().unwrap_or(""),
        d["model"].as_str().unwrap_or(""),
        d["type"].as_str().unwrap_or(""),
        pct,
        temp,
        lifetime_written(&d["metrics"]["written_bytes"]),
        d["device"].as_str().unwrap_or(""),
    )
}

/// Lifetime host writes in decimal units, as the UI's `bytes()` shows them, or a dash when the
/// counter is missing. The snapshot stores the counter as a decimal string because it can
/// exceed `u64`.
fn lifetime_written(raw: &Value) -> String {
    let Some(bytes) = raw
        .as_str()
        .and_then(|v| v.trim().parse::<u128>().ok())
        .or_else(|| raw.as_u64().map(u128::from))
    else {
        return "—".into();
    };
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut unit = 0;
    let mut scale: u128 = 1;
    while unit < UNITS.len() - 1 && bytes >= scale * 1000 {
        scale *= 1000;
        unit += 1;
    }
    if unit == 0 {
        return format!("{bytes} B");
    }
    let amount = format!("{:.1}", bytes as f64 / scale as f64);
    let amount = amount.strip_suffix(".0").unwrap_or(&amount);
    format!("{amount} {}", UNITS[unit])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_line_shows_lifetime_writes_and_keeps_zero_apart_from_missing() {
        assert_eq!(lifetime_written(&json!("85890185856000")), "85.9 TB");
        assert_eq!(lifetime_written(&json!("54000000000000")), "54 TB");
        // Above u64::MAX the counter only fits the string form; it stays in TB.
        assert_eq!(
            lifetime_written(&json!("1234567890123456789012345")),
            "1234567890123.5 TB"
        );
        assert_eq!(lifetime_written(&json!(20_434_640_384_000_u64)), "20.4 TB");
        assert_eq!(lifetime_written(&json!(1_500_000_000_u64)), "1.5 GB");
        assert_eq!(lifetime_written(&json!(999)), "999 B");
        assert_eq!(lifetime_written(&json!("0")), "0 B");
        assert_eq!(lifetime_written(&json!(0)), "0 B");
        for missing in [json!(null), json!(""), json!("n/a"), json!(-1), json!(1.5)] {
            assert_eq!(lifetime_written(&missing), "—", "{missing}");
        }

        let disk = json!({
            "id": "d1", "model": "Fixture NVMe", "type": "NVMe", "device": "/dev/nvme0",
            "health": { "percent": 97 },
            "metrics": { "temperature_c": 41, "written_bytes": "85890185856000" }
        });
        assert_eq!(
            status_line(&disk),
            "[d1] Fixture NVMe (NVMe) · health 97% · temp 41°C · written 85.9 TB · dev /dev/nvme0"
        );
        let mut unknown = disk.clone();
        unknown["metrics"]["written_bytes"] = Value::Null;
        assert!(status_line(&unknown).contains(" · written — · "));
        let mut zero = disk;
        zero["metrics"]["written_bytes"] = json!("0");
        assert!(status_line(&zero).contains(" · written 0 B · "));
    }

    fn vecs(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn flag_parsing_supports_equals_syntax_and_rejects_missing_values() {
        let args_eq = vecs(&["status", "--snapshot-dir=/tmp/fix", "--json"]);
        assert_eq!(
            find_flag_value(&args_eq, "--snapshot-dir")
                .unwrap()
                .as_deref(),
            Some("/tmp/fix")
        );
        assert_eq!(positional_args(&args_eq), vec!["status"]);

        let args_space = vecs(&["bench", "/mnt/data", "--size-mib", "1024", "--confirm"]);
        assert_eq!(
            find_flag_value(&args_space, "--size-mib")
                .unwrap()
                .as_deref(),
            Some("1024")
        );
        assert_eq!(positional_args(&args_space), vec!["bench", "/mnt/data"]);

        let empty_eq = vecs(&["status", "--snapshot-dir="]);
        assert!(find_flag_value(&empty_eq, "--snapshot-dir").is_err());

        let dangling = vecs(&["status", "--snapshot-dir", "--json"]);
        assert!(find_flag_value(&dangling, "--snapshot-dir").is_err());

        let extra_space = vecs(&[
            "status",
            "--data-dir",
            "/tmp/data-out",
            "--smartctl",
            "/usr/sbin/smartctl",
            "--portable",
            "--json",
        ]);
        assert_eq!(
            find_flag_value(&extra_space, "--data-dir")
                .unwrap()
                .as_deref(),
            Some("/tmp/data-out")
        );
        assert_eq!(
            find_flag_value(&extra_space, "--smartctl")
                .unwrap()
                .as_deref(),
            Some("/usr/sbin/smartctl")
        );
        assert!(has_flag(&extra_space, "--portable"));
        assert_eq!(positional_args(&extra_space), vec!["status"]);

        let extra_eq = vecs(&[
            "bench",
            "/mnt/nvme",
            "--data-dir=/tmp/data-eq",
            "--smartctl=/bin/smartctl",
            "--confirm",
        ]);
        assert_eq!(
            find_flag_value(&extra_eq, "--data-dir").unwrap().as_deref(),
            Some("/tmp/data-eq")
        );
        assert_eq!(
            find_flag_value(&extra_eq, "--smartctl").unwrap().as_deref(),
            Some("/bin/smartctl")
        );
        assert_eq!(positional_args(&extra_eq), vec!["bench", "/mnt/nvme"]);

        let watch_args = vecs(&[
            "watch",
            "--interval",
            "30",
            "--webhook",
            "https://example.com/hook",
            "--webhook-format=telegram",
            "--telegram-chat-id",
            "-1001234567890",
            "--cooldown",
            "600",
            "--notify-recovery",
            "--once",
        ]);
        assert_eq!(positional_args(&watch_args), vec!["watch"]);
        assert_eq!(
            find_flag_value(&watch_args, "--telegram-chat-id")
                .unwrap()
                .as_deref(),
            Some("-1001234567890")
        );

        let exporter_args = vecs(&[
            "exporter",
            "--bind",
            "127.0.0.1:9477",
            "--interval=15",
            "--once",
        ]);
        assert_eq!(positional_args(&exporter_args), vec!["exporter"]);
    }

    #[test]
    fn cli_benchmark_options_and_ephemeral_unlock_preserve_preferences() {
        let opts = crate::jobs::benchmark_options("standard", "read", 256, 1);
        crate::jobs::validate_options("benchmark", &opts).unwrap();

        let tmp = tempfile::tempdir().unwrap();
        let prefs_path = tmp.path().join("preferences.json");
        let original_prefs = r#"{"read_only_guard":true,"minimise_to_tray":true}"#;
        fs::write(&prefs_path, original_prefs).unwrap();

        let core = Core::new(Config {
            smartctl: PathBuf::from("smartctl"),
            data_dir: tmp.path().to_path_buf(),
            snapshot_dir: Some(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")),
        })
        .unwrap();
        assert!(core.read_only_guard.load(Ordering::SeqCst));
        {
            let _unlock = EphemeralWriteUnlock::acquire(&core);
            assert!(!core.read_only_guard.load(Ordering::SeqCst));
        }
        assert!(core.read_only_guard.load(Ordering::SeqCst));
        assert_eq!(fs::read_to_string(&prefs_path).unwrap(), original_prefs);
        core.shutdown();

        let fixtures = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
        let fixtures_str = fixtures.to_string_lossy().into_owned();
        let bench_args = vecs(&[
            "bench",
            "/",
            &format!("--snapshot-dir={fixtures_str}"),
            &format!("--data-dir={}", tmp.path().to_string_lossy()),
            "--confirm",
        ]);
        assert_ne!(run(&bench_args), 0);
        assert_eq!(fs::read_to_string(&prefs_path).unwrap(), original_prefs);
    }

    #[test]
    fn tier_replay_emits_both_summary_tr_and_summary_en() {
        let disk: crate::model::Disk = serde_json::from_value(json!({
            "id": "disk-0",
            "stable_identity": true,
            "device": "/dev/sda",
            "device_type": "ata",
            "model": "Demo SSD",
            "type": "SSD",
            "metrics": {},
            "health": { "status": "ok", "explanation": "ok" },
            "smart": [],
            "alerts": [],
            "capabilities": {},
            "nvme_eui64": [],
            "volumes": [{ "letter": "/", "size_bytes": 1000_u64, "free_bytes": 500_u64 }]
        }))
        .unwrap();
        let res = tiering::analyze_volume_replay(std::slice::from_ref(&disk), &disk, "/", &[]);
        assert!(res["summary_tr"].as_str().is_some_and(|s| !s.is_empty()));
        assert!(res["summary_en"].as_str().is_some_and(|s| !s.is_empty()));
    }

    #[test]
    fn cli_fixture_replay_json_report_and_tempdir_cleanup_work() {
        let fixtures = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
        let fixtures_str = fixtures.to_string_lossy().into_owned();
        let pid = std::process::id();

        let seq_before = REPLAY_DIR_SEQ.load(Ordering::Relaxed);
        let status_args = vecs(&[
            "status",
            &format!("--snapshot-dir={fixtures_str}"),
            "--json",
        ]);
        assert_eq!(run(&status_args), 0);

        let tmp = tempfile::tempdir().unwrap();
        let out_txt = tmp.path().join("state-out.txt");
        let report_args = vecs(&[
            "report",
            &out_txt.to_string_lossy(),
            "--json",
            "--redact",
            "--snapshot-dir",
            &fixtures_str,
        ]);
        assert_eq!(run(&report_args), 0);
        let written = fs::read_to_string(&out_txt).unwrap();
        let parsed: Value = serde_json::from_str(&written).unwrap();
        assert!(parsed["disks"].is_array());

        assert_eq!(
            run(&vecs(&[
                "check",
                &format!("--snapshot-dir={fixtures_str}"),
                "--json"
            ])),
            1
        );

        let missing_id_args = vecs(&["smart", "--snapshot-dir", &fixtures_str]);
        assert_eq!(run(&missing_id_args), 2);

        assert_eq!(
            run(&vecs(&[
                "watch",
                &format!("--snapshot-dir={fixtures_str}"),
                "--once",
                "--json"
            ])),
            0
        );
        assert_eq!(
            run(&vecs(&[
                "exporter",
                &format!("--snapshot-dir={fixtures_str}"),
                "--once"
            ])),
            0
        );

        let seq_after = REPLAY_DIR_SEQ.load(Ordering::Relaxed);

        for seq in seq_before..seq_after {
            let leftover =
                std::env::temp_dir().join(format!("ssd-sentinel-cli-replay-{pid}-{seq}"));
            assert!(
                !leftover.exists(),
                "replay tempdir should be cleaned up: {}",
                leftover.display()
            );
        }
    }

    #[test]
    fn check_warns_when_a_complete_read_has_no_health_assessment() {
        let mut state = json!({
            "stale": false,
            "disks": [{
                "read_incomplete": false,
                "health": {"status": "unknown", "percent": null},
                "metrics": {"temperature_c": 35}
            }]
        });
        let (code, report) = evaluate_health_check(&state, 55.0, 65.0, 50.0);
        assert_eq!(code, 1);
        assert_eq!(report["status"], "warning");
        assert_eq!(report["drives"][0]["status"], "warning");
        assert_eq!(
            report["drives"][0]["reasons"],
            json!(["health_status=unknown"])
        );

        state["disks"][0]["metrics"]["temperature_c"] = json!(70);
        let (code, report) = evaluate_health_check(&state, 55.0, 65.0, 50.0);
        assert_eq!(code, 2);
        assert_eq!(report["drives"][0]["status"], "critical");
    }

    #[test]
    fn check_reasons_preserve_fractional_and_whole_values() {
        let mut state = json!({"disks": [{
            "health": {"status": "ok", "percent": 95},
            "metrics": {"temperature_c": 54.8}
        }]});

        let (code, report) = evaluate_health_check(&state, 54.6, 65.0, 95.4);
        assert_eq!(code, 1);
        assert_eq!(
            report["drives"][0]["reasons"],
            json!(["temp 54.8C >= warn 54.6C", "health 95% < min 95.4%"])
        );

        let (code, report) = evaluate_health_check(&state, 50.0, 54.8, 95.0);
        assert_eq!(code, 2);
        assert_eq!(
            report["drives"][0]["reasons"],
            json!(["temp 54.8C >= crit 54.8C"])
        );

        state["disks"][0]["metrics"]["temperature_c"] = json!(56);
        let (code, report) = evaluate_health_check(&state, 55.0, 65.0, 96.0);
        assert_eq!(code, 1);
        assert_eq!(
            report["drives"][0]["reasons"],
            json!(["temp 56C >= warn 55C", "health 95% < min 96%"])
        );
    }

    #[test]
    fn check_subcommand_evaluates_thresholds_and_exit_codes() {
        let pos_check = vecs(&[
            "check",
            "--warn-temp",
            "50",
            "--crit-temp=60",
            "--min-health",
            "40",
            "--json",
        ]);
        assert_eq!(positional_args(&pos_check), vec!["check"]);

        let healthy = json!({
            "stale": false,
            "disks": [{
                "id": "d1",
                "model": "NVMe OK",
                "device": "/dev/nvme0n1",
                "type": "NVMe SSD",
                "read_incomplete": false,
                "health": { "status": "ok", "percent": 95 },
                "metrics": { "temperature_c": 41 }
            }]
        });
        let (code, rep) = evaluate_health_check(&healthy, 55.0, 65.0, 50.0);
        assert_eq!(code, 0);
        assert_eq!(rep["status"], "ok");

        let warn_temp = json!({
            "stale": false,
            "disks": [{
                "id": "d1",
                "model": "Warm SSD",
                "device": "/dev/nvme0n1",
                "type": "NVMe SSD",
                "read_incomplete": false,
                "health": { "status": "ok", "percent": 90 },
                "metrics": { "temperature_c": 56 }
            }]
        });
        assert_eq!(evaluate_health_check(&warn_temp, 55.0, 65.0, 50.0).0, 1);

        let warn_incomplete = json!({
            "stale": false,
            "disks": [{
                "id": "d1",
                "model": "Incomplete",
                "device": "/dev/sda",
                "type": "HDD",
                "read_incomplete": true,
                "health": { "status": "unknown", "percent": null },
                "metrics": { "temperature_c": 34 }
            }]
        });
        assert_eq!(
            evaluate_health_check(&warn_incomplete, 55.0, 65.0, 50.0).0,
            1
        );

        let warn_low_health = json!({
            "stale": false,
            "disks": [{
                "id": "d1",
                "model": "Worn",
                "device": "/dev/nvme0n1",
                "type": "NVMe SSD",
                "read_incomplete": false,
                "health": { "status": "ok", "percent": 40 },
                "metrics": { "temperature_c": 35 }
            }]
        });
        assert_eq!(
            evaluate_health_check(&warn_low_health, 55.0, 65.0, 50.0).0,
            1
        );

        let crit_temp = json!({
            "stale": false,
            "disks": [{
                "id": "d1",
                "model": "Hot SSD",
                "device": "/dev/nvme0n1",
                "type": "NVMe SSD",
                "read_incomplete": false,
                "health": { "status": "ok", "percent": 90 },
                "metrics": { "temperature_c": 67 }
            }]
        });
        assert_eq!(evaluate_health_check(&crit_temp, 55.0, 65.0, 50.0).0, 2);

        let crit_health = json!({
            "stale": false,
            "disks": [{
                "id": "d1",
                "model": "Failing",
                "device": "/dev/sda",
                "type": "HDD",
                "read_incomplete": false,
                "health": { "status": "critical", "percent": 5 },
                "metrics": { "temperature_c": 35 }
            }]
        });
        assert_eq!(evaluate_health_check(&crit_health, 55.0, 65.0, 50.0).0, 2);

        let stale_state = json!({ "stale": true, "disks": [] });
        assert_eq!(evaluate_health_check(&stale_state, 55.0, 65.0, 50.0).0, 2);

        let clean_dir = tempfile::tempdir().unwrap();
        let clean_data_dir = tempfile::tempdir().unwrap();
        let clean_data_flag = format!("--data-dir={}", clean_data_dir.path().to_string_lossy());
        fs::write(
            clean_dir.path().join("smart-0.json"),
            r#"{
                "model_name": "Clean NVMe",
                "serial_number": "SN-CLEAN-01",
                "device": { "name": "/dev/nvme0n1", "type": "nvme", "protocol": "NVMe" },
                "smartctl": { "exit_status": 0 },
                "smart_status": { "passed": true },
                "user_capacity": { "bytes": 512000000000 },
                "nvme_smart_health_information_log": {
                    "critical_warning": 0,
                    "temperature": 38,
                    "available_spare": 100,
                    "available_spare_threshold": 10,
                    "percentage_used": 2,
                    "media_errors": 0,
                    "num_err_log_entries": 0
                }
            }"#,
        )
        .unwrap();
        assert_eq!(
            run(&vecs(&[
                "check",
                &format!("--snapshot-dir={}", clean_dir.path().to_string_lossy()),
                &clean_data_flag,
                "--json"
            ])),
            0
        );

        let fixtures = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
        let fixtures_str = fixtures.to_string_lossy().into_owned();
        let check_data_dir = tempfile::tempdir().unwrap();
        let check_data_flag = format!("--data-dir={}", check_data_dir.path().to_string_lossy());
        assert_eq!(
            run(&vecs(&[
                "check",
                &format!("--snapshot-dir={fixtures_str}"),
                &check_data_flag,
                "--json"
            ])),
            1
        );
        assert_eq!(
            run(&vecs(&[
                "check",
                &format!("--snapshot-dir={fixtures_str}"),
                &check_data_flag,
                "--min-health=80"
            ])),
            1
        );
        assert_eq!(
            run(&vecs(&[
                "check",
                &format!("--snapshot-dir={fixtures_str}"),
                &check_data_flag,
                "--warn-temp=45"
            ])),
            1
        );
        assert_eq!(
            run(&vecs(&[
                "check",
                &format!("--snapshot-dir={fixtures_str}"),
                &check_data_flag,
                "--warn-temp=30",
                "--crit-temp=45"
            ])),
            2
        );
        assert_eq!(
            run(&vecs(&[
                "check",
                &format!("--snapshot-dir={fixtures_str}"),
                &check_data_flag,
                "--warn-temp=abc"
            ])),
            3
        );
        assert_eq!(
            run(&vecs(&[
                "check",
                &format!("--snapshot-dir={fixtures_str}"),
                &check_data_flag,
                "--warn-temp=50",
                "--crit-temp=30"
            ])),
            3
        );
    }

    #[test]
    fn space_subcommand_parses_flags_and_validates_errors() {
        let tmp = tempfile::tempdir().unwrap();
        let dir_sub = tmp.path().join("src");
        fs::create_dir_all(&dir_sub).unwrap();
        fs::write(dir_sub.join("lib.rs"), b"pub fn hi() {}\n").unwrap();
        let path_str = tmp.path().to_string_lossy().into_owned();

        let ok_args = vecs(&[
            "space",
            "--path",
            &path_str,
            "--depth=2",
            "--top",
            "5",
            "--min-size",
            "1B",
            "--category",
            "source_code",
            "--same-fs",
            "--json",
        ]);
        assert_eq!(positional_args(&ok_args), vec!["space"]);
        assert_eq!(run(&ok_args), 0);

        let eq_filter_args = vecs(&[
            "space",
            &format!("--path={path_str}"),
            "--min-size=512KiB",
            "--category=media",
            "--json",
        ]);
        assert_eq!(positional_args(&eq_filter_args), vec!["space"]);
        assert_eq!(run(&eq_filter_args), 0);

        assert_eq!(args::parse_byte_size("512").unwrap(), 512);
        assert_eq!(args::parse_byte_size("2KiB").unwrap(), 2048);
        assert_eq!(args::parse_byte_size("3 mb").unwrap(), 3 * 1024 * 1024);
        assert_eq!(args::parse_byte_size("1GiB").unwrap(), 1024 * 1024 * 1024);
        assert!(args::parse_byte_size("").is_err());
        assert!(args::parse_byte_size("-5KB").is_err());
        assert!(args::parse_byte_size("10XB").is_err());

        let text_args = vecs(&["space", &format!("--path={path_str}")]);
        assert_eq!(run(&text_args), 0);

        assert_eq!(
            run(&vecs(&["space", "--path", &path_str, "--depth", "0"])),
            2
        );
        assert_eq!(run(&vecs(&["space", "--path", &path_str, "--top=0"])), 2);
        assert_eq!(run(&vecs(&["space", "--path="])), 2);
        assert_eq!(
            run(&vecs(&["space", "--path", &path_str, "--min-size", "bad"])),
            2
        );
        assert_eq!(
            run(&vecs(&[
                "space",
                "--path",
                &path_str,
                "--category",
                "invalid_cat"
            ])),
            2
        );
        assert_eq!(
            run(&vecs(&[
                "space",
                "--path",
                &tmp.path().join("missing-dir").to_string_lossy(),
                "--json"
            ])),
            1
        );
    }

    #[test]
    fn version_flags_return_zero_in_cli_run() {
        assert_eq!(run(&vecs(&["--version"])), 0);
        assert_eq!(run(&vecs(&["-V"])), 0);
        assert_eq!(run(&vecs(&["--help"])), 0);
    }

    #[test]
    fn surface_cli_enforces_s1_confirm_and_flag_validation() {
        let fixtures = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
        let fix = fixtures.to_string_lossy().into_owned();
        // Missing target -> usage exit 2
        assert_eq!(run(&vecs(&["surface", "--snapshot-dir", &fix])), 2);
        // Invalid mode -> exit 2
        assert_eq!(
            run(&vecs(&[
                "surface",
                "/dev/sda",
                "--mode",
                "bogus",
                "--snapshot-dir",
                &fix
            ])),
            2
        );
        // Mutating magnetic_refresh without --confirm -> S1 blocked (exit 2)
        assert_eq!(
            run(&vecs(&[
                "surface",
                "/dev/sda",
                "--mode",
                "magnetic_refresh",
                "--snapshot-dir",
                &fix
            ])),
            2
        );
        // Positional parsing keeps value flags out of positional args
        let args = vecs(&[
            "surface",
            "/dev/sda",
            "--mode",
            "physical_scan",
            "--start-lba",
            "1000",
            "--end-lba",
            "2000",
            "--allow-raw-remap",
            "--json",
        ]);
        assert_eq!(positional_args(&args), vec!["surface", "/dev/sda"]);
    }
}
