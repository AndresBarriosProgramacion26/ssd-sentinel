use std::path::{Path, PathBuf};

/// Storage location selection resolved for installed or portable execution.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoragePaths {
    pub portable: bool,
    pub data_dir: PathBuf,
    /// `None` keeps Tauri's default WebView2 profile (only valid for installed mode).
    pub webview_data_dir: Option<PathBuf>,
}

/// Strips Windows `\\?\` verbatim prefixes while leaving UNC paths untouched.
pub fn strip_verbatim_prefix(path: PathBuf) -> PathBuf {
    #[cfg(windows)]
    {
        let raw = path.to_string_lossy();
        if let Some(rest) = raw.strip_prefix("\\\\?\\") {
            if !rest.starts_with("UNC\\") {
                return PathBuf::from(rest);
            }
        }
        path
    }
    #[cfg(not(windows))]
    {
        path
    }
}

/// Returns the current executable directory with any Windows verbatim prefix removed.
pub fn current_exe_dir() -> Option<PathBuf> {
    std::env::current_exe().ok().and_then(|exe| {
        exe.parent()
            .map(|dir| strip_verbatim_prefix(dir.to_path_buf()))
    })
}

/// Returns `true` when the `SSD_SENTINEL_PORTABLE` environment value enables portable mode.
pub fn is_portable_env(val: Option<&str>) -> bool {
    val.is_some_and(|v| {
        matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        )
    })
}

/// Returns `true` if a `portable.txt` or `portable` marker file sits beside the executable.
pub fn has_portable_marker(exe_dir: Option<&Path>) -> bool {
    exe_dir.is_some_and(|d| d.join("portable.txt").is_file() || d.join("portable").is_file())
}

/// Returns `true` when CLI flag, env var, or adjacent marker selects portable storage.
pub fn is_portable_requested(
    exe_dir: Option<&Path>,
    cli_portable: bool,
    env_portable: Option<&str>,
) -> bool {
    cli_portable || is_portable_env(env_portable) || has_portable_marker(exe_dir)
}

/// Default per-user persistent application data folder for non-portable runs.
pub fn default_user_data_dir() -> PathBuf {
    #[cfg(windows)]
    {
        std::env::var_os("LOCALAPPDATA")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .map(|base| base.join("com.ssdsentinel.desktop"))
            .unwrap_or_else(|| std::env::temp_dir().join("ssd-sentinel"))
    }
    #[cfg(not(windows))]
    {
        std::env::var_os("XDG_DATA_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var_os("HOME")
                    .filter(|h| !h.is_empty())
                    .map(|h| PathBuf::from(h).join(".local/share"))
            })
            .unwrap_or_else(std::env::temp_dir)
            .join("ssd-sentinel")
    }
}

/// Decides between installed (`%LOCALAPPDATA%` / XDG data home) and portable (`./data`) storage.
///
/// Portable mode is enabled by `--portable`, `SSD_SENTINEL_PORTABLE=1`, or a `portable.txt` /
/// `portable` marker file beside the executable. An explicit `--data-dir` always wins for the
/// app data folder, and `WEBVIEW2_USER_DATA_FOLDER` always wins for the WebView2 profile.
pub fn resolve_storage_paths(
    exe_dir: Option<&Path>,
    default_local_data_dir: Option<&Path>,
    explicit_data_dir: Option<PathBuf>,
    cli_portable: bool,
    env_portable: Option<&str>,
    env_webview_dir: Option<PathBuf>,
) -> Result<StoragePaths, String> {
    let portable = is_portable_requested(exe_dir, cli_portable, env_portable);
    let env_webview_dir = env_webview_dir.filter(|p| !p.as_os_str().is_empty());
    if portable {
        let data_dir = match explicit_data_dir {
            Some(dir) => dir,
            None => exe_dir
                .ok_or("Cannot locate the executable folder for portable mode.")?
                .join("data"),
        };
        let webview_data_dir = env_webview_dir.or_else(|| Some(data_dir.join("webview2")));
        Ok(StoragePaths {
            portable: true,
            data_dir,
            webview_data_dir,
        })
    } else {
        let data_dir = match explicit_data_dir {
            Some(dir) => dir,
            None => default_local_data_dir
                .ok_or("Cannot resolve the app local data folder.")?
                .to_path_buf(),
        };
        Ok(StoragePaths {
            portable: false,
            data_dir,
            webview_data_dir: env_webview_dir,
        })
    }
}

