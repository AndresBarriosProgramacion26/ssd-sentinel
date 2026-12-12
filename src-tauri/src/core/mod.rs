//! Central application state, single-flight concurrency permit, write-guard
//! enforcement, and orchestration across storage subsystems:
//! - [`discovery`]: SMART scan parsing, alias deduplication, USB target hints.
//! - [`preferences`]: UI language/mode preferences and SQLite query helpers.
//! - [`recovery_ops`]: Recovery job lookup, previews, and external batch restore.
//! - [`tiering_ops`]: Hot/cold volume analysis, file relocation, and rollback.
//! - [`workspace_ops`]: Space map analysis and developer workspace cleanup.

mod discovery;
mod preferences;
mod recovery_ops;
mod tiering_ops;
mod workspace_ops;

#[cfg(target_os = "linux")]
use discovery::append_missed_usb_targets;
#[cfg(not(target_os = "linux"))]
use discovery::inventory_pd_targets;
use discovery::usb_target_for_device;
pub use discovery::{
    deduplicate_live_aliases, deduplicate_live_aliases_lang, format_probe_failures,
    parse_scan_devices,
};

use crate::{
    jobs,
    model::{self, normalise, Disk},
    optimize::OptimizeRequest,
    platform,
    store::Store,
    usb_bridge::{self, SmartProbeRunner, UsbProbeTarget},
};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Condvar, Mutex, MutexGuard,
    },
    thread::JoinHandle,
    time::Duration,
};

pub struct Config {
    pub smartctl: PathBuf,
    pub data_dir: PathBuf,
    pub snapshot_dir: Option<PathBuf>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JobRequest {
    pub kind: String,
    pub disk_id: String,
    pub letter: String,
    pub confirmation: String,
    pub options: Value,
}

pub fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

struct CoreSmartRunner<'a> {
    smartctl: &'a std::path::Path,
    stop: &'a AtomicBool,
}

impl SmartProbeRunner for CoreSmartRunner<'_> {
    fn run_smart(&self, device: &str, device_type: Option<&str>) -> Result<Value, String> {
        let mut args = vec!["-i".into(), "-H".into(), "-A".into()];
        if let Some(dt) = device_type {
            args.push("-d".into());
            args.push(dt.into());
        }
        args.push(device.into());
        platform::smart(self.smartctl, &args, self.stop)
    }
}

pub struct Permit(Arc<(Mutex<bool>, Condvar)>);
impl Drop for Permit {
    fn drop(&mut self) {
        *lock(&self.0 .0) = false;
        self.0 .1.notify_all();
    }
}

pub struct Core {
    pub config: Config,
    pub store: Mutex<Store>,
    pub data: Mutex<Value>,
    pub snapshots: Mutex<HashMap<String, Value>>,
    pub job: Mutex<Value>,
    pub stop: AtomicBool,
    pub job_cancel: AtomicBool,
    pub minimise_to_tray: AtomicBool,
    pub strict_health: AtomicBool,
    pub read_only_guard: AtomicBool,
    pub auto_check_updates: AtomicBool,
    pub portable: AtomicBool,
    pub language: Mutex<String>,
    busy: Arc<(Mutex<bool>, Condvar)>,
    pub(super) source_key: String,
    wake: (Mutex<bool>, Condvar),
    workers: Mutex<Vec<JoinHandle<()>>>,
}

impl Core {
    pub fn new(config: Config) -> Result<Arc<Self>, String> {
        let store = Store::open(&config.data_dir.join("history.sqlite3"))?;
        let source = if config.snapshot_dir.is_some() {
            "replay"
        } else {
            "live"
        };
        let source_key = if let Some(path) = &config.snapshot_dir {
            let path = path.canonicalize().map_err(|e| e.to_string())?;
            let path = path
                .to_string_lossy()
                .trim_start_matches("\\\\?\\")
                .to_owned();
            format!(
                "replay:{:.12}",
                format!("{:x}", Sha256::digest(path.as_bytes()))
            )
        } else {
            "live".into()
        };
        let prefs: Value = std::fs::read(config.data_dir.join("preferences.json"))
            .ok()
            .and_then(|s| serde_json::from_slice(&s).ok())
            .unwrap_or(Value::Null);
        let minimise = prefs["minimise_to_tray"].as_bool().unwrap_or(false);
        let strict = prefs["health_mode"].as_str() == Some("strict");
        let read_only_guard = prefs["read_only_guard"].as_bool().unwrap_or(true);
        let auto_check_updates = prefs["auto_check_updates"].as_bool().unwrap_or(true);
        let lang = match prefs["language"].as_str() {
            Some("en") => "en".to_owned(),
            Some("tr") => "tr".to_owned(),
            _ => platform::detect_system_language().to_owned(),
        };
        let data = json!({"source":source,"admin":platform::is_admin(),"updating":false,"stale":true,"updated_at":null,"error":null,"partial_warnings":[],"disks":[],"windows":{},"performance":{"disks":[],"error":null},"refresh_seconds":60});
        Ok(Arc::new(Self {
            config,
            store: Mutex::new(store),
            data: Mutex::new(data),
            snapshots: Mutex::new(HashMap::new()),
            job: Mutex::new(Value::Null),
            stop: AtomicBool::new(false),
            job_cancel: AtomicBool::new(false),
            minimise_to_tray: AtomicBool::new(minimise),
            strict_health: AtomicBool::new(strict),
            read_only_guard: AtomicBool::new(read_only_guard),
            auto_check_updates: AtomicBool::new(auto_check_updates),
            portable: AtomicBool::new(false),
            language: Mutex::new(lang),
            busy: Arc::new((Mutex::new(false), Condvar::new())),
            source_key,
            wake: (Mutex::new(false), Condvar::new()),
            workers: Mutex::new(Vec::new()),
        }))
    }

    pub fn reserve(&self) -> Result<Permit, String> {
        let mut busy = lock(&self.busy.0);
        if self.stop.load(Ordering::SeqCst) {
            return Err(self
                .t("Uygulama kapanıyor.", "The application is shutting down.")
                .into());
        }
        if *busy {
            return Err(self
                .t(
                    "Başka bir disk işlemi / okuması sürüyor.",
                    "Another disk operation or read is in progress.",
                )
                .into());
        }
        *busy = true;
        Ok(Permit(self.busy.clone()))
    }

