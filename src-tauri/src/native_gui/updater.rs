//! GitHub release update checker, allowlisted download host validation, and SHA-256 verification.

use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{Read, Write},
    path::Path,
    time::Duration,
};

const REPO_API_LATEST: &str = "https://api.github.com/repos/yuefdev/ssd-sentinel/releases/latest";
const ALLOWED_UPDATE_HOSTS: &[&str] = &[
    "github.com",
    "api.github.com",
    "objects.githubusercontent.com",
    "release-assets.githubusercontent.com",
    "github-releases.githubusercontent.com",
];

pub(super) fn is_allowed_update_url(url: &str) -> bool {
    if url.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return false;
    }
    let Some(rest) = url.strip_prefix("https://") else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') || authority.contains('\\') {
        return false;
    }
    let host = match authority.rsplit_once(':') {
        Some((h, port_str)) => {
            if port_str.is_empty()
                || !port_str.bytes().all(|b| b.is_ascii_digit())
                || !matches!(port_str.parse::<u16>(), Ok(p) if p >= 1)
            {
                return false;
            }
            h
        }
        None => authority,
    };
    ALLOWED_UPDATE_HOSTS.contains(&host.to_ascii_lowercase().as_str())
}

fn parse_semver_parts(s: &str) -> (Vec<u64>, Option<&str>) {
    let trimmed = s.trim().trim_start_matches(['v', 'V']);
    let no_build = trimmed.split('+').next().unwrap_or("0");
    let (core, pre) = match no_build.split_once('-') {
        Some((c, p)) => (c, (!p.is_empty()).then_some(p)),
        None => (no_build, None),
    };
    let nums = core
        .split('.')
        .filter_map(|part| part.parse::<u64>().ok())
        .collect();
    (nums, pre)
}

fn cmp_prerelease(a: &str, b: &str) -> std::cmp::Ordering {
    let parse_num = |s: &str| {
        (!s.is_empty() && s.bytes().all(|c| c.is_ascii_digit()))
            .then(|| s.parse::<u64>().ok())
            .flatten()
    };
    let mut pa = a.split('.');
    let mut pb = b.split('.');
    loop {
        match (pa.next(), pb.next()) {
            (None, None) => return std::cmp::Ordering::Equal,
            (Some(_), None) => return std::cmp::Ordering::Greater,
            (None, Some(_)) => return std::cmp::Ordering::Less,
            (Some(sa), Some(sb)) => {
                let ord = match (parse_num(sa), parse_num(sb)) {
                    (Some(na), Some(nb)) => na.cmp(&nb),
                    (Some(_), None) => std::cmp::Ordering::Less,
                    (None, Some(_)) => std::cmp::Ordering::Greater,
                    (None, None) => sa.cmp(sb),
                };
                if ord != std::cmp::Ordering::Equal {
                    return ord;
                }
            }
        }
    }
}

pub(super) fn version_gt(a: &str, b: &str) -> bool {
    let (va, pre_a) = parse_semver_parts(a);
    let (vb, pre_b) = parse_semver_parts(b);
    let max_len = va.len().max(vb.len());
    for i in 0..max_len {
        let x = *va.get(i).unwrap_or(&0);
        let y = *vb.get(i).unwrap_or(&0);
        if x != y {
            return x > y;
        }
    }
    match (pre_a, pre_b) {
        (None, Some(_)) => true,
        (Some(_), None) | (None, None) => false,
        (Some(pa), Some(pb)) => cmp_prerelease(pa, pb) == std::cmp::Ordering::Greater,
    }
}

fn is_linux_asset_name(lower: &str) -> bool {
    lower.contains("ssd-sentinel")
        && (lower.ends_with(".appimage")
            || lower.ends_with(".deb")
            || lower.ends_with(".rpm")
            || (lower.contains("linux") && lower.ends_with(".tar.gz")))
}

