use crate::{
    core::{Config, Core, JobRequest},
    optimize::OptimizeRequest,
    report,
};
use serde_json::{json, Value};
use std::{
    collections::HashSet,
    path::PathBuf,
    sync::{atomic::Ordering, Arc},
    time::Duration,
};
use tauri::{
    image::Image,
    menu::{CheckMenuItem, Menu, MenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
    Emitter, Manager, State,
};
use tauri_plugin_dialog::DialogExt;
use tauri_plugin_notification::NotificationExt;

#[cfg(windows)]
mod app_cache;
#[cfg(windows)]
mod quick_open;
#[cfg(windows)]
mod write_monitor;
#[cfg(windows)]
pub use quick_open::show_folder;
#[tauri::command]
async fn app_cache_config(
    app: tauri::AppHandle,
    core: State<'_, Arc<Core>>,
    enabled: Option<bool>,
    add: bool,
    auto_select: Option<bool>,
) -> Result<Value, String> {
    #[cfg(not(windows))]
    {
        let _ = (app, core, enabled, add, auto_select);
        Err("Windows only".into())
    }
    #[cfg(windows)]
    {
        if core.config.snapshot_dir.is_some() {
            return Err(core
                .t("Kayıt modunda kullanılamaz.", "Unavailable in replay.")
                .into());
        }
        let cache = app.state::<Arc<app_cache::Cache>>().inner().clone();
        let en = core.is_en();
        tauri::async_runtime::spawn_blocking(move||{
            if add {
                if let Some(selected)=app.dialog().file().add_filter("Application", &["exe"]).blocking_pick_file(){
                    cache.update(None,Some(selected.into_path().map_err(|e|e.to_string())?),None)?;
                }
            } else if let Some(value)=enabled{
                let previous=cache.enabled();
                cache.update(Some(value),None,None)?;
                if let Err(e)=crate::optimize::user_start_entry(value,en,"SSDSentinelAppCache","--app-cache-minimized"){
                    cache.update(Some(previous),None,None)?;return Err(e);
                }
            } else if let Some(v)=auto_select {
                cache.update(None,None,Some(v))?;
            }
            Ok(json!({"enabled":cache.enabled(),"autoSelect":cache.auto_select(),"status":crate::core::lock(&cache.status).clone()}))
        }).await.map_err(|e|e.to_string())?
    }
}
#[tauri::command]
async fn hdd_quick_open(
    app: tauri::AppHandle,
    core: State<'_, Arc<Core>>,
    folder: bool,
) -> Result<Value, String> {
    if core.config.snapshot_dir.is_some() {
        return Err(core
            .t("Kayıt modunda kullanılamaz.", "Unavailable in replay.")
            .into());
    }
    #[cfg(not(windows))]
    {
        let _ = (app, folder);
        Err(core.t("Windows gereklidir.", "Windows is required.").into())
    }
    #[cfg(windows)]
    {
        let core = core.inner().clone();
        tauri::async_runtime::spawn_blocking(move || {
            if folder {
                if crate::platform::is_admin() {
                    return Err(core
                        .t(
                            "Klasör penceresi için Sentinel’i standart kullanıcı olarak aç.",
                            "Run Sentinel as a standard user to open a folder.",
                        )
                        .into());
                }
                let Some(selected) = app.dialog().file().blocking_pick_folder() else {
                    return Ok(Value::Null);
                };
                let path = selected.into_path().map_err(|e| e.to_string())?;
                if !quick_open::local_folder(&path) {
                    return Err(core
                        .t(
                            "Sabit yerel diskte bir klasör seç.",
                            "Select a folder on a fixed local drive.",
                        )
                        .into());
                }
                let mut child =
                    std::process::Command::new(std::env::current_exe().map_err(|e| e.to_string())?)
                        .arg("--hdd-folder")
                        .arg(path)
                        .spawn()
                        .map_err(|e| e.to_string())?;
                std::thread::spawn(move || {
                    let _ = child.wait();
                });
                Ok(json!(true))
            } else {
                let Some(selected) = app.dialog().file().blocking_pick_files() else {
                    return Ok(Value::Null);
                };
                if selected.len() > 256 {
                    return Err(core
                        .t(
                            "Bir seferde en fazla 256 dosya seç.",
                            "Select up to 256 files at a time.",
                        )
                        .into());
                }
                let paths = selected
                    .into_iter()
                    .map(|f| f.into_path())
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(|e| e.to_string())?;
                let _permit = core.reserve()?;
                Ok(json!(quick_open::prepare(paths)))
            }
        })
        .await
        .map_err(|e| e.to_string())?
    }
}
#[tauri::command]
fn get_state(core: State<'_, Arc<Core>>) -> Value {
    core.state()
}
#[tauri::command]
fn refresh(core: State<'_, Arc<Core>>) {
    core.refresh();
}
#[tauri::command]
fn get_history(core: State<'_, Arc<Core>>, disk_id: String) -> Result<Value, String> {
    core.history(&disk_id)
}
#[tauri::command]
fn get_events(core: State<'_, Arc<Core>>, disk_id: Option<String>) -> Result<Value, String> {
    core.events(disk_id.as_deref())
}
#[tauri::command]
fn get_jobs(
    core: State<'_, Arc<Core>>,
    kind: String,
    disk_id: Option<String>,
) -> Result<Value, String> {
    core.saved_jobs(&kind, disk_id.as_deref())
}
#[tauri::command]
fn get_health_forecast(core: State<'_, Arc<Core>>, disk_id: String) -> Result<Value, String> {
    core.health_forecast(&disk_id)
}
#[tauri::command]
fn get_surface_checkpoint(core: State<'_, Arc<Core>>, disk_id: String) -> Result<Value, String> {
    Ok(core.surface_checkpoint(&disk_id)?.unwrap_or(Value::Null))
}
#[tauri::command]
fn clear_surface_checkpoint(core: State<'_, Arc<Core>>, disk_id: String) -> Result<(), String> {
    core.clear_surface_checkpoint(&disk_id)
}
#[tauri::command]
async fn start_job(core: State<'_, Arc<Core>>, request: JobRequest) -> Result<Value, String> {
    let core = core.inner().clone();
    tauri::async_runtime::spawn_blocking(move || core.start_job(request))
        .await
        .map_err(|e| e.to_string())?
}
#[tauri::command]
fn cancel_job(core: State<'_, Arc<Core>>, id: String) -> Result<Value, String> {
    core.cancel_job(&id)
}
#[tauri::command]
async fn disk_action(
    core: State<'_, Arc<Core>>,
    disk_id: String,
    action: String,
    confirmation: Option<String>,
    letter: Option<String>,
) -> Result<Value, String> {
    let core = core.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        core.disk_action(
            &disk_id,
            &action,
            confirmation.as_deref(),
            letter.as_deref(),
        )
    })
    .await
    .map_err(|e| e.to_string())?
}
#[tauri::command]
async fn optimize_action(
    core: State<'_, Arc<Core>>,
    request: OptimizeRequest,
) -> Result<Value, String> {
    let core = core.inner().clone();
    tauri::async_runtime::spawn_blocking(move || core.optimize_action(request))
        .await
        .map_err(|e| e.to_string())?
}
#[tauri::command]
fn get_optimizations(core: State<'_, Arc<Core>>) -> Result<Value, String> {
    core.optimizations()
}
#[tauri::command]
async fn analyze_storage_tiering(
    core: State<'_, Arc<Core>>,
    disk_id: String,
    letter: String,
) -> Result<Value, String> {
    let core = core.inner().clone();
    tauri::async_runtime::spawn_blocking(move || core.analyze_storage_tiering(&disk_id, &letter))
        .await
        .map_err(|e| e.to_string())?
}
#[tauri::command]
async fn relocate_tier_item(
    core: State<'_, Arc<Core>>,
    disk_id: String,
    source_path: String,
    target_letter: String,
    direction: String,
    confirmation: String,
) -> Result<Value, String> {
    let core = core.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        core.relocate_tier_item(
            &disk_id,
            &source_path,
            &target_letter,
            &direction,
            &confirmation,
        )
    })
    .await
    .map_err(|e| e.to_string())?
}
#[tauri::command]
async fn rollback_tier_move(
    core: State<'_, Arc<Core>>,
    move_id: String,
    confirmation: String,
) -> Result<Value, String> {
    let core = core.inner().clone();
    tauri::async_runtime::spawn_blocking(move || core.rollback_tier_move(&move_id, &confirmation))
        .await
        .map_err(|e| e.to_string())?
}
#[tauri::command]
fn list_tier_moves(core: State<'_, Arc<Core>>) -> Result<Value, String> {
    core.list_tier_moves()
}
#[tauri::command]
async fn analyze_dev_workspace(
    core: State<'_, Arc<Core>>,
    disk_id: String,
    letter: String,
    custom_root: Option<String>,
) -> Result<Value, String> {
    let core = core.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        core.analyze_dev_workspace(&disk_id, &letter, custom_root.as_deref())
    })
    .await
    .map_err(|e| e.to_string())?
}
#[tauri::command]
async fn clean_dev_artifact(
    core: State<'_, Arc<Core>>,
    disk_id: String,
    artifact_path: String,
    confirmation: String,
) -> Result<Value, String> {
    let core = core.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        core.clean_dev_artifact(&disk_id, &artifact_path, &confirmation)
    })
    .await
    .map_err(|e| e.to_string())?
}
#[tauri::command]
async fn pick_dev_folder(app: tauri::AppHandle) -> Result<Option<String>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let Some(selected) = app.dialog().file().blocking_pick_folder() else {
            return Ok(None);
        };
        let path = selected.into_path().map_err(|e| e.to_string())?;
        Ok(Some(path.to_string_lossy().into_owned()))
    })
    .await
    .map_err(|e| e.to_string())?
}
#[tauri::command]
fn restart_as_admin(app: tauri::AppHandle, core: State<'_, Arc<Core>>) -> Result<Value, String> {
    let en = core.is_en();
    #[cfg(windows)]
    {
        use std::ptr::{null, null_mut};
        use windows_sys::Win32::UI::Shell::ShellExecuteW;
        use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

        let _ = en;
        if crate::platform::is_admin() {
            return Ok(json!({"relaunching":false,"already_admin":true}));
        }
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let mut params = vec!["--elevated-relaunch".to_owned()];
        for arg in std::env::args().skip(1) {
            if matches!(
                arg.as_str(),
                "--portable" | "--minimized" | "--app-cache-minimized"
            ) {
                params.push(arg);
            }
        }
        let wide = |s: &str| -> Vec<u16> { s.encode_utf16().chain(Some(0)).collect() };
        let op_w = wide("runas");
        let exe_w = wide(&exe.to_string_lossy());
        let params_w = wide(&params.join(" "));
        let dir_w = exe
            .parent()
            .map(|p| wide(&p.to_string_lossy()))
            .unwrap_or_else(|| vec![0]);
        let res = unsafe {
            ShellExecuteW(
                null_mut(),
                op_w.as_ptr(),
                exe_w.as_ptr(),
                params_w.as_ptr(),
                if dir_w.len() > 1 {
                    dir_w.as_ptr()
                } else {
                    null()
                },
                SW_SHOWNORMAL,
            )
        };
        if (res as isize) > 32 {
            let handle = app.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(80));
                if let Some(core) = handle.try_state::<Arc<Core>>() {
                    core.shutdown();
                }
                handle.exit(0);
            });
            Ok(json!({"relaunching":true}))
        } else {
            Ok(json!({"relaunching":false,"cancelled":true}))
        }
    }
    #[cfg(target_os = "linux")]
    {
        let _ = (app, en);
        crate::linux_priv::authenticate()?;
        core.refresh();
        Ok(json!({"relaunching": false, "elevated": true}))
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        let _ = app;
        Err(crate::i18n::pick(
            en,
            "Yönetici yükseltmesi yalnız Windows veya Linux Polkit üzerinde desteklenir.",
            "Administrator elevation requires Windows UAC or Linux Polkit.",
        )
        .into())
    }
}
struct TrayMenus {
    #[cfg(windows)]
    writes: CheckMenuItem<tauri::Wry>,
    show: MenuItem<tauri::Wry>,
    refresh: MenuItem<tauri::Wry>,
    minimise: CheckMenuItem<tauri::Wry>,
    quit: MenuItem<tauri::Wry>,
}