    pub fn state(&self) -> Value {
        let mut data = lock(&self.data).clone();
        data["platform"] = json!(std::env::consts::OS);
        data["version"] = json!(env!("CARGO_PKG_VERSION"));
        data["backend"] = json!(if cfg!(target_os = "linux") {
            if cfg!(all(feature = "desktop", not(feature = "native-gui"))) {
                "Rust · Tauri 2 (Linux)"
            } else {
                "Rust · Native Linux"
            }
        } else {
            "Rust · Tauri 2"
        });
        data["is_admin"] = json!(platform::is_admin());
        data["job"] = lock(&self.job).clone();
        data["engine"] = jobs::engine_info();
        data["profiles"] = json!(jobs::profiles());
        data["minimise_to_tray"] = json!(self.minimise_to_tray.load(Ordering::SeqCst));
        data["health_mode"] = json!(if self.strict_health.load(Ordering::SeqCst) {
            "strict"
        } else {
            "default"
        });
        data["read_only_guard"] = json!(self.read_only_guard.load(Ordering::SeqCst));
        data["auto_check_updates"] = json!(self.auto_check_updates.load(Ordering::SeqCst));
        data["language"] = json!(lock(&self.language).clone());
        data["portable"] = json!(self.is_portable());
        data["data_dir"] = json!(self.config.data_dir.to_string_lossy());
        data["optimizations"] = lock(&self.store)
            .list_optimizations()
            .unwrap_or_else(|_| json!([]));
        data["tier_moves"] = lock(&self.store)
            .list_tier_moves()
            .unwrap_or_else(|_| json!([]));
        data["busy"] = json!(*lock(&self.busy.0));
        data
    }

    pub fn disks(&self) -> Result<Vec<Disk>, String> {
        serde_json::from_value(lock(&self.data)["disks"].clone()).map_err(|e| e.to_string())
    }

    pub fn refresh_now(&self) -> Result<(), String> {
        let _permit = self.reserve()?;
        lock(&self.data)["updating"] = json!(true);
        let result = self.collect();
        let mut data = lock(&self.data);
        data["updating"] = json!(false);
        if let Err(error) = &result {
            data["stale"] = json!(true);
            data["error"] = json!(error);
        }
        result
    }

    fn probe_smart_target(
        &self,
        name: &str,
        kind: Option<&str>,
        usb_target: Option<&UsbProbeTarget>,
    ) -> Result<Value, String> {
        let cached_usb_kind = if usb_target.is_some_and(|t| t.is_usb)
            && kind.is_none_or(|k| matches!(k, "sat" | "auto"))
        {
            usb_target.and_then(|t| {
                lock(&self.store)
                    .get_usb_bridge_probe(&t.cache_key, usb_bridge::DEFAULT_CACHE_TTL_SECS)
                    .ok()
                    .flatten()
            })
        } else {
            None
        };
        let effective_kind = cached_usb_kind.as_deref().or(kind);

        #[cfg(target_os = "linux")]
        if !usb_target.is_some_and(|t| t.is_usb)
            && crate::nvme_ioctl::validate_smart_block_device_path(name).is_some()
        {
            let meta = crate::nvme_ioctl::LinuxDiskMeta {
                device_path: name.to_owned(),
                ..Default::default()
            };
            if let crate::nvme_ioctl::NativeSmartProbe::Snapshot(mut snap) =
                crate::nvme_ioctl::query_native_smart(name, effective_kind, &meta, false)
            {
                if !snap["device"].is_object() {
                    snap["device"] = json!({});
                }
                snap["device"]["name"] = json!(name);
                return Ok(snap);
            }
        }

        let mut args = vec!["-i".into(), "-H".into(), "-A".into()];
        if let Some(k) = effective_kind {
            args.push("-d".into());
            args.push(k.into());
        }
        args.push(name.into());
        let first = platform::smart(&self.config.smartctl, &args, &self.stop);
        if self.stop.load(Ordering::SeqCst)
            || first
                .as_ref()
                .is_err_and(|e| e == crate::process::CANCELLED)
        {
            return Err(crate::process::CANCELLED.into());
        }
        let mut smart_res = if let Some(_k) = effective_kind {
            let need_retry = match &first {
                Err(_) => true,
                Ok(snap) => {
                    snap["smartctl"]["exit_status"].as_u64().unwrap_or(7) & 7 != 0
                        && snap["model_name"].as_str().unwrap_or("").trim().is_empty()
                }
            };
            if need_retry {
                let retry = platform::smart(
                    &self.config.smartctl,
                    &["-i".into(), "-H".into(), "-A".into(), name.into()],
                    &self.stop,
                );
                if self.stop.load(Ordering::SeqCst)
                    || retry
                        .as_ref()
                        .is_err_and(|e| e == crate::process::CANCELLED)
                {
                    return Err(crate::process::CANCELLED.into());
                }
                match retry {
                    Ok(retry_snap)
                        if retry_snap["smartctl"]["exit_status"].as_u64().unwrap_or(7) & 7 == 0
                            || !retry_snap["model_name"]
                                .as_str()
                                .unwrap_or("")
                                .trim()
                                .is_empty() =>
                    {
                        Ok(retry_snap)
                    }
                    _ => first,
                }
            } else {
                first
            }
        } else {
            first
        };

        let fallback_target = UsbProbeTarget::new(name, false, None, None, None);
        let bridge_target = usb_target.unwrap_or(&fallback_target);
        if usb_bridge::should_probe_usb_bridge(bridge_target.is_usb, &smart_res) {
            let runner = CoreSmartRunner {
                smartctl: &self.config.smartctl,
                stop: &self.stop,
            };
            if let Some((bridge_snap, _winner_kind)) = usb_bridge::probe_usb_bridge_with_store(
                &self.store,
                bridge_target,
                effective_kind,
                usb_bridge::DEFAULT_CACHE_TTL_SECS,
                &runner,
            )? {
                smart_res = Ok(bridge_snap);
            }
        }

        let mut chosen = match smart_res {
            Ok(snap) => {
                if snap["smartctl"]["exit_status"].as_u64().unwrap_or(7) & 7 != 0
                    && snap["nvme_smart_health_information_log"].is_null()
                {
                    if let Some(native) = platform::parse_pd_disk_number(name)
                        .and_then(|disk_num| platform::native_nvme_smart_snapshot(disk_num, name))
                    {
                        native
                    } else {
                        snap
                    }
                } else {
                    snap
                }
            }
            Err(err) => {
                if let Some(native) = platform::parse_pd_disk_number(name)
                    .and_then(|disk_num| platform::native_nvme_smart_snapshot(disk_num, name))
                {
                    native
                } else {
                    #[cfg(target_os = "linux")]
                    if !usb_target.is_some_and(|t| t.is_usb) {
                        let meta = crate::nvme_ioctl::LinuxDiskMeta {
                            device_path: name.to_owned(),
                            ..Default::default()
                        };
                        if let crate::nvme_ioctl::NativeSmartProbe::Snapshot(native) =
                            crate::nvme_ioctl::query_native_smart(
                                name,
                                effective_kind,
                                &meta,
                                false,
                            )
                        {
                            native
                        } else {
                            return Err(err);
                        }
                    } else {
                        return Err(err);
                    }
                    #[cfg(not(target_os = "linux"))]
                    return Err(err);
                }
            }
        };
        if !chosen["device"].is_object() {
            chosen["device"] = json!({});
        }
        chosen["device"]["name"] = json!(name);
        if chosen["device"]["type"]
            .as_str()
            .unwrap_or("")
            .trim()
            .is_empty()
        {
            chosen["device"]["type"] = json!(effective_kind.unwrap_or("auto"));
        }
        Ok(chosen)
    }

