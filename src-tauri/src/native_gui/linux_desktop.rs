//! Linux desktop integrations without C UI/D-Bus/tray library links:
//! - D-Bus StatusNotifierWatcher probe (Vanilla GNOME 50 Tray Guard)
//! - Lightweight pure-Rust `zbus` StatusNotifierItem + Desktop Notifications
//! - XDG Desktop Portal dark/light appearance query (`org.freedesktop.portal.Settings`)
//! - Safe `xdg-open` URL/path launcher & `ureq` GitHub release checker with SHA-256

#[allow(unused_imports)]
pub use super::updater::{check_github_updates, download_verified_asset, verify_downloaded_sha256};
#[cfg(test)]
use serde_json::json;
#[cfg(test)]
use sha2::{Digest, Sha256};
#[cfg(test)]
use std::{fs::File, io::Read};
use std::{
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::Duration,
};

#[cfg(target_os = "linux")]
pub fn has_status_notifier_watcher() -> bool {
    let Ok(conn) = zbus::blocking::Connection::session() else {
        return false;
    };
    let Ok(reply) = conn.call_method(
        Some("org.freedesktop.DBus"),
        "/org/freedesktop/DBus",
        Some("org.freedesktop.DBus"),
        "NameHasOwner",
        &("org.kde.StatusNotifierWatcher",),
    ) else {
        return false;
    };
    reply.body().deserialize::<bool>().unwrap_or(false)
}

#[cfg(not(target_os = "linux"))]
pub fn has_status_notifier_watcher() -> bool {
    true
}

/// Spawns a pure-Rust D-Bus StatusNotifierItem background service when a watcher is present.
/// Clicking Activate sets `restore_requested` to true so the main window un-minimizes/focuses.
#[cfg(target_os = "linux")]
pub fn start_status_notifier_item(
    restore_requested: Arc<AtomicBool>,
    quit_requested: Arc<AtomicBool>,
) -> bool {
    if !has_status_notifier_watcher() {
        return false;
    }

    struct SentinelSni {
        restore: Arc<AtomicBool>,
        quit: Arc<AtomicBool>,
    }

    #[zbus::interface(name = "org.kde.StatusNotifierItem")]
    impl SentinelSni {
        #[zbus(property)]
        fn category(&self) -> &str {
            "SystemServices"
        }
        #[zbus(property)]
        fn id(&self) -> &str {
            "ssd-sentinel"
        }
        #[zbus(property)]
        fn title(&self) -> &str {
            "SSD Sentinel"
        }
        #[zbus(property)]
        fn status(&self) -> &str {
            "Active"
        }
        #[zbus(property)]
        fn icon_name(&self) -> &str {
            "com.ssdsentinel.desktop"
        }
        #[zbus(property)]
        fn item_is_menu(&self) -> bool {
            false
        }
        fn activate(&self, _x: i32, _y: i32) {
            self.restore.store(true, Ordering::SeqCst);
        }
        fn secondary_activate(&self, _x: i32, _y: i32) {
            self.restore.store(true, Ordering::SeqCst);
        }
        fn context_menu(&self, _x: i32, _y: i32) {
            self.restore.store(true, Ordering::SeqCst);
        }
        fn quit(&self) {
            self.quit.store(true, Ordering::SeqCst);
        }
    }

    std::thread::Builder::new()
        .name("sni-tray".into())
        .spawn(move || {
            let pid = std::process::id();
            let bus_name = format!("org.kde.StatusNotifierItem-{pid}-1");
            let sni = SentinelSni {
                restore: restore_requested,
                quit: quit_requested,
            };
            let Ok(builder) = zbus::blocking::connection::Builder::session() else {
                return;
            };
            let Ok(builder) = builder.name(bus_name.as_str()) else {
                return;
            };
            let Ok(builder) = builder.serve_at("/StatusNotifierItem", sni) else {
                return;
            };
            let Ok(conn) = builder.build() else {
                return;
            };
            let _ = conn.call_method(
                Some("org.kde.StatusNotifierWatcher"),
                "/StatusNotifierWatcher",
                Some("org.kde.StatusNotifierWatcher"),
                "RegisterStatusNotifierItem",
                &(bus_name.as_str(),),
            );
            loop {
                std::thread::sleep(Duration::from_secs(60));
            }
        })
        .is_ok()
}

#[cfg(not(target_os = "linux"))]
pub fn start_status_notifier_item(
    _restore_requested: Arc<AtomicBool>,
    _quit_requested: Arc<AtomicBool>,
) -> bool {
    false
}