fn apply_tray_language(menus: &TrayMenus, lang: &str) {
    let en = lang == "en";
    let _ = menus.show.set_text(if en {
        "Show window"
    } else {
        "Pencereyi göster"
    });
    let _ = menus
        .refresh
        .set_text(if en { "Refresh now" } else { "Şimdi yenile" });
    let _ = menus.minimise.set_text(if en {
        "Minimize to tray on close"
    } else {
        "Kapatınca tepsiye küçült"
    });
    #[cfg(windows)]
    let _ = menus.writes.set_text(if en {
        "High write alerts (10 GiB in 5 min, this session)"
    } else {
        "Yüksek yazma uyarısı (5 dk içinde 10 GiB, bu oturum)"
    });
    let _ = menus.quit.set_text(if en { "Quit" } else { "Çıkış" });
}

pub fn format_tray_tooltip(disks: &[Value], replay: bool, lang: &str) -> String {
    let header = if replay {
        if lang == "en" {
            "SSD Sentinel · Replay mode"
        } else {
            "SSD Sentinel · Kayıt modu"
        }
    } else {
        "SSD Sentinel"
    };
    if disks.is_empty() {
        return header.to_owned();
    }
    let lines = disks
        .iter()
        .map(|d| {
            let model = d["model"].as_str().unwrap_or("?");
            let health = d["health"]["percent"]
                .as_u64()
                .map(|p| format!("{p}%"))
                .unwrap_or_else(|| "—".into());
            let temp = d["metrics"]["temperature_c"]
                .as_f64()
                .filter(|t| t.is_finite())
                .map(|t| format!("{}°C", t.round() as i64))
                .unwrap_or_else(|| "—".into());
            format!("{model} · {health} · {temp}")
        })
        .collect::<Vec<_>>()
        .join("\n");
    format!("{header}\n{lines}")
}

/// Notification body for a stored event. Stored messages are canonical Turkish; for the
/// English UI they are rebuilt from the event code and the numbers embedded in the message.
pub fn format_event_notification(event: &Value, lang: &str) -> String {
    let message = event["message"].as_str().unwrap_or("");
    if lang != "en" {
        return message.to_owned();
    }
    let code = event["code"].as_str().unwrap_or("");
    let numbers = |text: &str| -> Vec<String> {
        text.split(|c: char| !c.is_ascii_digit())
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect()
    };
    if code == "health-drop" {
        let n = numbers(message);
        return if n.len() >= 2 {
            format!("Health / endurance dropped from {}% to {}%.", n[0], n[1])
        } else {
            "Health / endurance dropped.".into()
        };
    }
    if let Some(key) = code.strip_prefix("counter:") {
        let rest = message.strip_prefix(key).unwrap_or(message);
        let n = numbers(rest);
        return if n.len() >= 2 {
            format!("Counter {key} increased from {} to {}.", n[0], n[1])
        } else {
            format!("Counter {key} increased.")
        };
    }
    "A new SMART alert was recorded.".into()
}

pub const DEFAULT_UPDATE_REPO: &str = "yuefdev/ssd-sentinel";

pub fn resolve_update_repo(compile_time: Option<&str>, runtime: Option<&str>) -> Option<String> {
    let explicit = runtime
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| compile_time.map(str::trim).filter(|s| !s.is_empty()));
    let raw = match explicit {
        Some(s) if matches!(s.to_ascii_lowercase().as_str(), "none" | "off" | "disabled") => {
            return None;
        }
        Some(s) => s,
        None => DEFAULT_UPDATE_REPO,
    };
    if raw.contains("..") {
        return None;
    }
    let (owner, repo) = raw.split_once('/')?;
    if owner.is_empty() || repo.is_empty() || repo.contains('/') {
        return None;
    }
    let valid_part = |p: &str| {
        p.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    };
    if !valid_part(owner) || !valid_part(repo) {
        return None;
    }
    Some(format!("{owner}/{repo}"))
}

pub fn validate_github_release_url(url: &str, repo: &str) -> Result<(), String> {
    validate_github_release_url_lang(url, repo, false)
}

pub fn validate_github_release_url_lang(url: &str, repo: &str, en: bool) -> Result<(), String> {
    if url.is_empty()
        || url.chars().any(|c| c.is_control() || c.is_whitespace())
        || url.contains("..")
        || url.contains('\\')
    {
        return Err(
            crate::i18n::pick(en, "Geçersiz sürüm bağlantısı.", "Invalid release link.").into(),
        );
    }
    let base = format!("https://github.com/{repo}");
    let releases = format!("{base}/releases");
    if url == base
        || url == releases
        || url.starts_with(&format!("{releases}/"))
        || url.starts_with(&format!("{releases}?"))
    {
        Ok(())
    } else {
        Err(crate::i18n::pick(
            en,
            "Sürüm bağlantısı yalnızca resmi GitHub deposu altında açılabilir.",
            "The release link can only be opened under the official GitHub repository.",
        )
        .into())
    }
}

pub fn is_allowed_download_host(host: &str) -> bool {
    matches!(
        host.to_ascii_lowercase().as_str(),
        "github.com"
            | "api.github.com"
            | "objects.githubusercontent.com"
            | "release-assets.githubusercontent.com"
            | "github-releases.githubusercontent.com"
    )
}

pub fn parse_https_url(url: &str) -> Result<(String, String), String> {
    if url.is_empty() || url.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err("Geçersiz HTTPS bağlantısı.".into());
    }
    let rest = url
        .strip_prefix("https://")
        .ok_or_else(|| "Yalnız HTTPS bağlantıları desteklenir.".to_owned())?;
    let (host_raw, path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, "/"),
    };
    if host_raw.is_empty() || host_raw.contains(['@', ':']) {
        return Err("Geçersiz uzak sunucu adresi.".into());
    }
    Ok((host_raw.to_ascii_lowercase(), path.to_owned()))
}

pub fn parse_sha256_for_asset(manifest: &str, asset_name: &str) -> Option<String> {
    let normalize_sep = |s: &str| -> String {
        s.chars()
            .map(|c| match c {
                ' ' | '.' | '-' => '-',
                _ => c.to_ascii_lowercase(),
            })
            .collect()
    };
    let target = asset_name.trim().trim_start_matches("./");
    let target_norm = normalize_sep(target);
    for line in manifest.lines() {
        let trimmed = line.trim().trim_start_matches('\u{feff}');
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut parts = trimmed.splitn(2, char::is_whitespace);
        let hash = parts.next()?.trim();
        let raw_name = parts
            .next()?
            .trim()
            .trim_start_matches('*')
            .trim_start_matches("./");
        let base = raw_name.rsplit(['/', '\\']).next().unwrap_or(raw_name);
        if hash.len() == 64
            && hash.bytes().all(|b| b.is_ascii_hexdigit())
            && (raw_name.eq_ignore_ascii_case(target)
                || base.eq_ignore_ascii_case(target)
                || normalize_sep(base) == target_norm)
        {
            return Some(hash.to_ascii_lowercase());
        }
    }
    None
}