    pub(crate) fn read_disk_smart(
        &self,
        disk: &Disk,
        cancel: &AtomicBool,
        args_prefix: &[&str],
    ) -> Result<Value, String> {
        #[cfg(target_os = "linux")]
        if !args_prefix.contains(&"-a")
            && crate::nvme_ioctl::validate_smart_block_device_path(&disk.device).is_some()
        {
            if let crate::nvme_ioctl::NativeSmartProbe::Snapshot(native) =
                crate::platform_linux::query_native_smart_for_disk(disk)
            {
                return Ok(native);
            }
        }
        let mut args: Vec<String> = args_prefix.iter().map(|s| (*s).to_owned()).collect();
        if !disk.device_type.is_empty() && disk.device_type != "auto" {
            args.push("-d".into());
            args.push(disk.device_type.clone());
        }
        args.push(disk.device.clone());
        match platform::smart(&self.config.smartctl, &args, cancel) {
            Ok(snap) => {
                if snap["smartctl"]["exit_status"].as_u64().unwrap_or(7) & 7 != 0
                    && snap["nvme_smart_health_information_log"].is_null()
                {
                    if let Some(native) = platform::native_nvme_smart_snapshot_for_disk(disk) {
                        return Ok(native);
                    }
                }
                Ok(snap)
            }
            Err(err) => {
                if cancel.load(Ordering::SeqCst) || err == crate::process::CANCELLED {
                    return Err(crate::process::CANCELLED.into());
                }
                if let Some(native) = platform::native_nvme_smart_snapshot_for_disk(disk) {
                    Ok(native)
                } else {
                    Err(err)
                }
            }
        }
    }