/// Queries `org.freedesktop.portal.Settings` for `org.freedesktop.appearance.color-scheme`:
/// `Some(true)` = dark, `Some(false)` = light, `None` = no preference / portal unavailable.
#[cfg(target_os = "linux")]
pub fn detect_portal_dark_mode() -> Option<bool> {
    let conn = zbus::blocking::Connection::session().ok()?;
    let reply = conn
        .call_method(
            Some("org.freedesktop.portal.Desktop"),
            "/org/freedesktop/portal/desktop",
            Some("org.freedesktop.portal.Settings"),
            "ReadOne",
            &("org.freedesktop.appearance", "color-scheme"),
        )
        .ok()?;
    let val: zbus::zvariant::OwnedValue = reply.body().deserialize().ok()?;
    let code = u32::try_from(&val).ok()?;
    match code {
        1 => Some(true),
        2 => Some(false),
        _ => None,
    }
}

#[cfg(not(target_os = "linux"))]
pub fn detect_portal_dark_mode() -> Option<bool> {
    None
}

#[cfg(target_os = "linux")]
pub fn send_desktop_notification(summary: &str, body: &str) {
    let summary = summary.to_owned();
    let body = body.to_owned();
    std::thread::spawn(move || {
        let Ok(conn) = zbus::blocking::Connection::session() else {
            return;
        };
        let hints: std::collections::HashMap<&str, zbus::zvariant::Value<'_>> =
            std::collections::HashMap::new();
        let actions: Vec<&str> = Vec::new();
        let _ = conn.call_method(
            Some("org.freedesktop.Notifications"),
            "/org/freedesktop/Notifications",
            Some("org.freedesktop.Notifications"),
            "Notify",
            &(
                "SSD Sentinel",
                0u32,
                "com.ssdsentinel.desktop",
                summary.as_str(),
                body.as_str(),
                actions,
                hints,
                5000i32,
            ),
        );
    });
}

#[cfg(not(target_os = "linux"))]
pub fn send_desktop_notification(_summary: &str, _body: &str) {}

fn validate_open_target(target: &str) -> Result<&str, String> {
    let trimmed = target.trim();
    if trimmed.is_empty() || trimmed.starts_with('-') || trimmed.chars().any(char::is_control) {
        return Err("Invalid open target.".into());
    }
    Ok(trimmed)
}