fn asset_matches_arch(lower: &str, target_arch: &str) -> bool {
    let want: &[&str] = match target_arch {
        "x86_64" => &["x86_64", "amd64", "x64"],
        "aarch64" => &["aarch64", "arm64"],
        other => return lower.contains(other),
    };
    want.iter().any(|tok| lower.contains(tok))
}

fn asset_has_other_arch(lower: &str, target_arch: &str) -> bool {
    const KNOWN_ARCHES: &[&str] = &["x86_64", "amd64", "x64", "aarch64", "arm64"];
    KNOWN_ARCHES.iter().any(|tok| lower.contains(tok)) && !asset_matches_arch(lower, target_arch)
}

pub(super) fn select_linux_release_asset<'a>(
    assets: &'a [Value],
    target_arch: &str,
) -> Option<&'a Value> {
    let linux_assets: Vec<&Value> = assets
        .iter()
        .filter(|a| is_linux_asset_name(&a["name"].as_str().unwrap_or("").to_ascii_lowercase()))
        .collect();
    if let Some(arch_match) = linux_assets.iter().copied().find(|a| {
        asset_matches_arch(
            &a["name"].as_str().unwrap_or("").to_ascii_lowercase(),
            target_arch,
        )
    }) {
        return Some(arch_match);
    }
    linux_assets.into_iter().find(|a| {
        !asset_has_other_arch(
            &a["name"].as_str().unwrap_or("").to_ascii_lowercase(),
            target_arch,
        )
    })
}

pub fn check_github_updates(current_version: &str, en: bool) -> Result<Value, String> {
    let agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(12)))
        .build()
        .new_agent();
    let body: Value = agent
        .get(REPO_API_LATEST)
        .header("User-Agent", &format!("SSD-Sentinel/{current_version}"))
        .header("Accept", "application/vnd.github+json")
        .call()
        .map_err(|e| {
            crate::i18n::pick(
                en,
                &format!("Güncelleme denetimi başarısız: {e}"),
                &format!("Update check failed: {e}"),
            )
            .to_owned()
        })?
        .into_body()
        .read_json()
        .map_err(|e| format!("GitHub JSON parse error: {e}"))?;

    let tag = body["tag_name"].as_str().unwrap_or("").trim();
    let latest = tag.trim_start_matches(['v', 'V']);
    let has_update = !latest.is_empty() && version_gt(latest, current_version);
    let html_url = body["html_url"]
        .as_str()
        .filter(|u| is_allowed_update_url(u))
        .unwrap_or("https://github.com/yuefdev/ssd-sentinel/releases/latest");
    let asset = body["assets"]
        .as_array()
        .and_then(|arr| select_linux_release_asset(arr, std::env::consts::ARCH));
    Ok(json!({
        "current": current_version,
        "latest": latest,
        "has_update": has_update,
        "url": html_url,
        "notes": body["body"].as_str().unwrap_or(""),
        "asset_name": asset.and_then(|a| a["name"].as_str()),
        "asset_url": asset.and_then(|a| a["browser_download_url"].as_str()).filter(|u| is_allowed_update_url(u)),
    }))
}

#[allow(dead_code)]
pub fn verify_downloaded_sha256(path: &Path, expected_hex: &str) -> Result<(), String> {
    let expected = expected_hex.trim();
    if expected.len() != 64 || !expected.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("Invalid expected SHA-256 hex digest.".into());
    }
    let mut file = File::open(path).map_err(|e| e.to_string())?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let got: String = hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    if !got.eq_ignore_ascii_case(expected) {
        return Err(format!("SHA-256 mismatch: expected {expected}, got {got}"));
    }
    Ok(())
}