    fn collect(&self) -> Result<(), String> {
        let mut snapshots = Vec::new();
        let mut skipped_warnings: Vec<String> = Vec::new();
        let inventory;
        if let Some(path) = &self.config.snapshot_dir {
            let mut paths = std::fs::read_dir(path)
                .map_err(|e| e.to_string())?
                .filter_map(Result::ok)
                .map(|e| e.path())
                .filter(|p| {
                    p.file_name()
                        .is_some_and(|s| s.to_string_lossy().starts_with("smart-"))
                        && p.extension().is_some_and(|s| s == "json")
                })
                .collect::<Vec<_>>();
            paths.sort();
            if paths.is_empty() || paths.len() > 256 {
                return Err(self
                    .t(
                        "Klasörde 1–256 smart-*.json dosyası olmalı.",
                        "The folder must contain 1–256 smart-*.json files.",
                    )
                    .into());
            }
            for path in paths {
                let size = std::fs::metadata(&path).map_err(|e| e.to_string())?.len();
                if size > 8 * 1024 * 1024 {
                    return Err(self
                        .t(
                            "SMART kayıt dosyası 8 MiB sınırını aşıyor.",
                            "The SMART snapshot file exceeds the 8 MiB limit.",
                        )
                        .into());
                }
                snapshots.push(
                    serde_json::from_slice::<Value>(
                        &std::fs::read(path).map_err(|e| e.to_string())?,
                    )
                    .map_err(|e| e.to_string())?,
                );
            }
            inventory = json!({"disks":[],"trim_enabled":null,"system_tuning":{},"error":self.t("Kaydedilmiş ölçüm. Canlı Windows ve disk işlemleri kapalı.", "Recorded snapshot. Live Windows and disk operations are disabled.")});
        } else {
            let inv_val = platform::inventory(&self.stop).unwrap_or_else(
                |e| json!({"disks":[],"error":e,"trim_enabled":null,"system_tuning":{}}),
            );
            #[allow(unused_mut)]
            let mut native_done_devs: HashSet<String> = HashSet::new();
            #[allow(unused_mut)]
            let mut native_done_nvme_stems: HashSet<String> = HashSet::new();
            #[allow(unused_mut)]
            let mut all_inventory_native = false;
            #[cfg(target_os = "linux")]
            {
                if let Some(inv_disks) = inv_val["disks"].as_array() {
                    if !inv_disks.is_empty() {
                        for disk in inv_disks {
                            if self.stop.load(Ordering::SeqCst) {
                                return Err(crate::process::CANCELLED.into());
                            }
                            if matches!(disk["bus_type"].as_u64(), Some(7 | 8)) {
                                continue;
                            }
                            let Some(dev_path) = disk["device_path"].as_str() else {
                                continue;
                            };
                            if let crate::nvme_ioctl::NativeSmartProbe::Snapshot(snap) =
                                crate::platform_linux::query_native_smart_from_inventory(disk)
                            {
                                native_done_devs.insert(dev_path.to_owned());
                                if let Some(stem) =
                                    crate::nvme_ioctl::nvme_controller_stem(dev_path)
                                {
                                    native_done_nvme_stems.insert(stem.to_owned());
                                }
                                snapshots.push(snap);
                            }
                        }
                        all_inventory_native = inv_disks.iter().all(|d| {
                            d["device_path"]
                                .as_str()
                                .is_some_and(|p| native_done_devs.contains(p))
                        });
                    }
                }
            }
            let mut device_errors: Vec<(String, String)> = Vec::new();
            let mut scan_notes = Vec::new();
            if !all_inventory_native {
                let scan_open =
                    platform::smart(&self.config.smartctl, &["--scan-open".into()], &self.stop);
                if self.stop.load(Ordering::SeqCst)
                    || scan_open
                        .as_ref()
                        .is_err_and(|e| e == crate::process::CANCELLED)
                {
                    return Err(crate::process::CANCELLED.into());
                }
                let mut targets = Vec::new();
                match scan_open {
                    Ok(scan) if scan["smartctl"]["exit_status"].as_u64().unwrap_or(0) & 1 == 0 => {
                        (targets, scan_notes) = parse_scan_devices(&scan);
                    }
                    Ok(scan) => {
                        scan_notes.push(format!(
                            "{} {}",
                            self.t("--scan-open çıkış kodu", "--scan-open exit code"),
                            scan["smartctl"]["exit_status"]
                        ));
                    }
                    Err(e) => scan_notes.push(e),
                }
                if targets.is_empty() {
                    let scan_plain =
                        platform::smart(&self.config.smartctl, &["--scan".into()], &self.stop);
                    if self.stop.load(Ordering::SeqCst)
                        || scan_plain
                            .as_ref()
                            .is_err_and(|e| e == crate::process::CANCELLED)
                    {
                        return Err(crate::process::CANCELLED.into());
                    }
                    match scan_plain {
                        Ok(scan)
                            if scan["smartctl"]["exit_status"].as_u64().unwrap_or(0) & 1 == 0 =>
                        {
                            let (t2, n2) = parse_scan_devices(&scan);
                            targets = t2;
                            for note in n2 {
                                if !scan_notes.iter().any(|existing| existing == &note) {
                                    scan_notes.push(note);
                                }
                            }
                        }
                        Ok(scan) => {
                            let note = format!(
                                "{} {}",
                                self.t("--scan çıkış kodu", "--scan exit code"),
                                scan["smartctl"]["exit_status"]
                            );
                            if !scan_notes.iter().any(|existing| existing == &note) {
                                scan_notes.push(note);
                            }
                        }
                        Err(e) => {
                            if !scan_notes.iter().any(|existing| existing == &e) {
                                scan_notes.push(e);
                            }
                        }
                    }
                }
                let mut used_pd_fallback = false;
                if targets.is_empty() {
                    #[cfg(target_os = "linux")]
                    {
                        targets = crate::platform_linux::resolve_linux_disk_targets(&inv_val);
                    }
                    #[cfg(not(target_os = "linux"))]
                    {
                        targets = inventory_pd_targets(&inv_val);
                    }
                    used_pd_fallback = true;
                } else {
                    #[cfg(target_os = "linux")]
                    append_missed_usb_targets(&mut targets, &inv_val);
                }
                targets.retain(|(name, _)| {
                    !native_done_devs.contains(name) && !native_done_nvme_stems.contains(name)
                });
                for (name, kind) in targets {
                    if self.stop.load(Ordering::SeqCst) {
                        return Err(crate::process::CANCELLED.into());
                    }
                    let usb_target = usb_target_for_device(&inv_val, &name);
                    match self.probe_smart_target(&name, kind.as_deref(), Some(&usb_target)) {
                        Ok(snapshot) => snapshots.push(snapshot),
                        Err(e) => {
                            if self.stop.load(Ordering::SeqCst) || e == crate::process::CANCELLED {
                                return Err(crate::process::CANCELLED.into());
                            }
                            device_errors.push((name, e));
                        }
                    }
                }
                if snapshots.is_empty() && !used_pd_fallback {
                    #[cfg(target_os = "linux")]
                    let mut fallback_targets =
                        crate::platform_linux::resolve_linux_disk_targets(&inv_val);
                    #[cfg(not(target_os = "linux"))]
                    let mut fallback_targets = inventory_pd_targets(&inv_val);
                    fallback_targets.retain(|(name, _)| {
                        !native_done_devs.contains(name) && !native_done_nvme_stems.contains(name)
                    });
                    for (name, kind) in fallback_targets {
                        if self.stop.load(Ordering::SeqCst) {
                            return Err(crate::process::CANCELLED.into());
                        }
                        let usb_target = usb_target_for_device(&inv_val, &name);
                        match self.probe_smart_target(&name, kind.as_deref(), Some(&usb_target)) {
                            Ok(snapshot) => snapshots.push(snapshot),
                            Err(e) => {
                                if self.stop.load(Ordering::SeqCst)
                                    || e == crate::process::CANCELLED
                                {
                                    return Err(crate::process::CANCELLED.into());
                                }
                                device_errors.push((name, e));
                            }
                        }
                    }
                }
                #[cfg(windows)]
                if !used_pd_fallback && !device_errors.is_empty() && !snapshots.is_empty() {
                    let strict_now = self.strict_health.load(Ordering::SeqCst);
                    let mut seen_ids: HashSet<String> = snapshots
                        .iter()
                        .map(|s| model::normalise_with_mode(s, strict_now).id)
                        .collect();
                    for (name, _) in inventory_pd_targets(&inv_val) {
                        if self.stop.load(Ordering::SeqCst) {
                            return Err(crate::process::CANCELLED.into());
                        }
                        if let Some(native) = platform::parse_pd_disk_number(&name)
                            .and_then(|num| platform::native_nvme_smart_snapshot(num, &name))
                        {
                            let id = model::normalise_with_mode(&native, strict_now).id;
                            if seen_ids.insert(id) {
                                snapshots.push(native);
                            }
                        }
                    }
                }
            }
            let mut extra_warnings: Vec<String> = Vec::new();
            #[cfg(target_os = "linux")]
            {
                let any_incomplete = snapshots
                    .iter()
                    .any(|s| s["smartctl"]["exit_status"].as_u64().unwrap_or(0) & 7 != 0);
                if snapshots.is_empty() || any_incomplete {
                    let udisks = crate::linux_udisks::collect_smart_snapshots();
                    if !udisks.is_empty() {
                        if snapshots.is_empty() {
                            snapshots = udisks;
                        } else {
                            for u in udisks {
                                let u_dev = u["device"]["name"].as_str().unwrap_or("");
                                if let Some(slot) = snapshots.iter_mut().find(|s| {
                                    s["device"]["name"].as_str() == Some(u_dev)
                                        && s["smartctl"]["exit_status"].as_u64().unwrap_or(0) & 7
                                            != 0
                                }) {
                                    *slot = u;
                                } else if !snapshots
                                    .iter()
                                    .any(|s| s["device"]["name"].as_str() == Some(u_dev))
                                {
                                    snapshots.push(u);
                                }
                            }
                        }
                    }
                }
                if snapshots.is_empty() {
                    let fallback =
                        crate::platform_linux::synthesize_sysfs_fallback_snapshots(&inv_val);
                    if !fallback.is_empty() {
                        extra_warnings.push(
                            self.t(
                                "smartctl veya UDisks2 SMART verisi okunamadı; salt-okunur çekirdek envanteri gösteriliyor. Tam SMART için Polkit yetkisi verin veya smartmontools kurun.",
                                "Could not read SMART from smartctl or UDisks2; showing kernel block inventory. Authenticate via Polkit or install smartmontools for full SMART telemetry.",
                            )
                            .into(),
                        );
                        snapshots = fallback;
                    }
                }
            }
            #[cfg(not(target_os = "linux"))]
            let _ = &mut extra_warnings;
            if snapshots.is_empty() {
                let combined = format_probe_failures(&device_errors, &scan_notes);
                return Err(if combined.is_empty() {
                    self.t(
                        "Okunabilir SMART aygıtı bulunamadı.",
                        "No readable SMART device was found.",
                    )
                    .into()
                } else {
                    combined.join(" ")
                });
            }
            skipped_warnings = format_probe_failures(&device_errors, &[]);
            skipped_warnings.extend(extra_warnings);
            inventory = inv_val;
        }
        if self.stop.load(Ordering::SeqCst) {
            return Err(crate::process::CANCELLED.into());
        }
        let strict = self.strict_health.load(Ordering::SeqCst);
        let pairs: Vec<(Disk, Value)> = snapshots
            .into_iter()
            .map(|s| {
                let d = model::normalise_with_mode(&s, strict);
                (d, s)
            })
            .collect();
        let final_pairs = if self.config.snapshot_dir.is_some() {
            let mut identities = HashSet::new();
            if pairs.iter().any(|(disk, _)| !identities.insert(&disk.id)) {
                return Err(
                    self.t("Tekrarlanan SMART disk kimliği bulundu; belirsiz ölçümler geçmişe yazılmadı.", "Duplicate SMART drive identity found; ambiguous measurements were not written to history.")
                        .into(),
                );
            }
            pairs
        } else {
            deduplicate_live_aliases_lang(pairs, self.is_en())?
        };
        let (mut disks, snapshots): (Vec<Disk>, Vec<Value>) = final_pairs.into_iter().unzip();
        platform::attach_volumes(&mut disks, &inventory);
        let healthy_reads: Vec<Disk> = disks
            .iter()
            .filter(|d| !d.read_incomplete)
            .cloned()
            .collect();
        let mut all_warnings = skipped_warnings;
        for d in &disks {
            if let Some(w) = &d.read_warning {
                all_warnings.push(w.clone());
            }
        }
        if !healthy_reads.is_empty() {
            lock(&self.store).record(&healthy_reads, &self.source_key)?;
        }
        let all_incomplete = healthy_reads.is_empty();
        *lock(&self.snapshots) = disks
            .iter()
            .zip(&snapshots)
            .map(|(d, s)| (d.id.clone(), s.clone()))
            .collect();
        let mut data = lock(&self.data);
        data["disks"] = json!(disks);
        data["windows"] = inventory;
        data["stale"] = json!(all_incomplete);
        data["partial_warnings"] = json!(all_warnings);
        data["error"] = if all_incomplete && !all_warnings.is_empty() {
            json!(all_warnings.join(" "))
        } else {
            Value::Null
        };
        data["updated_at"] = json!(Utc::now().to_rfc3339());
        Ok(())
    }