pub fn open_url_or_path(target: &str) -> Result<(), String> {
    let trimmed = validate_open_target(target)?;
    #[cfg(target_os = "linux")]
    {
        for bin in ["/usr/bin/xdg-open", "/bin/xdg-open", "xdg-open"] {
            if let Ok(mut child) = Command::new(bin)
                .arg(trimmed)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
            {
                std::thread::spawn(move || {
                    let _ = child.wait();
                });
                return Ok(());
            }
        }
        Err("xdg-open not available on PATH".into())
    }
    #[cfg(not(target_os = "linux"))]
    {
        Err(format!("Unsupported open helper for {trimmed}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native_gui::updater::{
        is_allowed_update_url, select_linux_release_asset, version_gt, write_verified_stream,
    };
    use std::io::Write;

    #[test]
    fn allowed_update_url_blocks_userinfo_and_non_allowlisted_hosts() {
        assert!(is_allowed_update_url(
            "https://github.com/yuefdev/ssd-sentinel/releases/latest"
        ));
        assert!(is_allowed_update_url(
            "https://objects.githubusercontent.com:443/release.tar.gz"
        ));
        assert!(!is_allowed_update_url(
            "http://github.com/yuefdev/ssd-sentinel"
        ));
        assert!(!is_allowed_update_url(
            "https://github.com:443@evil.com/payload"
        ));
        assert!(!is_allowed_update_url("https://user@github.com/payload"));
        assert!(!is_allowed_update_url(
            "https://github.com.evil.com/payload"
        ));
        assert!(!is_allowed_update_url(
            "https://github.com\\@evil.com/payload"
        ));
        assert!(!is_allowed_update_url(
            "https://github.com@evil.com/payload"
        ));
        assert!(!is_allowed_update_url("https://github.com:0/payload"));
        assert!(!is_allowed_update_url("https://github.com:abc/payload"));
        assert!(!is_allowed_update_url("https://github.com/a\r\nb"));
        assert!(!is_allowed_update_url("https://github.com/foo bar"));
        assert!(!is_allowed_update_url("https://github.com\\evil.com/x"));
    }

    #[test]
    fn version_gt_handles_prereleases_and_build_metadata() {
        assert!(version_gt("1.12.0", "1.11.0"));
        assert!(version_gt("1.12.0", "1.12.0-rc.1"));
        assert!(!version_gt("1.12.0-rc.1", "1.12.0"));
        assert!(version_gt("1.12.0-rc.2", "1.12.0-rc.1"));
        assert!(version_gt("1.12.0-rc.10", "1.12.0-rc.2"));
        assert!(!version_gt("1.12.0-rc.2", "1.12.0-rc.10"));
        assert!(version_gt("1.12.0-alpha.1", "1.12.0-alpha"));
        assert!(version_gt("1.12.0-beta", "1.12.0-1"));
        assert!(!version_gt("v1.12.0+build5", "1.12.0"));
        assert!(!version_gt("1.12.0", "1.12.0"));
    }

    #[test]
    fn select_linux_release_asset_prefers_matching_host_architecture() {
        let assets = vec![
            json!({"name": "SSD-Sentinel-1.12.0-win-x64.zip"}),
            json!({"name": "ssd-sentinel_1.12.0_arm64.deb"}),
            json!({"name": "ssd-sentinel_1.12.0_amd64.deb"}),
        ];
        assert_eq!(
            select_linux_release_asset(&assets, "aarch64").and_then(|v| v["name"].as_str()),
            Some("ssd-sentinel_1.12.0_arm64.deb")
        );
        assert_eq!(
            select_linux_release_asset(&assets, "x86_64").and_then(|v| v["name"].as_str()),
            Some("ssd-sentinel_1.12.0_amd64.deb")
        );

        let generic = vec![json!({"name": "ssd-sentinel-1.12.0-linux.tar.gz"})];
        assert_eq!(
            select_linux_release_asset(&generic, "x86_64").and_then(|v| v["name"].as_str()),
            Some("ssd-sentinel-1.12.0-linux.tar.gz")
        );

        let wrong_arch_only = vec![json!({"name": "ssd-sentinel_1.12.0_arm64.deb"})];
        assert!(select_linux_release_asset(&wrong_arch_only, "x86_64").is_none());
    }

    #[test]
    fn verify_downloaded_sha256_validates_format_and_digest() {
        let dir = tempfile::tempdir().unwrap();
        let file_path = dir.path().join("pkg.bin");
        let payload = b"ssd-sentinel-release-check";
        let mut f = File::create(&file_path).unwrap();
        f.write_all(payload).unwrap();
        f.sync_all().unwrap();

        let digest: String = Sha256::digest(payload)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        assert!(verify_downloaded_sha256(&file_path, &digest).is_ok());
        assert!(verify_downloaded_sha256(&file_path, &digest.to_ascii_uppercase()).is_ok());
        assert!(verify_downloaded_sha256(&file_path, &"0".repeat(64)).is_err());
        assert!(verify_downloaded_sha256(&file_path, "not-a-valid-sha256").is_err());
    }

    #[test]
    fn validate_open_target_rejects_empty_leading_dash_and_control_chars() {
        assert!(validate_open_target("").is_err());
        assert!(validate_open_target("   ").is_err());
        assert!(validate_open_target("--help").is_err());
        assert!(validate_open_target("-f").is_err());
        assert!(validate_open_target("https://example.com\nfoo").is_err());
        assert!(validate_open_target("https://example.com\0bar").is_err());
        assert_eq!(
            validate_open_target(" https://github.com ").unwrap(),
            "https://github.com"
        );
        assert_eq!(
            validate_open_target("/tmp/report.html").unwrap(),
            "/tmp/report.html"
        );
    }

    #[test]
    fn write_verified_stream_cleans_up_part_file_on_io_error() {
        struct FailingReader;
        impl Read for FailingReader {
            fn read(&mut self, _buf: &mut [u8]) -> std::io::Result<usize> {
                Err(std::io::Error::new(
                    std::io::ErrorKind::BrokenPipe,
                    "simulated stream read error",
                ))
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("update.deb");
        let part = dest.with_extension("part");
        let err = write_verified_stream(FailingReader, &dest, None).unwrap_err();
        assert!(err.contains("simulated stream read error"));
        assert!(!part.exists(), ".part file must be removed on I/O failure");
        assert!(!dest.exists());
    }
}