/// Resolves the `smartctl` executable path across CLI override, Tauri resource dir, host discovery,
/// and optional workspace dev fallback.
pub fn resolve_smartctl(
    explicit_override: Option<PathBuf>,
    resource_dir: Option<&Path>,
    dev_fallback: Option<&Path>,
) -> PathBuf {
    if let Some(override_path) = explicit_override {
        return override_path;
    }
    if let Some(resource) = resource_dir {
        #[cfg(windows)]
        let candidate = strip_verbatim_prefix(resource.join("smartmontools/bin/smartctl.exe"));
        #[cfg(not(windows))]
        let candidate = resource.join("smartmontools/smartctl");
        if candidate.is_file() {
            return candidate;
        }
    }
    let discovered = crate::platform::discover_smartctl();
    if discovered.is_file() {
        return discovered;
    }
    if let Some(dev) = dev_fallback {
        if dev.is_file() {
            return dev.to_path_buf();
        }
    }
    discovered
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn portable_env_and_marker_detection() {
        for truthy in ["1", "true", "TRUE", "yes", " on "] {
            assert!(is_portable_env(Some(truthy)), "{truthy}");
        }
        for falsy in ["0", "false", "no", "", "off"] {
            assert!(!is_portable_env(Some(falsy)), "{falsy}");
        }
        assert!(!is_portable_env(None));

        let dir = tempfile::tempdir().unwrap();
        assert!(!has_portable_marker(Some(dir.path())));
        std::fs::write(dir.path().join("portable.txt"), "1").unwrap();
        assert!(has_portable_marker(Some(dir.path())));
        std::fs::remove_file(dir.path().join("portable.txt")).unwrap();
        std::fs::write(dir.path().join("portable"), "").unwrap();
        assert!(is_portable_requested(Some(dir.path()), false, None));
        assert!(!is_portable_requested(None, false, None));
    }

    #[test]
    fn storage_paths_resolution_installed_portable_and_overrides() {
        let exe = tempfile::tempdir().unwrap();
        let default_local = exe.path().join("local-data");

        let installed = resolve_storage_paths(
            Some(exe.path()),
            Some(&default_local),
            None,
            false,
            None,
            None,
        )
        .unwrap();
        assert!(!installed.portable);
        assert_eq!(installed.data_dir, default_local);
        assert_eq!(installed.webview_data_dir, None);

        let portable = resolve_storage_paths(
            Some(exe.path()),
            Some(&default_local),
            None,
            true,
            None,
            None,
        )
        .unwrap();
        assert!(portable.portable);
        assert_eq!(portable.data_dir, exe.path().join("data"));
        assert_eq!(
            portable.webview_data_dir,
            Some(exe.path().join("data").join("webview2"))
        );

        let custom = resolve_storage_paths(
            None,
            None,
            Some(PathBuf::from("/tmp/ssd-sentinel-custom")),
            true,
            Some("1"),
            Some(PathBuf::new()),
        )
        .unwrap();
        assert!(custom.portable);
        assert_eq!(custom.data_dir, PathBuf::from("/tmp/ssd-sentinel-custom"));
        assert_eq!(
            custom.webview_data_dir,
            Some(PathBuf::from("/tmp/ssd-sentinel-custom").join("webview2"))
        );
    }

    #[test]
    fn resolve_smartctl_precedence_override_resource_and_dev_fallback() {
        let dir = tempfile::tempdir().unwrap();
        let explicit = dir.path().join("custom-smartctl");
        assert_eq!(
            resolve_smartctl(Some(explicit.clone()), Some(dir.path()), None),
            explicit
        );

        let res_dir = dir.path().join("resources");
        #[cfg(windows)]
        let res_bin = res_dir.join("smartmontools/bin/smartctl.exe");
        #[cfg(not(windows))]
        let res_bin = res_dir.join("smartmontools/smartctl");
        std::fs::create_dir_all(res_bin.parent().unwrap()).unwrap();
        std::fs::write(&res_bin, b"").unwrap();
        assert_eq!(
            resolve_smartctl(None, Some(&res_dir), None),
            strip_verbatim_prefix(res_bin)
        );

        let dev_bin = dir.path().join("dev-smartctl");
        std::fs::write(&dev_bin, b"").unwrap();
        let picked = resolve_smartctl(None, None, Some(&dev_bin));
        assert!(picked.is_file() || picked == crate::platform::discover_smartctl());
    }

    #[test]
    fn storage_paths_errors_env_override_and_verbatim_edge_cases() {
        let missing_exe = resolve_storage_paths(None, None, None, true, None, None).unwrap_err();
        assert!(missing_exe.contains("executable folder"));

        let missing_local = resolve_storage_paths(None, None, None, false, None, None).unwrap_err();
        assert!(missing_local.contains("local data folder"));

        let dir = tempfile::tempdir().unwrap();
        let wv_override = dir.path().join("custom-webview");
        let resolved = resolve_storage_paths(
            Some(dir.path()),
            None,
            None,
            true,
            None,
            Some(wv_override.clone()),
        )
        .unwrap();
        assert_eq!(resolved.webview_data_dir, Some(wv_override));

        let plain = dir.path().join("sub").join("file");
        assert_eq!(strip_verbatim_prefix(plain.clone()), plain);

        let user_dir = default_user_data_dir();
        assert!(!user_dir.as_os_str().is_empty());
    }

    #[test]
    fn portable_markers_ignore_directories_and_resolve_env_and_installed_overrides() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("portable")).unwrap();
        std::fs::create_dir(dir.path().join("portable.txt")).unwrap();
        assert!(!has_portable_marker(Some(dir.path())));

        let default_local = dir.path().join("local-data");
        let explicit = dir.path().join("custom-data");

        let env_portable = resolve_storage_paths(
            Some(dir.path()),
            Some(&default_local),
            None,
            false,
            Some("yes"),
            None,
        )
        .unwrap();
        assert!(env_portable.portable);
        assert_eq!(env_portable.data_dir, dir.path().join("data"));

        let installed_override = resolve_storage_paths(
            Some(dir.path()),
            Some(&default_local),
            Some(explicit.clone()),
            false,
            None,
            Some(PathBuf::new()),
        )
        .unwrap();
        assert!(!installed_override.portable);
        assert_eq!(installed_override.data_dir, explicit);
        assert_eq!(installed_override.webview_data_dir, None);

        let exe_dir = current_exe_dir().unwrap();
        assert!(exe_dir.is_dir());
    }
}