    pub fn refresh(&self) {
        *lock(&self.wake.0) = true;
        self.wake.1.notify_all();
    }

    pub fn start_background(self: &Arc<Self>) {
        let core = self.clone();
        let monitor = std::thread::spawn(move || {
            while !core.stop.load(Ordering::SeqCst) {
                let _ = core.refresh_now();
                let pending = lock(&core.wake.0);
                let (mut pending, _) = core
                    .wake
                    .1
                    .wait_timeout_while(pending, Duration::from_secs(60), |pending| {
                        !*pending && !core.stop.load(Ordering::SeqCst)
                    })
                    .unwrap_or_else(|e| e.into_inner());
                *pending = false;
            }
        });
        lock(&self.workers).push(monitor);
        if self.config.snapshot_dir.is_none() {
            let core = self.clone();
            let performance = std::thread::spawn(move || {
                let mut previous = Value::Null;
                while !core.stop.load(Ordering::SeqCst) {
                    let result =
                        platform::performance(&mut previous, &core.stop).unwrap_or_else(|e| {
                            previous = Value::Null;
                            json!({"disks":[],"error":e})
                        });
                    lock(&core.data)["performance"] = result;
                    for _ in 0..30 {
                        if core.stop.load(Ordering::SeqCst) {
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(100));
                    }
                }
            });
            lock(&self.workers).push(performance);
        }
    }

    pub fn live_disk(&self, id: &str) -> Result<Disk, String> {
        let data = lock(&self.data);
        if self.config.snapshot_dir.is_some() || data["stale"] != false {
            return Err(
                self.t("İşlem için güncel canlı disk kimliği gerekli; kayıt modunda kapalıdır.", "A current live drive identity is required for this operation; it is disabled in replay mode.").into(),
            );
        }
        drop(data);
        let matches: Vec<_> = self
            .disks()?
            .into_iter()
            .filter(|d| d.id == id && d.stable_identity)
            .collect();
        if matches.len() != 1 {
            return Err(self
                .t(
                    "Disk kimliği benzersiz değil; yenileyin.",
                    "Drive identity is not unique; refresh and try again.",
                )
                .into());
        }
        if matches[0].read_incomplete {
            return Err(
                self.t("Bu diskin SMART okuması eksik; işlem için Yönetici olarak açıp yenileyin.", "SMART read for this drive is incomplete; restart as Administrator and refresh before running this operation.").into(),
            );
        }
        Ok(matches[0].clone())
    }

    pub fn is_mutating_job(kind: &str, options: &Value) -> bool {
        match kind {
            "recovery" => false,
            "surface" => !matches!(
                options["mode"].as_str(),
                Some("read_scan" | "physical_scan")
            ),
            "defrag" => options["mode"].as_str() != Some("analyze"),
            "benchmark" | "autopilot" | "smart_tier" => true,
            _ => true,
        }
    }

    pub fn require_write_unlocked(&self, action: &str) -> Result<(), String> {
        if self.read_only_guard.load(Ordering::SeqCst) {
            return Err(if self.is_en() {
                format!("Read-Only Guard is active ({action} blocked). Unlock write protection from the top bar or Settings.")
            } else {
                format!("Salt-okunur koruma etkin ({action} engellendi). Yazma kilidini üst çubuktan veya Ayarlar'dan açın.")
            });
        }
        Ok(())
    }