pub fn select_release_assets(release: &Value) -> (Option<(String, String, u64)>, Option<String>) {
    select_release_assets_for_mode(release, false)
}

/// Picks the release asset matching the running edition: the NSIS `*-setup.exe` for installed
/// builds, or the `*-portable.zip` for portable builds, plus the `SHA256SUMS.txt` manifest.
pub fn select_release_assets_for_mode(
    release: &Value,
    portable: bool,
) -> (Option<(String, String, u64)>, Option<String>) {
    let suffix = if portable {
        "-portable.zip"
    } else {
        "-setup.exe"
    };
    let Some(assets) = release["assets"].as_array() else {
        return (None, None);
    };
    let mut setup_asset: Option<(String, String, u64)> = None;
    let mut sha_url: Option<String> = None;
    for asset in assets {
        let Some(name) = asset["name"].as_str() else {
            continue;
        };
        let Some(url) = asset["browser_download_url"].as_str() else {
            continue;
        };
        if !url.starts_with("https://") {
            continue;
        }
        if name.eq_ignore_ascii_case("SHA256SUMS.txt") {
            sha_url = Some(url.to_owned());
        } else if name.to_ascii_lowercase().ends_with(suffix) {
            let size = asset["size"].as_u64().unwrap_or(0);
            let is_x64 = name.to_ascii_lowercase().contains("x64");
            if setup_asset.is_none() || is_x64 {
                setup_asset = Some((name.to_owned(), url.to_owned(), size));
            }
        }
    }
    (setup_asset, sha_url)
}

#[cfg(windows)]
fn winhttp_fetch(
    start_url: &str,
    accept: Option<&str>,
    user_agent: &str,
    timeout_ms: i32,
    max_bytes: usize,
    follow_redirects: usize,
) -> Result<(u32, Vec<u8>), String> {
    use std::ffi::c_void;
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::Networking::WinHttp::{
        WinHttpAddRequestHeaders, WinHttpCloseHandle, WinHttpConnect, WinHttpOpen,
        WinHttpOpenRequest, WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse,
        WinHttpSendRequest, WinHttpSetOption, WinHttpSetTimeouts,
        WINHTTP_ACCESS_TYPE_DEFAULT_PROXY, WINHTTP_ADDREQ_FLAG_ADD, WINHTTP_FLAG_SECURE,
        WINHTTP_OPTION_REDIRECT_POLICY, WINHTTP_OPTION_REDIRECT_POLICY_NEVER,
        WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_LOCATION, WINHTTP_QUERY_STATUS_CODE,
    };

    struct HInternet(*mut c_void);
    impl Drop for HInternet {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    WinHttpCloseHandle(self.0);
                }
            }
        }
    }
    let wide = |s: &str| -> Vec<u16> { s.encode_utf16().chain(Some(0)).collect() };
    let agent = wide(user_agent);
    let session = HInternet(unsafe {
        WinHttpOpen(
            agent.as_ptr(),
            WINHTTP_ACCESS_TYPE_DEFAULT_PROXY,
            null(),
            null(),
            0,
        )
    });
    if session.0.is_null() {
        return Err("Ağ oturumu açılamadı; sürüm kontrolü çevrimdışı.".into());
    }
    unsafe {
        WinHttpSetTimeouts(session.0, timeout_ms, timeout_ms, timeout_ms, timeout_ms);
    }

    let mut current_url = start_url.to_owned();
    for hop in 0..=follow_redirects {
        let (host, path) = parse_https_url(&current_url)?;
        if !is_allowed_download_host(&host) {
            return Err(format!(
                "İzin verilmeyen indirme sunucusu reddedildi: {host}"
            ));
        }
        let host_w = wide(&host);
        let connect = HInternet(unsafe { WinHttpConnect(session.0, host_w.as_ptr(), 443, 0) });
        if connect.0.is_null() {
            return Err("Güncelleme sunucusuna bağlanılamadı.".into());
        }
        let verb = wide("GET");
        let path_w = wide(&path);
        let req = HInternet(unsafe {
            WinHttpOpenRequest(
                connect.0,
                verb.as_ptr(),
                path_w.as_ptr(),
                null(),
                null(),
                null(),
                WINHTTP_FLAG_SECURE,
            )
        });
        if req.0.is_null() {
            return Err("Güncelleme isteği oluşturulamadı.".into());
        }
        let mut policy = WINHTTP_OPTION_REDIRECT_POLICY_NEVER;
        unsafe {
            WinHttpSetOption(
                req.0,
                WINHTTP_OPTION_REDIRECT_POLICY,
                (&mut policy as *mut u32).cast(),
                std::mem::size_of::<u32>() as u32,
            );
        }
        if let Some(hdr) = accept {
            let hdr_w = wide(hdr);
            unsafe {
                WinHttpAddRequestHeaders(req.0, hdr_w.as_ptr(), u32::MAX, WINHTTP_ADDREQ_FLAG_ADD);
            }
        }
        let sent = unsafe { WinHttpSendRequest(req.0, null(), 0, null(), 0, 0, 0) };
        if sent == 0 || unsafe { WinHttpReceiveResponse(req.0, null_mut()) } == 0 {
            return Err("İnternet bağlantısı yok veya zaman aşımına uğradı.".into());
        }
        let mut status_code: u32 = 0;
        let mut status_size: u32 = std::mem::size_of::<u32>() as u32;
        unsafe {
            WinHttpQueryHeaders(
                req.0,
                WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
                null(),
                (&mut status_code as *mut u32).cast(),
                &mut status_size,
                null_mut(),
            );
        }
        if matches!(status_code, 301 | 302 | 303 | 307 | 308) {
            if hop >= follow_redirects {
                return Err("Yönlendirme sınırı aşıldı.".into());
            }
            let mut loc_buf = [0u16; 2048];
            let mut loc_bytes: u32 = (loc_buf.len() * std::mem::size_of::<u16>()) as u32;
            let ok = unsafe {
                WinHttpQueryHeaders(
                    req.0,
                    WINHTTP_QUERY_LOCATION,
                    null(),
                    loc_buf.as_mut_ptr().cast(),
                    &mut loc_bytes,
                    null_mut(),
                )
            };
            if ok == 0 {
                return Err("Sunucu yönlendirme adresi bildirmedi.".into());
            }
            let units = (loc_bytes as usize) / std::mem::size_of::<u16>();
            let loc = String::from_utf16_lossy(&loc_buf[..units.min(loc_buf.len())]);
            current_url = loc.trim_end_matches('\0').to_owned();
            continue;
        }
        let mut body = Vec::new();
        let mut buf = [0u8; 8192];
        loop {
            let mut read = 0u32;
            if unsafe {
                WinHttpReadData(req.0, buf.as_mut_ptr().cast(), buf.len() as u32, &mut read)
            } == 0
                || read == 0
            {
                break;
            }
            if body.len().saturating_add(read as usize) > max_bytes {
                return Err("İndirilen güncelleme paketi boyut sınırını aştı.".into());
            }
            body.extend_from_slice(&buf[..read as usize]);
        }
        return Ok((status_code, body));
    }
    Err("İndirme yönlendirmesi tamamlanamadı.".into())
}

fn active_update_repo() -> Option<String> {
    let runtime_repo = std::env::var("SSD_SENTINEL_UPDATE_REPO").ok().filter(|v| {
        let low = v.trim().to_ascii_lowercase();
        // Only allow runtime env var to disable updates in release or elevated builds.
        cfg!(debug_assertions) && !crate::platform::is_admin()
            || matches!(low.as_str(), "none" | "off" | "disabled" | "false" | "0")
    });
    resolve_update_repo(
        option_env!("SSD_SENTINEL_UPDATE_REPO"),
        runtime_repo.as_deref(),
    )
}