#[allow(dead_code)]
pub(super) fn write_verified_stream(
    mut reader: impl Read,
    dest: &Path,
    expected_sha256: Option<&str>,
) -> Result<(), String> {
    let tmp = dest.with_extension("part");
    let res = (|| -> Result<(), String> {
        {
            let mut out = File::create(&tmp).map_err(|e| e.to_string())?;
            let mut buf = [0u8; 64 * 1024];
            let mut total = 0usize;
            loop {
                let n = reader.read(&mut buf).map_err(|e| e.to_string())?;
                if n == 0 {
                    break;
                }
                total += n;
                if total > 256 * 1024 * 1024 {
                    return Err("Update package exceeded 256 MiB limit.".into());
                }
                out.write_all(&buf[..n]).map_err(|e| e.to_string())?;
            }
            out.sync_all().map_err(|e| e.to_string())?;
        }
        if let Some(hex) = expected_sha256 {
            verify_downloaded_sha256(&tmp, hex)?;
        }
        std::fs::rename(&tmp, dest).map_err(|e| e.to_string())
    })();
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    res
}

#[allow(dead_code)]
pub fn download_verified_asset(
    url: &str,
    dest: &Path,
    expected_sha256: Option<&str>,
) -> Result<(), String> {
    if !is_allowed_update_url(url) {
        return Err("Update URL host rejected by allowlist.".into());
    }
    let agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(60)))
        .build()
        .new_agent();
    let resp = agent.get(url).call().map_err(|e| e.to_string())?;
    write_verified_stream(resp.into_body().into_reader(), dest, expected_sha256)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cmp::Ordering;

    #[test]
    fn cmp_prerelease_follows_semver_numeric_alpha_and_length_rules() {
        assert_eq!(cmp_prerelease("alpha", "alpha"), Ordering::Equal);
        assert_eq!(cmp_prerelease("beta.2", "beta.10"), Ordering::Less);
        assert_eq!(cmp_prerelease("beta.10", "beta.2"), Ordering::Greater);
        assert_eq!(cmp_prerelease("1", "alpha"), Ordering::Less);
        assert_eq!(cmp_prerelease("alpha", "1"), Ordering::Greater);
        assert_eq!(cmp_prerelease("alpha", "alpha.1"), Ordering::Less);
        assert_eq!(cmp_prerelease("alpha.1", "alpha"), Ordering::Greater);
    }

    #[test]
    fn linux_asset_filters_match_packages_and_architectures() {
        for valid in [
            "ssd-sentinel_1.12.1_amd64.appimage",
            "ssd-sentinel_1.12.1_amd64.deb",
            "ssd-sentinel-1.12.1-1.x86_64.rpm",
            "ssd-sentinel-1.12.1-linux-x86_64.tar.gz",
        ] {
            assert!(is_linux_asset_name(valid), "{valid}");
        }
        for invalid in [
            "ssd-sentinel-1.12.1.exe",
            "ssd-sentinel-1.12.1.msi",
            "ssd-sentinel-1.12.1.dmg",
            "ssd-sentinel_1.12.1_amd64.deb.sha256",
            "other-app_1.0.deb",
        ] {
            assert!(!is_linux_asset_name(invalid), "{invalid}");
        }

        assert!(asset_matches_arch("ssd-sentinel-amd64.deb", "x86_64"));
        assert!(asset_matches_arch("ssd-sentinel-x64.tar.gz", "x86_64"));
        assert!(!asset_has_other_arch("ssd-sentinel-x86_64.rpm", "x86_64"));
        assert!(asset_has_other_arch("ssd-sentinel-arm64.deb", "x86_64"));

        assert!(asset_matches_arch("ssd-sentinel-arm64.deb", "aarch64"));
        assert!(!asset_has_other_arch("ssd-sentinel-aarch64.rpm", "aarch64"));
        assert!(asset_has_other_arch("ssd-sentinel-amd64.deb", "aarch64"));
    }

    #[test]
    fn verify_downloaded_sha256_errors_on_missing_file() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("does-not-exist.bin");
        assert!(verify_downloaded_sha256(&missing, &"a".repeat(64)).is_err());
    }
}