    pub fn start_job(self: &Arc<Self>, mut request: JobRequest) -> Result<Value, String> {
        jobs::validate_options(&request.kind, &request.options)?;
        if !platform::is_valid_volume_id(&request.letter) {
            return Err(self
                .t(
                    "Geçersiz bölüm/bağlama noktası.",
                    "Invalid volume identifier.",
                )
                .into());
        }
        let expected = match request.kind.as_str() {
            "benchmark" => format!("benchmark:{}:{}", request.disk_id, request.letter),
            "defrag" => format!(
                "defrag:{}:{}:{}",
                request.disk_id,
                request.letter,
                request.options["mode"].as_str().unwrap_or("")
            ),
            "autopilot" => format!("autopilot:{}:{}", request.disk_id, request.letter),
            "recovery" => format!(
                "recovery:{}:{}:{}",
                request.disk_id,
                request.letter,
                request.options["mode"].as_str().unwrap_or("")
            ),
            "smart_tier" => format!(
                "smart_tier:{}:{}:{}",
                request.disk_id,
                request.letter,
                request.options["mode"].as_str().unwrap_or("")
            ),
            _ => format!(
                "surface:{}:{}:{}",
                request.disk_id,
                request.letter,
                request.options["mode"].as_str().unwrap_or("")
            ),
        };
        if request.confirmation != expected {
            return Err(self
                .t(
                    "Disk işlemi için açık onay gerekli.",
                    "Explicit confirmation is required for this disk operation.",
                )
                .into());
        }
        let disk = self.live_disk(&request.disk_id)?;
        if Self::is_mutating_job(&request.kind, &request.options) {
            self.require_write_unlocked(&request.kind)?;
        }
        if request.kind == "defrag" && disk.kind != "HDD" {
            return Err(
                self.t("SSD'lerde disk birleştirme (Defrag) NAND ömrünü kısaltır ve engellenmiştir; ReTrim kullanın.", "Defragmenting SSDs shortens NAND lifespan and is blocked; use ReTrim instead.")
                    .into(),
            );
        }
        if request.kind == "smart_tier" {
            let mode = request.options["mode"].as_str().unwrap_or("");
            if mode == "ssd_extent_optimize" && !crate::tiering::is_ssd_disk(&disk) {
                return Err(
                    self.t("SSD Akıllı Parça Temizliği + ReTrim yalnız SSD'lerde desteklenir; HDD için HDD Dış-İz Hızlı Yerleşim kullanın.", "SSD Smart Extent Consolidation + ReTrim is supported on SSDs only; use HDD Outer-Track Placement for HDDs.")
                        .into(),
                );
            }
            if mode == "hdd_outer_optimize" && disk.kind != "HDD" {
                return Err(
                    self.t("HDD Dış-İz Hızlı Yerleşim yalnız mekanik HDD'lerde desteklenir; SSD için Akıllı Parça Temizliği + ReTrim kullanın.", "HDD Outer-Track Placement is supported on mechanical HDDs only; use Smart Extent Consolidation + ReTrim for SSDs.")
                        .into(),
                );
            }
        }
        if (request.kind == "autopilot"
            || request.kind == "smart_tier"
            || (request.kind == "recovery" && request.options["mode"] == "deep"))
            && !platform::is_admin()
        {
            return Err(self
                .t(
                    "Bu işlem için Yönetici yetkisi gereklidir.",
                    "Administrator rights are required for this operation.",
                )
                .into());
        }
        if request.kind == "surface" {
            let mode = request.options["mode"].as_str().unwrap_or("read_scan");
            if mode == "bad_zone_isolate" && disk.kind != "HDD" {
                return Err(
                    self.t("Ölü bölge kapatma yalnız mekanik HDD'lerde desteklenir; SSD'ler bozuk hücreleri kendisi değiştirir.", "Dead-zone isolation is supported on mechanical HDDs only; SSDs retire bad cells internally.")
                        .into(),
                );
            }
            if matches!(
                mode,
                "physical_scan" | "magnetic_refresh" | "bad_zone_isolate"
            ) && !platform::is_admin()
            {
                return Err(
                    self.t("Fiziksel LBA tarama ve HDD kurtarma modları için Yönetici yetkisi gereklidir.", "Administrator rights are required for physical LBA scan and HDD recovery modes.")
                        .into(),
                );
            }
        }
        let allow_raw_device_target = cfg!(target_os = "linux")
            && request.kind == "surface"
            && matches!(
                request.options["mode"].as_str(),
                Some("physical_scan" | "magnetic_refresh" | "bad_zone_isolate")
            )
            && request.letter == disk.device
            && request.letter.starts_with("/dev/");
        if disk.os_serial.is_none()
            || disk.os_model.is_none()
            || disk.os_disk_number.is_none()
            || (!allow_raw_device_target
                && !disk.volumes.iter().any(|v| v["letter"] == request.letter))
        {
            return Err(self
                .t(
                    "Bölüm/disk kimliği doğrulanamadı.",
                    "The volume/drive identity could not be verified.",
                )
                .into());
        }
        if request.options.get("size_mib") == Some(&json!("auto")) {
            let free = disk
                .volumes
                .iter()
                .find(|v| v["letter"] == request.letter)
                .and_then(|v| v["free_bytes"].as_u64());
            let mode = request.options["mode"].as_str().unwrap_or("").to_string();
            request.options["size_mib"] = json!(jobs::auto_budget_mib(
                &request.kind,
                &mode,
                disk.kind == "HDD",
                free
            ));
        }
        if request.kind == "benchmark" {
            jobs::check_engine()?;
        }
        let permit = self.reserve()?;
        self.job_cancel.store(false, Ordering::SeqCst);
        let job = json!({"id":uuid::Uuid::new_v4().simple().to_string(),"kind":request.kind,"disk_id":disk.id,"model":disk.model,"letter":request.letter,"options":request.options,"status":"preparing","phase":self.t("Disk kimliği doğrulanıyor", "Verifying drive identity"),"progress":0,"completed":0,"total":200,"results":[],"blocks":[],"summary":{},"damaged_files":[],"read_bytes":0,"write_bytes":0,"prepared_bytes":0,"started_at":Utc::now().to_rfc3339(),"finished_at":null,"error":null,"cleanup_error":null});
        *lock(&self.job) = job.clone();
        let core = self.clone();
        let worker = std::thread::Builder::new()
            .name("disk-job".into())
            .spawn(move || {
                let _permit = permit;
                jobs::run(&core, &request, &disk);
            })
            .map_err(|e| {
                let mut job = lock(&self.job);
                job["status"] = json!("failed");
                job["error"] = json!(e.to_string());
                e.to_string()
            })?;
        let mut workers = lock(&self.workers);
        let mut index = 0;
        while index < workers.len() {
            if workers[index].is_finished() {
                let _ = workers.remove(index).join();
            } else {
                index += 1;
            }
        }
        workers.push(worker);
        Ok(job)
    }

    pub fn cancel_job(&self, id: &str) -> Result<Value, String> {
        let mut job = lock(&self.job);
        if job["id"] != id {
            return Err(self
                .t(
                    "Durdurulacak iş kimliği değişti.",
                    "The job to stop has changed.",
                )
                .into());
        }
        if matches!(
            job["status"].as_str(),
            Some("preparing" | "running" | "cancelling")
        ) && job["finished_at"].is_null()
        {
            self.job_cancel.store(true, Ordering::SeqCst);
            job["status"] = json!("cancelling");
            job["phase"] = json!(self.t(
                "Durduruluyor ve geçici dosya temizleniyor",
                "Stopping and cleaning up temporary files"
            ));
        }
        Ok(job.clone())
    }