fn parse_semver(tag: &str) -> (u64, u64, u64) {
    let clean = tag.trim().trim_start_matches(['v', 'V']);
    let mut parts = clean
        .split(['.', '-'])
        .filter_map(|p| p.parse::<u64>().ok());
    (
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
    )
}
#[tauri::command]
async fn check_updates(core: State<'_, Arc<Core>>) -> Result<Value, String> {
    // Only the Windows branch picks installer vs portable assets.
    #[cfg_attr(not(windows), allow(unused_variables))]
    let portable = core.is_portable();
    tauri::async_runtime::spawn_blocking(move || {
        let current = env!("CARGO_PKG_VERSION");
        let Some(repo) = active_update_repo() else {
            return Ok(json!({
                "repo": Value::Null,
                "current": current,
                "status": "unconfigured",
                "latest": null,
                "message": "Sürüm deposu henüz yapılandırılmadı; yeni sürümleri proje sayfasından kontrol edebilirsiniz.",
                "message_en": "Release repository is not configured yet; check the project page for updates."
            }));
        };
        #[cfg(windows)]
        {
            let api_url = format!("https://api.github.com/repos/{repo}/releases/latest");
            let releases_fallback = format!("https://github.com/{repo}/releases");
            let ua = format!("SSD-Sentinel/{current}");
            let (status_code, body) = match winhttp_fetch(
                &api_url,
                Some("Accept: application/vnd.github+json\r\n"),
                &ua,
                5000,
                512 * 1024,
                0,
            ) {
                Ok(v) => v,
                Err(msg) => {
                    return Ok(json!({
                        "repo": repo,
                        "current": current,
                        "status": "unreachable",
                        "latest": null,
                        "url": releases_fallback,
                        "message": msg,
                        "message_en": "Could not reach GitHub Releases API (offline or timed out)."
                    }));
                }
            };
            if status_code == 404 {
                return Ok(json!({
                    "repo": repo,
                    "current": current,
                    "status": "no_release",
                    "latest": null,
                    "url": releases_fallback,
                    "message": "Henüz yayımlanmış bir sürüm kaydı bulunamadı.",
                    "message_en": "No published release was found yet."
                }));
            }
            if status_code != 200 {
                return Ok(json!({
                    "repo": repo,
                    "current": current,
                    "status": "unreachable",
                    "latest": null,
                    "url": releases_fallback,
                    "message": format!("Sürüm servisi HTTP {status_code} döndürdü."),
                    "message_en": format!("Release service returned HTTP {status_code}.")
                }));
            }
            let parsed: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
            let Some(tag) = parsed["tag_name"].as_str() else {
                return Ok(json!({
                    "repo": repo,
                    "current": current,
                    "status": "no_release",
                    "latest": null,
                    "url": releases_fallback,
                    "message": "Yeni sürüm kaydı bulunamadı.",
                    "message_en": "No release tag was found."
                }));
            };
            let url = parsed["html_url"].as_str().unwrap_or(&releases_fallback);
            let (setup_asset, sha256_url) = select_release_assets_for_mode(&parsed, portable);
            let asset_kind = if portable { "portable_zip" } else { "installer" };
            let notes: Option<String> = parsed["body"].as_str().and_then(|s| {
                let trimmed = s.trim();
                if trimmed.is_empty() {
                    None
                } else {
                    Some(trimmed.chars().take(360).collect())
                }
            });
            let (asset_name, download_url, asset_size) = match setup_asset {
                Some((n, u, sz)) => (Some(n), Some(u), Some(sz)),
                None => (None, None, None),
            };
            if parse_semver(tag) > parse_semver(current) {
                Ok(json!({
                    "repo": repo,
                    "current": current,
                    "status": "update_available",
                    "portable": portable,
                    "asset_kind": asset_kind,
                    "latest": tag,
                    "url": url,
                    "download_url": download_url,
                    "asset_name": asset_name,
                    "asset_size": asset_size,
                    "sha256_url": sha256_url,
                    "notes": notes,
                    "message": format!("Yeni sürüm mevcut: {tag}"),
                    "message_en": format!("A new version is available: {tag}")
                }))
            } else {
                Ok(json!({
                    "repo": repo,
                    "current": current,
                    "status": "up_to_date",
                    "latest": tag,
                    "url": url,
                    "download_url": Value::Null,
                    "asset_name": Value::Null,
                    "asset_size": Value::Null,
                    "sha256_url": Value::Null,
                    "notes": Value::Null,
                    "message": "Güncel sürümü kullanıyorsunuz.",
                    "message_en": "You are using the latest version."
                }))
            }
        }
        #[cfg(target_os = "linux")]
        {
            let releases_fallback = format!("https://github.com/{repo}/releases");
            let agent = ureq::Agent::config_builder()
                .timeout_global(Some(Duration::from_secs(6)))
                .build()
                .new_agent();
            let api_url = format!("https://api.github.com/repos/{repo}/releases/latest");
            let Ok(mut resp) = agent
                .get(&api_url)
                .header("User-Agent", &format!("SSD-Sentinel/{current}"))
                .header("Accept", "application/vnd.github+json")
                .call()
            else {
                return Ok(json!({
                    "repo": repo,
                    "current": current,
                    "status": "unreachable",
                    "latest": null,
                    "url": releases_fallback,
                    "message": "GitHub Releases API erişilemedi.",
                    "message_en": "Could not reach GitHub Releases API (offline or timed out)."
                }));
            };
            let parsed: Value = resp.body_mut().read_json().unwrap_or(Value::Null);
            let Some(tag) = parsed["tag_name"].as_str() else {
                return Ok(json!({
                    "repo": repo,
                    "current": current,
                    "status": "no_release",
                    "latest": null,
                    "url": releases_fallback,
                    "message": "Yeni sürüm kaydı bulunamadı.",
                    "message_en": "No release tag was found."
                }));
            };
            let url = parsed["html_url"].as_str().unwrap_or(&releases_fallback);
            if parse_semver(tag) > parse_semver(current) {
                Ok(json!({
                    "repo": repo,
                    "current": current,
                    "status": "update_available",
                    "latest": tag,
                    "url": url,
                    "message": format!("Yeni sürüm mevcut: {tag}"),
                    "message_en": format!("A new version is available: {tag}")
                }))
            } else {
                Ok(json!({
                    "repo": repo,
                    "current": current,
                    "status": "up_to_date",
                    "latest": tag,
                    "url": url,
                    "message": "Güncel sürümü kullanıyorsunuz.",
                    "message_en": "You are using the latest version."
                }))
            }
        }
        #[cfg(not(any(windows, target_os = "linux")))]
        {
            Ok(json!({
                "repo": repo,
                "current": current,
                "status": "unreachable",
                "latest": null,
                "message": "Bu platformda sürüm denetimi desteklenmiyor.",
                "message_en": "Update check not supported on this platform."
            }))
        }
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn open_release_url(core: State<'_, Arc<Core>>, url: String) -> Result<(), String> {
    let en = core.is_en();
    let repo = active_update_repo().ok_or(crate::i18n::pick(
        en,
        "Güncelleme deposu yapılandırılmamış.",
        "The update repository is not configured.",
    ))?;
    validate_github_release_url_lang(&url, &repo, en)?;
    #[cfg(windows)]
    {
        use std::ptr::{null, null_mut};
        use windows_sys::Win32::UI::Shell::ShellExecuteW;
        use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
        let wide = |s: &str| -> Vec<u16> { s.encode_utf16().chain(Some(0)).collect() };
        let op = wide("open");
        let target = wide(&url);
        let res = unsafe {
            ShellExecuteW(
                null_mut(),
                op.as_ptr(),
                target.as_ptr(),
                null(),
                null(),
                SW_SHOWNORMAL,
            )
        };
        if (res as isize) <= 32 {
            return Err(crate::i18n::pick(
                en,
                "Tarayıcı açılamadı.",
                "Could not open the browser.",
            )
            .into());
        }
        Ok(())
    }
    #[cfg(target_os = "linux")]
    {
        for bin in ["/usr/bin/xdg-open", "/bin/xdg-open", "xdg-open"] {
            if std::process::Command::new(bin)
                .arg(&url)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .is_ok()
            {
                return Ok(());
            }
        }
        Err(crate::i18n::pick(en, "Tarayıcı açılamadı.", "Could not open the browser.").into())
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        let _ = url;
        Err(crate::i18n::pick(
            en,
            "Tarayıcı açma bu platformda desteklenmiyor.",
            "Opening browser not supported on this platform.",
        )
        .into())
    }
}

#[tauri::command]
async fn download_and_launch_update(
    core: State<'_, Arc<Core>>,
    download_url: String,
    asset_name: String,
    sha256_url: Option<String>,
) -> Result<Value, String> {
    let portable = core.is_portable();
    let en = core.is_en();
    let t = move |tr: &'static str, en_s: &'static str| crate::i18n::pick(en, tr, en_s).to_owned();
    let portable_updates_dir = core.config.data_dir.join("updates");
    let repo = active_update_repo().ok_or_else(|| {
        t(
            "Güncelleme deposu yapılandırılmamış.",
            "The update repository is not configured.",
        )
    })?;
    let expected_prefix = format!("https://github.com/{repo}/releases/download/");
    if !download_url.starts_with(&expected_prefix)
        || download_url
            .chars()
            .any(|c| c.is_control() || c.is_whitespace())
        || download_url.contains("..")
        || download_url.contains('\\')
    {
        return Err(t(
            "İndirme bağlantısı doğrulanamadı.",
            "The download link could not be verified.",
        ));
    }
    let required_suffix = if portable {
        "-portable.zip"
    } else {
        "-setup.exe"
    };
    if asset_name.is_empty()
        || !asset_name.to_ascii_lowercase().ends_with(required_suffix)
        || asset_name.contains(['/', '\\', ':', '\0'])
        || asset_name.contains("..")
    {
        return Err(if portable {
            t(
                "Geçersiz taşınabilir paket dosya adı.",
                "Invalid portable package file name.",
            )
        } else {
            t(
                "Geçersiz kurulum dosyası adı.",
                "Invalid installer file name.",
            )
        });
    }
    let Some(surl) = sha256_url.filter(|s| !s.trim().is_empty()) else {
        return Err(core
            .t(
                "SHA-256 doğrulama bağlantısı eksik; doğrulamasız kurulum engellendi.",
                "The SHA-256 verification link is missing; unverified installation was blocked.",
            )
            .into());
    };
    if !surl.starts_with(&expected_prefix)
        || surl.chars().any(|c| c.is_control() || c.is_whitespace())
        || surl.contains("..")
        || surl.contains('\\')
    {
        return Err(t(
            "SHA-256 doğrulama bağlantısı geçersiz.",
            "The SHA-256 verification link is invalid.",
        ));
    }
    #[cfg(windows)]
    {
        tauri::async_runtime::spawn_blocking(move || {
            use sha2::{Digest, Sha256};
            use std::io::Write;
            use std::os::windows::fs::OpenOptionsExt;
            use std::ptr::{null, null_mut};
            use windows_sys::Win32::UI::Shell::ShellExecuteW;
            use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

            let ua = format!("SSD-Sentinel/{}", env!("CARGO_PKG_VERSION"));
            let (s_status, s_bytes) = winhttp_fetch(&surl, None, &ua, 10000, 256 * 1024, 5)?;
            if s_status != 200 {
                return Err(if en {
                    format!("SHA256SUMS.txt could not be downloaded (HTTP {s_status}).")
                } else {
                    format!("SHA256SUMS.txt indirilemedi (HTTP {s_status}).")
                });
            }
            let manifest = String::from_utf8_lossy(&s_bytes);
            let Some(expected) = parse_sha256_for_asset(&manifest, &asset_name) else {
                return Err(if en {
                    "No checksum for the downloaded package was found in SHA256SUMS.txt.".into()
                } else {
                    "SHA256SUMS.txt içinde kurulum dosyası özeti bulunamadı.".into()
                });
            };

            let (status, bytes) = winhttp_fetch(
                &download_url,
                None,
                &ua,
                15000,
                128 * 1024 * 1024,
                5,
            )?;
            if status != 200 || bytes.len() < 64 * 1024 {
                return Err(if en {
                    format!("Update package could not be downloaded (HTTP {status}).")
                } else {
                    format!("Güncelleme paketi indirilemedi (HTTP {status}).")
                });
            }

            let mut hasher = Sha256::new();
            hasher.update(&bytes);
            let actual_sha: String = hasher
                .finalize()
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect();
            if expected != actual_sha {
                return Err(if en {
                    "SHA-256 verification of the downloaded package failed; installation was aborted.".into()
                } else {
                    "İndirilen kurulum dosyasının SHA-256 doğrulaması başarısız; kurulum iptal edildi.".into()
                });
            }
            let verified = true;

            // Portable builds keep the verified package next to their data; installed builds use
            // %SystemRoot%\Temp when elevated to prevent unprivileged staging tampering.
            let update_dir = if portable {
                portable_updates_dir
            } else if crate::platform::is_admin() {
                let sys_root =
                    std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into());
                let sys_temp = PathBuf::from(sys_root).join("Temp");
                if sys_temp.is_dir() && !crate::platform::reparse(&sys_temp) {
                    sys_temp.join("ssd-sentinel-update")
                } else {
                    std::env::temp_dir().join("ssd-sentinel-update")
                }
            } else {
                std::env::temp_dir().join("ssd-sentinel-update")
            };
            std::fs::create_dir_all(&update_dir).map_err(|e| e.to_string())?;
            if crate::platform::reparse(&update_dir) {
                return Err("Update staging directory is a reparse point; aborted.".into());
            }
            let staged_name = format!("{}-{asset_name}", &uuid::Uuid::new_v4().simple().to_string()[..8]);
            let dest = update_dir.join(&staged_name);
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .share_mode(1) // FILE_SHARE_READ
                .open(&dest)
                .map_err(|e| e.to_string())?;
            file.write_all(&bytes).map_err(|e| e.to_string())?;
            file.sync_all().map_err(|e| e.to_string())?;
            drop(file);
            // Hold a read-only share handle across ShellExecuteW to prevent post-verification swaps.
            let _read_lock = std::fs::OpenOptions::new()
                .read(true)
                .share_mode(1)
                .open(&dest)
                .ok();

            let wide = |s: &str| -> Vec<u16> { s.encode_utf16().chain(Some(0)).collect() };
            let op_w = wide("open");
            let (file_w, params_w) = if portable {
                // Reveal the verified zip in Explorer; the user extracts it over the old folder.
                (
                    wide("explorer.exe"),
                    Some(wide(&format!("/select,\"{}\"", dest.display()))),
                )
            } else {
                (wide(&dest.to_string_lossy()), None)
            };
            let dir_w = wide(&update_dir.to_string_lossy());
            let res = unsafe {
                ShellExecuteW(
                    null_mut(),
                    op_w.as_ptr(),
                    file_w.as_ptr(),
                    params_w.as_ref().map_or(null(), |p| p.as_ptr()),
                    dir_w.as_ptr(),
                    SW_SHOWNORMAL,
                )
            };
            if (res as isize) <= 32 {
                return Err(if portable {
                    t(
                        "İndirilen paket klasörü açılamadı.",
                        "The downloaded package folder could not be opened.",
                    )
                } else {
                    t(
                        "İndirilen kurulum dosyası başlatılamadı.",
                        "The downloaded installer could not be started.",
                    )
                });
            }
            Ok(json!({
                "launched": true,
                "portable": portable,
                "path": dest.to_string_lossy(),
                "sha256": actual_sha,
                "verified": verified
            }))
        })
        .await
        .map_err(|e| e.to_string())?
    }
    #[cfg(not(windows))]
    {
        let _ = (download_url, asset_name, portable_updates_dir);
        Err(t(
            "Yalnız Windows'ta desteklenir.",
            "Supported on Windows only.",
        ))
    }
}
#[tauri::command]
#[allow(clippy::too_many_arguments)]
fn set_preferences(
    app: tauri::AppHandle,
    core: State<'_, Arc<Core>>,
    minimise_to_tray: bool,
    theme: Option<String>,
    health_mode: Option<String>,
    language: Option<String>,
    read_only_guard: Option<bool>,
    auto_check_updates: Option<bool>,
) -> Result<(), String> {
    core.set_preferences(
        minimise_to_tray,
        health_mode.as_deref(),
        language.as_deref(),
        read_only_guard,
    )?;
    if let Some(enabled) = auto_check_updates {
        core.set_auto_check_updates(enabled)?;
    }
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.set_theme(theme.map(|t| {
            if t == "light" {
                tauri::Theme::Light
            } else {
                tauri::Theme::Dark
            }
        }));
    }
    if let Some(menus) = app.try_state::<TrayMenus>() {
        let _ = menus.minimise.set_checked(minimise_to_tray);
        if let Some(lang) = language.as_deref() {
            apply_tray_language(&menus, lang);
        }
    }
    Ok(())
}
#[tauri::command]
async fn restore_recovered_item(
    app: tauri::AppHandle,
    core: State<'_, Arc<Core>>,
    job_id: String,
    item_id: String,
) -> Result<Value, String> {
    if core.config.snapshot_dir.is_some() || core.state()["source"] == "replay" {
        return Err(core
            .t(
                "Kayıt modunda dosya kurtarma kapalıdır.",
                "File recovery is disabled in replay mode.",
            )
            .into());
    }
    let (source_letter, item) = core.find_recovery_item(&job_id, &item_id)?;
    if item["trim_zeroed"] == true {
        return Err(core
            .t(
                "Bu dosyanın sektörleri SSD TRIM tarafından sıfırlandığı için kurtarılamaz.",
                "This file cannot be recovered because its sectors were zeroed by SSD TRIM.",
            )
            .into());
    }
    let raw_name = item["name"].as_str().unwrap_or("recovered.bin");
    let base = std::path::Path::new(raw_name)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("recovered.bin");
    let cleaned: String = base
        .chars()
        .filter(|c| {
            !c.is_control() && !matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*')
        })
        .collect();
    // Keep a leading dot (Unix hidden files such as ".bashrc"); only trailing dots are stripped.
    let trimmed = cleaned.trim().trim_end_matches('.');
    let default_name = if trimmed.is_empty() || trimmed.bytes().all(|b| b == b'.') {
        "recovered.bin".to_owned()
    } else {
        trimmed.chars().take(120).collect()
    };
    tauri::async_runtime::spawn_blocking(move || {
        let selected = app
            .dialog()
            .file()
            .set_file_name(&default_name)
            .blocking_save_file();
        let Some(selected) = selected else {
            return Ok(json!({"saved":false}));
        };
        let dest = selected.into_path().map_err(|e| e.to_string())?;
        crate::recovery::restore_item(&source_letter, &item, &dest)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn preview_recovered_item(
    core: State<'_, Arc<Core>>,
    job_id: String,
    item_id: String,
) -> Result<Value, String> {
    let core = core.inner().clone();
    tauri::async_runtime::spawn_blocking(move || core.preview_recovered_item(&job_id, &item_id))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn restore_recovered_batch(
    app: tauri::AppHandle,
    core: State<'_, Arc<Core>>,
    job_id: String,
    item_ids: Vec<String>,
) -> Result<Value, String> {
    if core.config.snapshot_dir.is_some() || core.state()["source"] == "replay" {
        return Err(core
            .t(
                "Kayıt modunda toplu dosya kurtarma kapalıdır.",
                "Batch file recovery is disabled in replay mode.",
            )
            .into());
    }
    if item_ids.is_empty() {
        return Err(core
            .t(
                "Toplu kurtarma için en az bir dosya seçin.",
                "Select at least one file for batch recovery.",
            )
            .into());
    }
    let job = core.find_recovery_job(&job_id)?;
    tauri::async_runtime::spawn_blocking(move || {
        let selected = app.dialog().file().blocking_pick_folder();
        let Some(selected) = selected else {
            return Ok(json!({
                "saved": false,
                "cancelled": true,
                "restored": 0,
                "failed": 0,
                "skipped": 0,
                "dest_dir": "",
                "paths": [],
                "errors": []
            }));
        };
        let dest = selected.into_path().map_err(|e| e.to_string())?;
        crate::recovery::restore_batch(&job, &item_ids, &dest)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn save_report(
    app: tauri::AppHandle,
    core: State<'_, Arc<Core>>,
    kind: String,
    disk_id: Option<String>,
    format: Option<String>,
    redact: Option<bool>,
) -> Result<Value, String> {
    let do_redact = redact.unwrap_or(true);
    let en = core.is_en();
    let fmt = format.unwrap_or_else(|| "json".into());
    let state_val = core.state();
    let jobs_val = if kind == "snapshot" {
        None
    } else if matches!(
        kind.as_str(),
        "benchmark" | "surface" | "defrag" | "autopilot" | "recovery" | "smart_tier"
    ) {
        Some(json!({
            "source": state_val["source"],
            "kind": kind,
            "jobs": core.saved_jobs(&kind, disk_id.as_deref())?,
            "current": state_val["job"]
        }))
    } else {
        return Err(crate::i18n::pick(en, "Geçersiz rapor türü.", "Invalid report type.").into());
    };
    let html_filter = if crate::core::lock(&core.language).as_str() == "en" {
        "HTML Report"
    } else {
        "HTML Raporu"
    };
    let prefer_html = fmt.eq_ignore_ascii_case("html");
    tauri::async_runtime::spawn_blocking(move || {
        let mut dialog = app.dialog().file().set_file_name(format!(
            "SSD-Sentinel-{kind}.{}",
            if prefer_html { "html" } else { "json" }
        ));
        dialog = if prefer_html {
            dialog
                .add_filter(html_filter, &["html"])
                .add_filter("JSON", &["json"])
        } else {
            dialog
                .add_filter("JSON", &["json"])
                .add_filter(html_filter, &["html"])
        };
        let selected = dialog.blocking_save_file();
        let Some(selected) = selected else {
            return Ok(json!({"saved":false}));
        };
        let path = selected.into_path().map_err(|e| e.to_string())?;
        let is_html = path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("html") || e.eq_ignore_ascii_case("htm"))
            || (prefer_html
                && !path
                    .extension()
                    .is_some_and(|e| e.eq_ignore_ascii_case("json")));
        let bytes = if is_html {
            report::render_html_report(&kind, &state_val, jobs_val.as_ref(), do_redact).into_bytes()
        } else {
            let mut val = jobs_val.unwrap_or(state_val);
            if do_redact {
                report::redact_value(&mut val);
            }
            serde_json::to_vec_pretty(&val).map_err(|e| e.to_string())?
        };
        let parent = path.parent().ok_or(crate::i18n::pick(
            en,
            "Geçersiz hedef klasör.",
            "Invalid destination folder.",
        ))?;
        let mut file = tempfile::NamedTempFile::new_in(parent).map_err(|e| e.to_string())?;
        use std::io::Write;
        file.write_all(&bytes).map_err(|e| e.to_string())?;
        file.as_file().sync_all().map_err(|e| e.to_string())?;
        file.persist(&path).map_err(|e| e.to_string())?;
        Ok(json!({"saved":true,"path":path.to_string_lossy()}))
    })
    .await
    .map_err(|e| e.to_string())?
}

fn show(app: &tauri::AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.unminimize();
        let _ = window.show();
        let _ = window.set_focus();
    }
}

fn tray_image(temp: Option<u32>, critical: bool, warning: bool) -> Image<'static> {
    let mut rgba = vec![0; 32 * 32 * 4];
    let colour: [u8; 4] = if critical {
        [248, 113, 113, 255]
    } else if warning {
        [250, 196, 90, 255]
    } else {
        [95, 221, 173, 255]
    };
    for y in 3..29 {
        for x in 2..30 {
            let i = (y * 32 + x) * 4;
            rgba[i..i + 4].copy_from_slice(&colour);
        }
    }
    let digits = [
        0b111101101101111u16,
        0b010110010010111,
        0b111001111100111,
        0b111001111001111,
        0b101101111001001,
        0b111100111001111,
        0b111100111101111,
        0b111001001001001,
        0b111101111101111,
        0b111101111001111,
    ];
    let glyphs = temp
        .map(|temp| {
            let number = temp.min(99);
            [
                digits[(number / 10) as usize],
                digits[(number % 10) as usize],
            ]
        })
        .unwrap_or([0b000000111000000; 2]);
    for (pos, glyph) in glyphs.into_iter().enumerate() {
        for y in 0..5 {
            for x in 0..3 {
                if (glyph >> (14 - (y * 3 + x))) & 1 == 1 {
                    for dy in 0..3 {
                        for dx in 0..3 {
                            let i = ((8 + y * 3 + dy) * 32 + 5 + pos * 12 + x * 3 + dx) * 4;
                            rgba[i..i + 4].copy_from_slice(&[16, 18, 20, 255]);
                        }
                    }
                }
            }
        }
    }
    Image::new_owned(rgba, 32, 32)
}

pub use crate::paths::{resolve_storage_paths, StoragePaths};

pub fn run() {
    #[cfg(target_os = "linux")]
    if std::env::var_os("WAYLAND_DISPLAY").is_some()
        && std::path::Path::new("/proc/driver/nvidia/version").exists()
        && std::env::var_os("WEBKIT_DISABLE_DMABUF_RENDERER").is_none()
    {
        unsafe {
            std::env::set_var("WEBKIT_DISABLE_DMABUF_RENDERER", "1");
        }
    }
    let elevated_relaunch = std::env::args().any(|a| a == "--elevated-relaunch");
    let start_minimized =
        std::env::args().any(|a| a == "--minimized" || a == "--app-cache-minimized");
    let is_replay_cli = std::env::args().any(|a| a == "--snapshot-dir");
    if elevated_relaunch {
        std::thread::sleep(Duration::from_millis(450));
    }
    let mut builder = tauri::Builder::default();
    if !is_replay_cli {
        builder = builder.plugin(tauri_plugin_single_instance::init(|app, argv, _| {
            if argv.iter().any(|a| a == "--elevated-relaunch") {
                if let Some(core) = app.try_state::<Arc<Core>>() {
                    core.shutdown();
                }
                app.exit(0);
            } else if !argv.iter().any(|a| a == "--app-cache-minimized") {
                show(app);
            }
        }));
    }
    let app = builder
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_notification::init())
        .invoke_handler(tauri::generate_handler![
            app_cache_config,
            hdd_quick_open,
            get_state,
            refresh,
            get_history,
            get_events,
            get_jobs,
            get_health_forecast,
            get_surface_checkpoint,
            clear_surface_checkpoint,
            start_job,
            cancel_job,
            disk_action,
            optimize_action,
            get_optimizations,
            analyze_storage_tiering,
            relocate_tier_item,
            rollback_tier_move,
            list_tier_moves,
            analyze_dev_workspace,
            clean_dev_artifact,
            pick_dev_folder,
            restart_as_admin,
            check_updates,
            open_release_url,
            download_and_launch_update,
            save_report,
            set_preferences,
            restore_recovered_item,
            preview_recovered_item,
            restore_recovered_batch
        ])
        .setup(move |app| {
            let mut explicit_data_dir: Option<PathBuf> = None;
            let mut explicit_smartctl: Option<PathBuf> = None;
            let mut cli_portable = false;
            let mut snapshot_dir = None;
            let mut args = std::env::args().skip(1);
            while let Some(arg) = args.next() {
                match arg.as_str() {
                    "--snapshot-dir" => {
                        snapshot_dir = Some(PathBuf::from(
                            args.next().ok_or("--snapshot-dir requires a path")?,
                        ))
                    }
                    "--data-dir" => {
                        explicit_data_dir = Some(PathBuf::from(
                            args.next().ok_or("--data-dir requires a path")?,
                        ))
                    }
                    "--portable" => cli_portable = true,
                    "--smartctl" => {
                        explicit_smartctl =
                            Some(PathBuf::from(args.next().ok_or("--smartctl requires a path")?))
                    }
                    "--app-cache-minimized" | "--minimized" | "--elevated-relaunch" => {}
                    _ => return Err(format!("Bilinmeyen seçenek / Unknown option: {arg}").into()),
                }
            }
            let resource_dir = app.path().resource_dir().ok();
            let dev_fallback = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../tools/smartmontools/bin/smartctl.exe");
            if explicit_smartctl.is_some() && crate::platform::is_admin() {
                explicit_smartctl = None;
            }
            let smartctl = crate::paths::resolve_smartctl(
                explicit_smartctl,
                resource_dir.as_deref(),
                cfg!(windows).then_some(dev_fallback.as_path()),
            );
            let exe_dir = crate::paths::current_exe_dir();
            let env_portable = std::env::var("SSD_SENTINEL_PORTABLE").ok();
            let env_webview_dir = std::env::var_os("WEBVIEW2_USER_DATA_FOLDER").map(PathBuf::from);
            let will_be_portable = crate::paths::is_portable_requested(
                exe_dir.as_deref(),
                cli_portable,
                env_portable.as_deref(),
            );
            // Portable mode must never touch %LOCALAPPDATA%.
            let default_local = if will_be_portable || explicit_data_dir.is_some() {
                None
            } else {
                Some(app.path().app_local_data_dir()?)
            };
            let paths = resolve_storage_paths(
                exe_dir.as_deref(),
                default_local.as_deref(),
                explicit_data_dir,
                cli_portable,
                env_portable.as_deref(),
                env_webview_dir,
            )?;
            if paths.portable {
                std::fs::create_dir_all(&paths.data_dir).map_err(|e| {
                    format!(
                        "Portable data folder is not writable / Taşınabilir veri klasörü yazılamıyor ({}): {e}",
                        paths.data_dir.display()
                    )
                })?;
            }
            let core = Core::new(Config {
                smartctl,
                data_dir: paths.data_dir.clone(),
                snapshot_dir,
            })?;
            core.set_portable(paths.portable);
            app.manage(core.clone());
            #[cfg(windows)]
            if core.config.snapshot_dir.is_none() {
                let cache=app_cache::Cache::new(&core);
                app.manage(cache.clone());
                cache.start(core.clone());
            }

            let show_item = MenuItem::with_id(app, "show", "Pencereyi göster", true, None::<&str>)?;
            let refresh_item =
                MenuItem::with_id(app, "refresh", "Şimdi yenile", true, None::<&str>)?;
            let minimise = CheckMenuItem::with_id(
                app,
                "minimise",
                "Kapatınca tepsiye küçült",
                true,
                core.minimise_to_tray.load(Ordering::SeqCst),
                None::<&str>,
            )?;
            let quit = MenuItem::with_id(app, "quit", "Çıkış", true, None::<&str>)?;
            let menu = Menu::with_items(app, &[&show_item, &refresh_item, &minimise, &quit])?;
            #[cfg(windows)]
            let writes = CheckMenuItem::with_id(app, "write-alerts", "High write alerts", core.config.snapshot_dir.is_none(), false, None::<&str>)?;
            #[cfg(windows)]
            menu.insert(&writes, 2)?;
            let tray_menus = TrayMenus {
                #[cfg(windows)]
                writes,
                show: show_item,
                refresh: refresh_item,
                minimise,
                quit,
            };
            let initial_lang = crate::core::lock(&core.language).clone();
            apply_tray_language(&tray_menus, &initial_lang);
            let initial_tooltip = if initial_lang == "en" {
                "SSD Sentinel · Starting"
            } else {
                "SSD Sentinel · Başlatılıyor"
            };
            app.manage(tray_menus);
            TrayIconBuilder::with_id("sentinel")
                .icon(tray_image(None, false, false))
                .tooltip(initial_tooltip)
                .menu(&menu)
                .show_menu_on_left_click(false)
                .on_menu_event(|app, event| {
                    let core = app.state::<Arc<Core>>();
                    match event.id.as_ref() {
                        "show" => show(app),
                        "refresh" => core.refresh(),
                        "minimise" => {
                            let _ =
                                core.set_minimise(!core.minimise_to_tray.load(Ordering::SeqCst));
                        }
                        "quit" => app.exit(0),
                        _ => {}
                    }
                })
                .on_tray_icon_event(|tray, event| {
                    if matches!(
                        event,
                        TrayIconEvent::Click {
                            button: MouseButton::Left,
                            button_state: MouseButtonState::Up,
                            ..
                        }
                    ) {
                        show(tray.app_handle());
                    }
                })
                .build(app)?;
            let window_config = app
                .config()
                .app
                .windows
                .first()
                .cloned()
                .ok_or("No main window configured")?;
            let mut window_builder =
                tauri::WebviewWindowBuilder::from_config(app.handle(), &window_config)?;
            if let Some(webview_dir) = paths.webview_data_dir.clone() {
                std::fs::create_dir_all(&webview_dir)?;
                window_builder = window_builder.data_directory(webview_dir);
            }
            if start_minimized {
                window_builder = window_builder.visible(false);
            }
            let window = window_builder.build()?;
            {
                let core = core.clone();
                let w = window.clone();
                #[cfg(target_os = "linux")]
                let tray_supported = zbus::blocking::Connection::session()
                    .ok()
                    .and_then(|c| {
                        c.call_method(
                            Some("org.freedesktop.DBus"),
                            "/org/freedesktop/DBus",
                            Some("org.freedesktop.DBus"),
                            "NameHasOwner",
                            &("org.kde.StatusNotifierWatcher",),
                        )
                        .ok()
                    })
                    .and_then(|r| r.body().deserialize::<bool>().ok())
                    .unwrap_or(false);
                #[cfg(not(target_os = "linux"))]
                let tray_supported = true;
                window.on_window_event(move |event| {
                    if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                        #[cfg(windows)]
                        let keep_cache=w.try_state::<Arc<app_cache::Cache>>().is_some_and(|s|s.enabled());
                        #[cfg(not(windows))]
                        let keep_cache=false;
                        if tray_supported && (keep_cache || core.minimise_to_tray.load(Ordering::SeqCst)) {
                            api.prevent_close();
                            let _ = w.hide();
                        }
                    }
                });
            }
            core.start_background();
            let handle = app.handle().clone();
            std::thread::spawn(move || {
                let mut seen = HashSet::new();
                let mut hot = HashSet::new();
                #[cfg(windows)]
                let mut write_monitor = write_monitor::Monitor::default();
                let mut initial = true;
                while !core.stop.load(Ordering::SeqCst) {
                    let state = core.state();
                    let disks = state["disks"].as_array().cloned().unwrap_or_default();
                    let temp = disks
                        .iter()
                        .filter_map(|d| d["metrics"]["temperature_c"].as_f64())
                        .reduce(f64::max);
                    let critical = disks.iter().any(|d| {
                        d["health"]["status"] == "critical"
                            || d["health"]["percent"].as_u64().is_some_and(|p| p <= 25)
                    }) || temp.is_some_and(|t| t >= 55.0);
                    let warning = state["stale"] == true
                        || disks.iter().any(|d| {
                            d["health"]["status"] == "warning" || d["health"]["percent"].is_null()
                        });
                    let lang = state["language"].as_str().unwrap_or("en");
                    #[cfg(windows)]
                    {
                        let enabled = handle.state::<TrayMenus>().writes.is_checked().unwrap_or(false);
                        for alert in write_monitor.poll(enabled, &state) {
                            let en = lang == "en";
                            let title = if en { "High drive writes" } else { "Yüksek disk yazma etkinliği" };
                            let _ = handle.notification().builder().title(title).body(alert.body(en)).show();
                        }
                    }
                    let tooltip = format_tray_tooltip(&disks, state["source"] == "replay", lang);
                    if let Some(tray) = handle.tray_by_id("sentinel") {
                        let _ = tray.set_icon(Some(tray_image(
                            temp.map(|t| t.round() as u32),
                            critical,
                            warning,
                        )));
                        let _ = tray.set_tooltip(Some(tooltip));
                    }
                    if state["source"] == "live" && state["stale"] == false {
                        if let Ok(events) = core.events(None) {
                            for event in events.as_array().into_iter().flatten() {
                                let id = event["id"].to_string();
                                if seen.insert(id)
                                    && !initial
                                    && matches!(
                                        event["level"].as_str(),
                                        Some("warning" | "critical")
                                    )
                                {
                                    let title = if lang == "en" {
                                        "SSD Sentinel · New alert"
                                    } else {
                                        "SSD Sentinel · Yeni uyarı"
                                    };
                                    let _ = handle
                                        .notification()
                                        .builder()
                                        .title(title)
                                        .body(format_event_notification(event, lang))
                                        .show();
                                }
                            }
                            initial = false;
                        }
                        for disk in &disks {
                            let id = disk["id"].as_str().unwrap_or("").to_owned();
                            let t = disk["metrics"]["temperature_c"].as_f64();
                            if t.is_some_and(|t| t >= 55.0) && hot.insert(id.clone()) {
                                let title = if lang == "en" {
                                    "High disk temperature"
                                } else {
                                    "Disk sıcaklığı yüksek"
                                };
                                let _ = handle
                                    .notification()
                                    .builder()
                                    .title(title)
                                    .body(format!(
                                        "{} · {} °C",
                                        disk["model"].as_str().unwrap_or(""),
                                        t.unwrap()
                                    ))
                                    .show();
                            }
                            if t.is_some_and(|t| t <= 50.0) {
                                hot.remove(&id);
                            }
                        }
                    }
                    let _ = handle.emit("sentinel-state", &state);
                    for _ in 0..20 {
                        if core.stop.load(Ordering::SeqCst) {
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(100));
                    }
                }
            });
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("SSD Sentinel masaüstü başlatılamadı");
    app.run(|handle, event| {
        if matches!(event, tauri::RunEvent::Exit) {
            handle.state::<Arc<Core>>().shutdown();
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn unknown_tray_temperature_is_distinct_from_a_measured_zero() {
        assert!(
            tray_image(None, false, false).rgba() != tray_image(Some(0), false, false).rgba(),
            "Missing temperature must display dashes rather than a measured zero"
        );
    }

    #[test]
    fn tray_tooltip_formats_missing_health_and_temperature_without_null() {
        let disks = vec![
            json!({
                "model": "WD Blue",
                "health": { "percent": null },
                "metrics": { "temperature_c": null }
            }),
            json!({
                "model": "NVMe Pro",
                "health": { "percent": 98 },
                "metrics": { "temperature_c": 42.4 }
            }),
        ];
        let tr = format_tray_tooltip(&disks, false, "tr");
        assert!(!tr.contains("null"), "Tooltip must never show 'null': {tr}");
        assert!(tr.contains("WD Blue · — · —"));
        assert!(tr.contains("NVMe Pro · 98% · 42°C"));

        let en = format_tray_tooltip(&disks, true, "en");
        assert!(en.starts_with("SSD Sentinel · Replay mode\n"));
        assert!(!en.contains("null"));
    }

    #[test]
    fn event_notification_formats_clean_english() {
        let drop = json!({"code": "health-drop", "message": "Sağlık / dayanım %98 → %91 düştü."});
        let counter = json!({"code": "counter:197", "message": "197 sayacı 0 → 8 arttı."});
        let unknown = json!({"code": "other", "message": "Bilinmeyen olay"});
        assert_eq!(
            format_event_notification(&drop, "tr"),
            "Sağlık / dayanım %98 → %91 düştü."
        );
        assert_eq!(
            format_event_notification(&drop, "en"),
            "Health / endurance dropped from 98% to 91%."
        );
        assert_eq!(
            format_event_notification(&counter, "en"),
            "Counter 197 increased from 0 to 8."
        );
        for ev in [&drop, &counter, &unknown] {
            let text = format_event_notification(ev, "en");
            assert!(
                !text.chars().any(|c| "çğıöşüÇĞİÖŞÜ".contains(c)),
                "Turkish leaked into EN notification: {text}"
            );
        }
    }

    #[test]
    fn resolve_update_repo_validates_slugs_and_defaults_to_official_repo() {
        assert_eq!(
            resolve_update_repo(None, None).as_deref(),
            Some(DEFAULT_UPDATE_REPO)
        );
        assert_eq!(
            resolve_update_repo(Some(""), Some("   ")).as_deref(),
            Some(DEFAULT_UPDATE_REPO)
        );
        assert_eq!(resolve_update_repo(None, Some("none")), None);
        assert_eq!(resolve_update_repo(Some("OFF"), None), None);
        assert_eq!(resolve_update_repo(None, Some("disabled")), None);
        assert_eq!(resolve_update_repo(Some("invalid"), None), None);
        assert_eq!(resolve_update_repo(Some("a/b/c"), None), None);
        assert_eq!(resolve_update_repo(Some("../evil"), None), None);
        assert_eq!(
            resolve_update_repo(Some("owner/ssd-sentinel"), None).as_deref(),
            Some("owner/ssd-sentinel")
        );
        assert_eq!(
            resolve_update_repo(Some("build/repo"), Some("runtime/repo")).as_deref(),
            Some("runtime/repo")
        );
    }

    #[test]
    fn validate_github_release_url_blocks_foreign_origins() {
        assert!(validate_github_release_url(
            "https://github.com/yuefdev/ssd-sentinel/releases/tag/v1.9.0",
            "yuefdev/ssd-sentinel"
        )
        .is_ok());
        assert!(validate_github_release_url(
            "https://github.com/yuefdev/ssd-sentinel/releases",
            "yuefdev/ssd-sentinel"
        )
        .is_ok());
        assert!(validate_github_release_url(
            "https://evil.example/yuefdev/ssd-sentinel/releases",
            "yuefdev/ssd-sentinel"
        )
        .is_err());
        assert!(validate_github_release_url(
            "https://github.com/yuefdev/ssd-sentinel/releases/../other",
            "yuefdev/ssd-sentinel"
        )
        .is_err());
        assert!(validate_github_release_url(
            "https://github.com/yuefdev/ssd-sentinel/releasesEvil",
            "yuefdev/ssd-sentinel"
        )
        .is_err());
    }

    #[test]
    fn parse_sha256_and_select_release_assets_handle_bom_and_setup_exe() {
        let manifest = "\u{feff}4a37f4206e21c6f6ba794119173611f9f3193760a252a0e5636050374b119b92  SSD Sentinel_1.9.0_x64-setup.exe\r\n365fa525a40f32576123595900cba8847fbaa42c892d1bbb6bd6c582af337b1b *./ssd-sentinel.exe\r\n";
        assert_eq!(
            parse_sha256_for_asset(manifest, "SSD Sentinel_1.9.0_x64-setup.exe").as_deref(),
            Some("4a37f4206e21c6f6ba794119173611f9f3193760a252a0e5636050374b119b92")
        );
        assert_eq!(
            parse_sha256_for_asset(manifest, "SSD.Sentinel_1.9.0_x64-setup.exe").as_deref(),
            Some("4a37f4206e21c6f6ba794119173611f9f3193760a252a0e5636050374b119b92")
        );
        assert_eq!(
            parse_sha256_for_asset(manifest, "SSD-Sentinel_1.9.0_x64-setup.exe").as_deref(),
            Some("4a37f4206e21c6f6ba794119173611f9f3193760a252a0e5636050374b119b92")
        );
        assert_eq!(
            parse_sha256_for_asset(manifest, "ssd-sentinel.exe").as_deref(),
            Some("365fa525a40f32576123595900cba8847fbaa42c892d1bbb6bd6c582af337b1b")
        );
        assert_eq!(parse_sha256_for_asset(manifest, "missing.exe"), None);

        let release = json!({
            "assets": [
                {
                    "name": "smartmontools-7.5-RELEASE_7_5-source.tar.gz",
                    "size": 12345,
                    "browser_download_url": "https://github.com/yuefdev/ssd-sentinel/releases/download/v2.0.0/smartmontools.tar.gz"
                },
                {
                    "name": "SSD Sentinel_2.0.0_x64-setup.exe",
                    "size": 3700000,
                    "browser_download_url": "https://github.com/yuefdev/ssd-sentinel/releases/download/v2.0.0/SSD%20Sentinel_2.0.0_x64-setup.exe"
                },
                {
                    "name": "SHA256SUMS.txt",
                    "size": 256,
                    "browser_download_url": "https://github.com/yuefdev/ssd-sentinel/releases/download/v2.0.0/SHA256SUMS.txt"
                }
            ]
        });
        let (setup, sha) = select_release_assets(&release);
        assert_eq!(
            setup,
            Some((
                "SSD Sentinel_2.0.0_x64-setup.exe".into(),
                "https://github.com/yuefdev/ssd-sentinel/releases/download/v2.0.0/SSD%20Sentinel_2.0.0_x64-setup.exe".into(),
                3700000
            ))
        );
        assert_eq!(
            sha.as_deref(),
            Some("https://github.com/yuefdev/ssd-sentinel/releases/download/v2.0.0/SHA256SUMS.txt")
        );
    }

    #[test]
    fn portable_storage_resolution_honours_markers_flags_and_overrides() {
        let exe = tempfile::tempdir().unwrap();
        let local =
            std::path::Path::new("C:\\Users\\demo\\AppData\\Local\\com.ssdsentinel.desktop");

        // Installed mode: no marker, no flag.
        let installed =
            resolve_storage_paths(Some(exe.path()), Some(local), None, false, None, None).unwrap();
        assert!(!installed.portable);
        assert_eq!(installed.data_dir, local);
        assert_eq!(installed.webview_data_dir, None);

        // CLI flag.
        let cli =
            resolve_storage_paths(Some(exe.path()), Some(local), None, true, None, None).unwrap();
        assert!(cli.portable);
        assert_eq!(cli.data_dir, exe.path().join("data"));
        assert_eq!(
            cli.webview_data_dir,
            Some(exe.path().join("data").join("webview2"))
        );

        // Environment flag, several spellings.
        for v in ["1", "true", "YES", " on "] {
            let env =
                resolve_storage_paths(Some(exe.path()), None, None, false, Some(v), None).unwrap();
            assert!(env.portable, "{v}");
        }
        assert!(
            !resolve_storage_paths(Some(exe.path()), Some(local), None, false, Some("0"), None)
                .unwrap()
                .portable
        );

        // Marker files.
        std::fs::write(exe.path().join("portable.txt"), "x").unwrap();
        let marker =
            resolve_storage_paths(Some(exe.path()), None, None, false, None, None).unwrap();
        assert!(marker.portable);
        assert_eq!(marker.data_dir, exe.path().join("data"));
        std::fs::remove_file(exe.path().join("portable.txt")).unwrap();
        std::fs::write(exe.path().join("portable"), "x").unwrap();
        assert!(
            resolve_storage_paths(Some(exe.path()), None, None, false, None, None)
                .unwrap()
                .portable
        );

        // Explicit data dir and WebView2 override win.
        let custom = resolve_storage_paths(
            Some(exe.path()),
            None,
            Some(PathBuf::from("D:\\custom")),
            true,
            None,
            Some(PathBuf::from("D:\\wv")),
        )
        .unwrap();
        assert_eq!(custom.data_dir, PathBuf::from("D:\\custom"));
        assert_eq!(custom.webview_data_dir, Some(PathBuf::from("D:\\wv")));

        // Installed mode keeps explicit data dir but the default WebView2 profile.
        let explicit = resolve_storage_paths(
            Some(exe.path().join("nomarker").as_path()),
            Some(local),
            Some(PathBuf::from("E:\\replay-data")),
            false,
            None,
            None,
        )
        .unwrap();
        assert!(!explicit.portable);
        assert_eq!(explicit.data_dir, PathBuf::from("E:\\replay-data"));
        assert_eq!(explicit.webview_data_dir, None);

        // Missing exe dir cannot be portable.
        assert!(resolve_storage_paths(None, None, None, true, None, None).is_err());
    }

    #[test]
    fn release_asset_selection_follows_installed_or_portable_edition() {
        let release = json!({
            "assets": [
                {"name": "SSD-Sentinel_2.0.0_x64-setup.exe", "size": 10, "browser_download_url": "https://github.com/yuefdev/ssd-sentinel/releases/download/v2.0.0/SSD-Sentinel_2.0.0_x64-setup.exe"},
                {"name": "SSD-Sentinel_2.0.0_x64-portable.zip", "size": 20, "browser_download_url": "https://github.com/yuefdev/ssd-sentinel/releases/download/v2.0.0/SSD-Sentinel_2.0.0_x64-portable.zip"},
                {"name": "SHA256SUMS.txt", "size": 5, "browser_download_url": "https://github.com/yuefdev/ssd-sentinel/releases/download/v2.0.0/SHA256SUMS.txt"}
            ]
        });
        let (installer, sums) = select_release_assets_for_mode(&release, false);
        assert_eq!(installer.unwrap().0, "SSD-Sentinel_2.0.0_x64-setup.exe");
        assert!(sums.is_some());
        let (zip, _) = select_release_assets_for_mode(&release, true);
        assert_eq!(zip.unwrap().0, "SSD-Sentinel_2.0.0_x64-portable.zip");
        assert_eq!(
            select_release_assets(&release).0.unwrap().0,
            "SSD-Sentinel_2.0.0_x64-setup.exe"
        );
    }
}