    pub fn disk_action(
        &self,
        id: &str,
        action: &str,
        confirmation: Option<&str>,
        letter: Option<&str>,
    ) -> Result<Value, String> {
        if !matches!(
            action,
            "logs" | "short_test" | "long_test" | "abort_test" | "retrim"
        ) {
            return Err(self
                .t("Desteklenmeyen işlem.", "Unsupported operation.")
                .into());
        }
        if action == "logs" && self.config.snapshot_dir.is_some() {
            let snapshots = lock(&self.snapshots);
            let snapshot = snapshots
                .get(id)
                .ok_or(self.t("Disk bulunamadı.", "Drive not found."))?;
            return Ok(Self::logs(snapshot, self.is_en()));
        }
        let disk = self.live_disk(id)?;
        if action != "logs" {
            if confirmation != Some(&format!("{action}:{id}")) {
                return Err(self
                    .t("İşlem onayı eksik.", "Operation confirmation is missing.")
                    .into());
            }
            self.require_write_unlocked(action)?;
            if !platform::is_admin() {
                return Err(self
                    .t(
                        "Bu işlem için yönetici olarak başlatın.",
                        "Start the app as Administrator for this operation.",
                    )
                    .into());
            }
        }
        let _permit = self.reserve()?;
        self.job_cancel.store(false, Ordering::SeqCst);
        let mut target = Vec::new();
        if !disk.device_type.is_empty() && disk.device_type != "auto" {
            target.push("-d".into());
            target.push(disk.device_type.clone());
        }
        target.push(disk.device.clone());
        let current = self.read_disk_smart(&disk, &self.stop, &["-i"])?;
        if normalise(&current).id != disk.id
            || current["smartctl"]["exit_status"].as_u64().unwrap_or(7) & 7 != 0
        {
            return Err(self
                .t(
                    "Aygıt değişti / kimliği okunamıyor. İşlem iptal edildi.",
                    "The device changed or its identity cannot be read. Operation cancelled.",
                )
                .into());
        }
        if action == "logs" {
            #[cfg(target_os = "linux")]
            if disk.protocol.as_deref() == Some("NVMe")
                && crate::nvme_ioctl::validate_nvme_block_device_path(&disk.device)
            {
                if let Ok(native) = crate::platform_linux::query_native_nvme_logs(&disk.device) {
                    return Ok(Self::logs(&native, self.is_en()));
                }
            }
            let mut args = vec!["-a".into()];
            args.extend(target);
            return match platform::smart(&self.config.smartctl, &args, &self.stop) {
                Ok(snap) => Ok(Self::logs(&snap, self.is_en())),
                Err(err) => {
                    if self.stop.load(Ordering::SeqCst) || err == crate::process::CANCELLED {
                        return Err(crate::process::CANCELLED.into());
                    }
                    #[cfg(target_os = "linux")]
                    if disk.protocol.as_deref() == Some("NVMe") {
                        if let Ok(native) =
                            crate::platform_linux::query_native_nvme_logs(&disk.device)
                        {
                            return Ok(Self::logs(&native, self.is_en()));
                        }
                    }
                    if let Some(native) = platform::native_nvme_logs_snapshot_for_disk(&disk) {
                        Ok(Self::logs(&native, self.is_en()))
                    } else {
                        Err(err)
                    }
                }
            };
        }
        let inventory = platform::inventory(&self.stop)?;
        platform::verify_disk_mapping(&self.disks()?, &disk, &inventory)?;
        if action == "retrim" {
            if disk.kind == "HDD" {
                return Err(self
                    .t(
                        "ReTrim yalnız SSD için sunulur.",
                        "ReTrim is available for SSDs only.",
                    )
                    .into());
            }
            let letter = letter.ok_or(self.t("Bölüm seçin.", "Select a volume."))?;
            jobs::validate_target(self, &disk, letter, 0, false, false)?;
            #[cfg(target_os = "linux")]
            {
                return crate::platform_linux::fstrim_volume(letter);
            }
            #[cfg(not(target_os = "linux"))]
            {
                let mut args = vec![
                    "-DriveLetter".into(),
                    letter.into(),
                    "-ExpectedSerial".into(),
                    disk.os_serial.unwrap_or_default(),
                    "-ExpectedModel".into(),
                    disk.os_model.unwrap_or(disk.model),
                ];
                if let Some(num) = disk.os_disk_number {
                    args.push("-ExpectedDiskNumber".into());
                    args.push(num.to_string());
                }
                return platform::powershell("ReTrim", &args, &self.stop, 180);
            }
        }
        if disk.capabilities["self_test"] != true {
            return Err(self
                .t(
                    "Aygıt dahili test desteği bildirmiyor.",
                    "The device does not report built-in self-test support.",
                )
                .into());
        }
        let mut args = if action == "abort_test" {
            vec!["-X".into()]
        } else {
            vec![
                "-t".into(),
                if action == "short_test" {
                    "short".into()
                } else {
                    "long".into()
                },
            ]
        };
        args.extend(target);
        let result = platform::smart(&self.config.smartctl, &args, &self.stop)?;
        if result["smartctl"]["exit_status"].as_u64().unwrap_or(7) & 7 != 0 {
            return Err(self
                .t(
                    "Aygıt komutu kabul etmedi.",
                    "The device did not accept the command.",
                )
                .into());
        }
        Ok(
            json!({"status":"requested","message":self.t("Komut aygıta gönderildi. Tamamlanma durumunu günlükten izleyin.", "Command sent to the device. Monitor completion in the SMART logs."),"details":result["smartctl"]["messages"]}),
        )
    }

    fn logs(snapshot: &Value, en: bool) -> Value {
        let mut logs = json!({});
        for key in [
            "nvme_error_information_log",
            "nvme_self_test_log",
            "ata_smart_error_log",
            "ata_smart_self_test_log",
            "ata_smart_selective_self_test_log",
        ] {
            if !snapshot[key].is_null() {
                logs[key] = snapshot[key].clone();
            }
        }
        json!({"status":"read","logs":logs,"note":crate::i18n::pick(en, "Günlük okuması test başlatmaz. Desteklenmeyen komutlar hata günlüğü sayısını artırabilir.", "Reading logs does not start a test. Unsupported commands may increment the error log counter.")})
    }

    pub fn optimize_action(&self, req: OptimizeRequest) -> Result<Value, String> {
        let result = crate::optimize::execute(self, &req)?;
        if req.action != "query_op_bounds" && self.refresh_now().is_err() {
            self.refresh();
        }
        Ok(result)
    }

    pub fn optimizations(&self) -> Result<Value, String> {
        lock(&self.store).list_optimizations()
    }

    pub fn shutdown(&self) {
        let busy = lock(&self.busy.0);
        self.stop.store(true, Ordering::SeqCst);
        self.job_cancel.store(true, Ordering::SeqCst);
        *lock(&self.wake.0) = true;
        self.wake.1.notify_all();
        let busy = self
            .busy
            .1
            .wait_while(busy, |busy| *busy)
            .unwrap_or_else(|e| e.into_inner());
        drop(busy);
        let workers = std::mem::take(&mut *lock(&self.workers));
        for worker in workers {
            let _ = worker.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usb_target_for_device_extracts_usb_metadata_from_inventory() {
        let inv = json!({
            "disks": [
                {
                    "number": 2,
                    "device_path": "/dev/sdb",
                    "bus_type": 7,
                    "usb_id": "152d:0583",
                    "serial": "JM583-USB-01",
                    "model": "JMicron USB NVMe"
                },
                {
                    "number": 0,
                    "device_path": "/dev/nvme0n1",
                    "bus_type": 17,
                    "serial": "NVME-0",
                    "model": "Internal NVMe"
                }
            ]
        });
        let linux_usb = usb_target_for_device(&inv, "/dev/sdb");
        assert!(linux_usb.is_usb);
        assert_eq!(linux_usb.cache_key, "usb:152d:0583:JM583-USB-01");

        let win_usb = usb_target_for_device(&inv, "/dev/pd2");
        assert!(win_usb.is_usb);
        assert_eq!(win_usb.cache_key, "usb:152d:0583:JM583-USB-01");

        let internal = usb_target_for_device(&inv, "/dev/nvme0n1");
        assert!(!internal.is_usb);
    }

    #[cfg(unix)]
    #[test]
    fn core_probe_smart_target_probes_mock_smartctl_shim_and_uses_sqlite_cache() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let shim_path = dir.path().join("mock-smartctl");
        let log_path = dir.path().join("calls.log");
        let script = format!(
            "#!/usr/bin/env sh\necho \"$*\" >> \"{}\"\ncase \"$*\" in\n  *\"-d sntjmicron\"*)\n    printf '{{\"model_name\":\"USB Enclosure JM583\",\"serial_number\":\"SN-JM-1\",\"device\":{{\"name\":\"/dev/sdb\",\"type\":\"sntjmicron\",\"protocol\":\"NVMe\"}},\"smartctl\":{{\"exit_status\":0}},\"smart_status\":{{\"passed\":true}},\"nvme_smart_health_information_log\":{{\"temperature\":41}}}}'\n    exit 0\n    ;;\n  *)\n    printf '{{\"smartctl\":{{\"exit_status\":2,\"messages\":[{{\"string\":\"Unknown USB bridge [0x152d:0x0583]\"}}]}}}}'\n    exit 2\n    ;;\nesac\n",
            log_path.display()
        );
        std::fs::write(&shim_path, script).unwrap();
        std::fs::set_permissions(&shim_path, std::fs::Permissions::from_mode(0o755)).unwrap();

        let core = Core::new(Config {
            smartctl: shim_path,
            data_dir: dir.path().join("data"),
            snapshot_dir: None,
        })
        .unwrap();
        let target = UsbProbeTarget::new(
            "/dev/sdb",
            true,
            Some("152d:0583"),
            Some("SN-JM-1"),
            Some("USB Enclosure JM583"),
        );

        let first = core
            .probe_smart_target("/dev/sdb", Some("sat"), Some(&target))
            .unwrap();
        assert_eq!(first["device"]["type"], "sntjmicron");
        assert_eq!(first["model_name"], "USB Enclosure JM583");

        let calls_before = std::fs::read_to_string(&log_path).unwrap();
        let lines_before = calls_before.lines().count();
        assert!(lines_before >= 3);

        // Second call hits SQLite cache directly with `-d sntjmicron` in a single invocation!
        let second = core
            .probe_smart_target("/dev/sdb", Some("sat"), Some(&target))
            .unwrap();
        assert_eq!(second["device"]["type"], "sntjmicron");
        let calls_after = std::fs::read_to_string(&log_path).unwrap();
        let lines_after = calls_after.lines().count();
        assert_eq!(lines_after, lines_before + 1);
        assert!(calls_after
            .lines()
            .last()
            .unwrap()
            .contains("-d sntjmicron"));

        core.shutdown();
    }

    #[test]
    fn analyze_space_with_options_forwards_filters_safely() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("note.txt"), vec![b'x'; 256]).unwrap();
        std::fs::write(tmp.path().join("video.mp4"), vec![b'y'; 4096]).unwrap();

        let core = Core::new(Config {
            smartctl: PathBuf::from("smartctl"),
            data_dir: data_dir.path().to_path_buf(),
            snapshot_dir: Some(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")),
        })
        .unwrap();

        assert!(core
            .analyze_space_with_options("   ", crate::space_map::SpaceScanOptions::default())
            .is_err());
        let val = core
            .analyze_space_with_options(
                &tmp.path().to_string_lossy(),
                crate::space_map::SpaceScanOptions {
                    min_file_bytes: Some(1024),
                    category_filter: Some("media".into()),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(val["file_count"], 1);
        assert_eq!(val["deduplicated_bytes"], 4096);
        assert_eq!(val["category_filter"], "media");
        assert_eq!(val["min_file_bytes"], 1024);

        core.shutdown();
    }

    #[test]
    fn resolve_source_volume_strips_windows_verbatim_prefix() {
        let mut disk = model::normalise(&json!({}));
        disk.volumes = vec![json!({"letter": "/"}), json!({"letter": "/mnt/data"})];

        assert_eq!(
            Core::resolve_source_volume(&disk, r"C:\App\bin"),
            Some("C".into())
        );
        assert_eq!(
            Core::resolve_source_volume(&disk, r"\\?\d:\Data\file.bin"),
            Some("D".into())
        );
        assert_eq!(
            Core::resolve_source_volume(&disk, r"\\?\UNC\server\share\file"),
            None
        );
        assert_eq!(
            Core::resolve_source_volume(&disk, "/mnt/data/projects/foo"),
            Some("/mnt/data".into())
        );
        assert_eq!(Core::resolve_source_volume(&disk, "relative/path"), None);
    }

    #[test]
    fn write_preferences_uses_unique_temp_and_cleans_up_on_rename_error() {
        let ok_dir = tempfile::tempdir().unwrap();
        let ok_core = Core::new(Config {
            smartctl: PathBuf::from("smartctl"),
            data_dir: ok_dir.path().to_path_buf(),
            snapshot_dir: None,
        })
        .unwrap();
        ok_core.set_auto_check_updates(false).unwrap();
        assert!(ok_dir.path().join("preferences.json").is_file());
        let ok_tmps: Vec<_> = std::fs::read_dir(ok_dir.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(ok_tmps.is_empty());
        ok_core.shutdown();

        let err_dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(err_dir.path().join("preferences.json")).unwrap();
        let err_core = Core::new(Config {
            smartctl: PathBuf::from("smartctl"),
            data_dir: err_dir.path().to_path_buf(),
            snapshot_dir: None,
        })
        .unwrap();
        assert!(err_core.set_auto_check_updates(false).is_err());
        let err_tmps: Vec<_> = std::fs::read_dir(err_dir.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(err_tmps.is_empty());
        err_core.shutdown();
    }

    #[test]
    fn require_write_unlocked_respects_language_and_guard_state() {
        let dir = tempfile::tempdir().unwrap();
        let core = Core::new(Config {
            smartctl: PathBuf::from("smartctl"),
            data_dir: dir.path().to_path_buf(),
            snapshot_dir: None,
        })
        .unwrap();

        core.set_preferences(false, None, Some("en"), Some(true))
            .unwrap();
        let en_err = core.require_write_unlocked("benchmark").unwrap_err();
        assert!(en_err.contains("Read-Only Guard"));
        assert!(en_err.contains("benchmark"));

        core.set_preferences(false, None, Some("tr"), Some(true))
            .unwrap();
        let tr_err = core.require_write_unlocked("benchmark").unwrap_err();
        assert!(tr_err.contains("Salt-okunur"));
        assert!(tr_err.contains("benchmark"));

        core.set_preferences(false, None, Some("en"), Some(false))
            .unwrap();
        assert!(core.require_write_unlocked("benchmark").is_ok());

        core.shutdown();
    }
}
