//! Developer & vibe-coding storage workspace.
//!
//! * Strictly deterministic (zero AI/ML, zero shell interpolation, zero extra crates).
//! * Analysis is **read-only** (metadata + directory sizing only).
//! * The only mutating helper is [`clean_dev_artifact_path`], which can delete nothing except
//!   manifest-paired rebuildable build artifacts (`node_modules`, `target`, `.venv`, ...) and a
//!   short allowlist of user-profile package caches. Source code, `.git` and `.env*` are never
//!   touched and nested reparse points are unlinked, never followed.

#[cfg(test)]
use crate::process;
use crate::{cow_fs, model::Disk, tiering};
mod cleaner;
mod helpers;
mod rules;
mod types;
mod wsl;

pub use cleaner::{
    clean_dev_artifact_checked, clean_dev_artifact_path, validate_cleanable_dev_path,
};
pub use helpers::{clean_token, path_key};
use helpers::{
    days_since, dir_size_cow, file_name_lower, fmt_gib, meta_is_reparse, modified_of,
    path_is_reparse, rfc3339, sha16, Budget,
};
use rules::*;
use serde_json::{json, Value};
#[cfg(test)]
use std::sync::atomic::AtomicBool;
use std::{
    collections::HashSet,
    path::{Component, Path, PathBuf},
    time::{Duration, Instant, SystemTime},
};
use types::*;
pub use types::{
    CleanKind, DevArtifact, DevCacheItem, DevProject, DevWorkspaceAnalysis, ScanConfig,
    WslVhdxItem, DEV_CACHE_TIME_BUDGET, DEV_SCAN_TIME_BUDGET,
};
use wsl::{scan_wsl_vhdx_files, vhdx_candidates};
pub use wsl::{validate_wsl_vhdx_path, validate_wsl_vhdx_path_with_roots, wsl_vhdx_roots};

// ---------------------------------------------------------------------------------------------
// Rules
// ---------------------------------------------------------------------------------------------

// ---------------------------------------------------------------------------------------------
// Project discovery
// ---------------------------------------------------------------------------------------------

struct ProjectProbe {
    manifests: HashSet<String>,
    has_git: bool,
}

fn probe_project(dir: &Path) -> Option<ProjectProbe> {
    let read = std::fs::read_dir(dir).ok()?;
    let mut manifests = HashSet::new();
    let mut has_git = false;
    for entry in read.flatten().take(5_000) {
        let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
        if name == ".git" {
            has_git = true;
        } else if PROJECT_MANIFESTS.contains(&name.as_str()) {
            manifests.insert(name);
        } else if name.ends_with(".csproj") {
            manifests.insert("*.csproj".to_owned());
        } else if name.ends_with(".sln") {
            manifests.insert("*.sln".to_owned());
        }
    }
    if manifests.is_empty() && !has_git {
        None
    } else {
        Some(ProjectProbe { manifests, has_git })
    }
}

fn detect_stack(probe: &ProjectProbe) -> &'static str {
    for (key, label) in STACK_PRIORITY {
        if probe.manifests.contains(*key) {
            return label;
        }
    }
    "Git Repo"
}

fn rule_for(name_lower: &str) -> Option<&'static ArtifactRule> {
    ARTIFACT_RULES.iter().find(|r| r.name == name_lower)
}

fn rule_satisfied(rule: &ArtifactRule, manifests: &HashSet<String>) -> bool {
    rule.needs.iter().any(|n| manifests.contains(*n))
}

fn dir_has_protected_marker(dir: &Path) -> bool {
    [".git", ".env", ".env.local"]
        .iter()
        .any(|m| dir.join(m).exists())
}

fn has_env_file(dir: &Path) -> bool {
    dir.join(".env").is_file() || dir.join(".env.local").is_file()
}

/// Newest mtime among non-artifact entries so rebuildable caches never mask a project's real age.
fn newest_source_mtime(dir: &Path) -> Option<SystemTime> {
    let mut newest: Option<SystemTime> = None;
    let mut bump = |t: Option<SystemTime>| {
        if let Some(t) = t {
            if newest.is_none_or(|n| t > n) {
                newest = Some(t);
            }
        }
    };
    let read = std::fs::read_dir(dir).ok()?;
    for entry in read.flatten().take(2_000) {
        let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
        let path = entry.path();
        if name == ".git" {
            for rel in ["index", "HEAD"] {
                bump(modified_of(&path.join(rel)));
            }
            continue;
        }
        if rule_for(&name).is_some() {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if meta_is_reparse(&meta) {
            continue;
        }
        bump(meta.modified().ok());
        if meta.is_dir() && !name.starts_with('.') {
            if let Ok(inner) = std::fs::read_dir(&path) {
                for child in inner.flatten().take(200) {
                    if let Ok(child_meta) = child.metadata() {
                        if !meta_is_reparse(&child_meta) {
                            bump(child_meta.modified().ok());
                        }
                    }
                }
            }
        }
    }
    newest
}

fn recent_git_edit(dir: &Path) -> bool {
    let index = modified_of(&dir.join(".git").join("index"));
    let head_log = modified_of(&dir.join(".git").join("logs").join("HEAD"));
    matches!((index, head_log), (Some(i), Some(h)) if i > h)
}

fn build_project(
    dir: &Path,
    probe: &ProjectProbe,
    disk_id: &str,
    budget: &mut Budget,
) -> DevProject {
    let mut artifacts = Vec::new();
    if let Ok(read) = std::fs::read_dir(dir) {
        let mut entries: Vec<_> = read.flatten().collect();
        entries.sort_by_key(|e| e.file_name());
        for entry in entries.into_iter().take(5_000) {
            let name = entry.file_name().to_string_lossy().into_owned();
            let lower = name.to_ascii_lowercase();
            let Some(rule) = rule_for(&lower) else {
                continue;
            };
            if !rule_satisfied(rule, &probe.manifests) {
                continue;
            }
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            if !meta.is_dir() || meta_is_reparse(&meta) {
                continue;
            }
            let path = entry.path();
            if dir_has_protected_marker(&path) {
                continue;
            }
            let report = dir_size_cow(&path, budget);
            if report.files == 0 {
                continue;
            }
            let path_str = path.to_string_lossy().into_owned();
            artifacts.push(DevArtifact {
                id: format!("art-{}", sha16(&path_key(&path_str))),
                name,
                clean_token: clean_token(disk_id, &path_str),
                path: path_str,
                size_bytes: report.unique_bytes,
                file_count: report.files,
                reclaimable_bytes: report.reclaimable_bytes,
                hardlinked_files: report.hardlinked_files,
                crosses_subvolume: report.crosses_subvolume,
                cow_warnings: report.warnings,
            });
        }
    }
    let artifact_bytes = artifacts.iter().map(|a| a.size_bytes).sum();
    let days = newest_source_mtime(dir).map(days_since).unwrap_or(0);
    let path_str = dir.to_string_lossy().into_owned();
    DevProject {
        id: format!("prj-{}", sha16(&path_key(&path_str))),
        name: dir
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| path_str.clone()),
        stack: detect_stack(probe).to_owned(),
        days_untouched: days,
        stale: days >= STALE_DAYS,
        has_git: probe.has_git,
        has_env: has_env_file(dir),
        recent_git_edit: recent_git_edit(dir),
        artifact_bytes,
        artifacts,
        path: path_str,
    }
}

fn is_skipped_dir_name(lower: &str) -> bool {
    lower.starts_with('.') || rule_for(lower).is_some() || lower == "node_modules"
}

fn discover_projects(
    roots: &[PathBuf],
    disk_id: &str,
    forbidden: &dyn Fn(&Path) -> bool,
    budget: &mut Budget,
) -> Vec<DevProject> {
    let mut projects = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut stack: Vec<(PathBuf, usize, Option<u64>)> = roots
        .iter()
        .rev()
        .map(|r| {
            #[cfg(unix)]
            let dev = {
                use std::os::unix::fs::MetadataExt;
                std::fs::metadata(r).map(|m| m.dev()).ok()
            };
            #[cfg(not(unix))]
            let dev = None;
            (r.clone(), 0, dev)
        })
        .collect();
    while let Some((dir, depth, root_dev)) = stack.pop() {
        if budget.exhausted || !budget.tick_dir() {
            break;
        }
        let key = path_key(&dir.to_string_lossy());
        if !seen.insert(key) || forbidden(&dir) {
            continue;
        }
        let probe = probe_project(&dir);
        let is_project = probe.is_some();
        if let Some(probe) = &probe {
            projects.push(build_project(&dir, probe, disk_id, budget));
        }
        if depth >= DEV_MAX_DEPTH {
            continue;
        }
        let Ok(read) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut children: Vec<PathBuf> = Vec::new();
        for entry in read.flatten().take(4_000) {
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            #[cfg(unix)]
            if let Some(r_dev) = root_dev {
                use std::os::unix::fs::MetadataExt;
                if meta.dev() != r_dev {
                    continue;
                }
            }
            if cow_fs::crosses_subvolume_boundary(root_dev, &entry.path(), &meta) {
                continue;
            }
            if !meta.is_dir() || meta_is_reparse(&meta) {
                continue;
            }
            let lower = entry.file_name().to_string_lossy().to_ascii_lowercase();
            if is_skipped_dir_name(&lower) {
                continue;
            }
            if is_project && !MONOREPO_DIRS.contains(&lower.as_str()) {
                continue;
            }
            children.push(entry.path());
        }
        children.sort();
        for child in children.into_iter().rev() {
            stack.push((child, depth + 1, root_dev));
        }
    }
    projects.sort_by(|a, b| {
        b.artifact_bytes
            .cmp(&a.artifact_bytes)
            .then_with(|| a.name.cmp(&b.name))
    });
    projects
}

/// Scans a single folder read-only for CLI `dev` inspection while enforcing system-path protections.
pub fn scan_directory_projects(root: &Path) -> Vec<DevProject> {
    let is_sys_forbidden =
        |p: &Path| crate::tiering::is_forbidden_path(p) || crate::platform::reparse(p);
    let mut budget = Budget::new(Duration::from_secs(12));
    discover_projects(&[root.to_path_buf()], "cli", &is_sys_forbidden, &mut budget)
}

// ---------------------------------------------------------------------------------------------
// Global caches, AI models & VHDX discovery
// ---------------------------------------------------------------------------------------------

fn cache_item(
    rule: &CacheRule,
    path: &Path,
    disk_id: &str,
    budget: &mut Budget,
    min_bytes: u64,
) -> Option<DevCacheItem> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    if !meta.is_dir() && !meta_is_reparse(&meta) {
        return None;
    }
    let is_junction = meta_is_reparse(&meta);
    let report = dir_size_cow(path, budget);
    if !is_junction && report.unique_bytes < min_bytes {
        return None;
    }
    let path_str = path.to_string_lossy().into_owned();
    let days = std::fs::metadata(path)
        .ok()
        .and_then(|m| m.modified().ok())
        .map(days_since)
        .unwrap_or(0);
    let can_clean = rule.can_clean && !is_junction && !report.crosses_subvolume;
    Some(DevCacheItem {
        id: format!("cache-{}", sha16(&path_key(&path_str))),
        name: rule.name.to_owned(),
        name_en: rule.name_en.to_owned(),
        kind: rule.kind.to_owned(),
        size_bytes: report.unique_bytes,
        file_count: report.files,
        days_untouched: days,
        is_junction,
        can_offload: !is_junction && !report.crosses_subvolume,
        can_clean,
        clean_token: can_clean.then(|| clean_token(disk_id, &path_str)),
        note_tr: rule.note_tr.to_owned(),
        note_en: rule.note_en.to_owned(),
        path: path_str,
        reclaimable_bytes: report.reclaimable_bytes,
        hardlinked_files: report.hardlinked_files,
        crosses_subvolume: report.crosses_subvolume,
        cow_warnings: report.warnings,
    })
}

fn scan_global_caches(
    profiles: &[PathBuf],
    disk_id: &str,
    forbidden: &dyn Fn(&Path) -> bool,
    budget: &mut Budget,
    min_bytes: u64,
) -> Vec<DevCacheItem> {
    let mut out = Vec::new();
    for profile in profiles {
        for rule in CACHE_RULES {
            if budget.exhausted {
                break;
            }
            let mut path = profile.clone();
            for part in rule.rel {
                path.push(part);
            }
            if forbidden(&path) && !path_is_reparse(&path) {
                continue;
            }
            if let Some(item) = cache_item(rule, &path, disk_id, budget, min_bytes) {
                out.push(item);
            }
        }
    }
    out.sort_by_key(|a| std::cmp::Reverse(a.size_bytes));
    out
}

// ---------------------------------------------------------------------------------------------
// Offload target & analysis
// ---------------------------------------------------------------------------------------------

/// Best NTFS companion volume on a *different* physical disk (HDD preferred, then spare SSD).
pub fn find_dev_offload_target(disks: &[Disk], source_disk_id: &str) -> Option<Value> {
    let mut best: Option<(bool, u64, Value)> = None;
    for disk in disks.iter().filter(|d| d.id != source_disk_id) {
        let is_hdd = disk.kind == "HDD";
        let is_ssd = tiering::is_ssd_disk(disk);
        if !is_hdd && !is_ssd {
            continue;
        }
        let min_free = if is_hdd {
            HDD_TARGET_MIN_FREE
        } else {
            SSD_TARGET_MIN_FREE
        };
        for volume in &disk.volumes {
            if cfg!(windows) && volume["filesystem"] != "NTFS" {
                continue;
            }
            let Some(letter) = volume["letter"].as_str().filter(|l| {
                if cfg!(windows) {
                    l.len() == 1
                } else {
                    crate::platform::is_valid_volume_id(l)
                }
            }) else {
                continue;
            };
            let free = volume["free_bytes"].as_u64().unwrap_or(0);
            if free < min_free {
                continue;
            }
            let norm_letter = if letter.starts_with('/') {
                letter.to_owned()
            } else {
                letter.to_ascii_uppercase()
            };
            let candidate = json!({
                "disk_id": disk.id,
                "model": disk.model,
                "letter": norm_letter,
                "type": disk.kind,
                "free_bytes": free,
                "direction": if is_hdd { "to_hdd" } else { "to_archive" }
            });
            let better = match &best {
                None => true,
                Some((best_hdd, best_free, _)) => {
                    (is_hdd && !*best_hdd) || (is_hdd == *best_hdd && free > *best_free)
                }
            };
            if better {
                best = Some((is_hdd, free, candidate));
            }
        }
    }
    best.map(|(_, _, v)| v)
}

/// Core analysis over explicit roots (unit-testable without a live Windows volume).
pub fn analyze_dev_workspace_root(
    cfg: &ScanConfig<'_>,
    disk_id: &str,
    letter: &str,
) -> DevWorkspaceAnalysis {
    let started = Instant::now();
    let mut project_budget = Budget::new(cfg.project_budget);
    let projects = discover_projects(&cfg.roots, disk_id, cfg.forbidden, &mut project_budget);
    let mut cache_budget = Budget::new(cfg.cache_budget);
    let global_caches = scan_global_caches(
        &cfg.profile_dirs,
        disk_id,
        cfg.forbidden,
        &mut cache_budget,
        cfg.min_cache_bytes,
    );
    let vhdx_files = scan_wsl_vhdx_files(&cfg.vhdx, letter);

    let total_artifact_bytes: u64 = projects.iter().map(|p| p.artifact_bytes).sum();
    let stale_artifact_bytes: u64 = projects
        .iter()
        .filter(|p| p.stale)
        .map(|p| p.artifact_bytes)
        .sum();
    let stale_reclaimable_bytes: u64 = projects
        .iter()
        .filter(|p| p.stale)
        .flat_map(|p| p.artifacts.iter())
        .filter(|a| !a.crosses_subvolume)
        .map(|a| a.reclaimable_bytes)
        .sum();
    let total_cache_bytes: u64 = global_caches
        .iter()
        .filter(|c| !c.is_junction)
        .map(|c| c.size_bytes)
        .sum();
    let total_vhdx_bytes: u64 = vhdx_files.iter().map(|v| v.size_bytes).sum();
    let reclaimable_cache: u64 = global_caches
        .iter()
        .filter(|c| c.can_clean)
        .map(|c| c.reclaimable_bytes)
        .sum();
    let total_reclaimable_bytes = stale_reclaimable_bytes.saturating_add(reclaimable_cache);
    let truncated = project_budget.exhausted || cache_budget.exhausted;

    let summary_tr = format!(
        "{} proje bulundu; yeniden üretilebilir yük {} ({} 14+ gün eski), yerel model ve paket önbellekleri {}, WSL/Docker VHDX {}.{}",
        projects.len(),
        fmt_gib(total_artifact_bytes, true),
        fmt_gib(stale_artifact_bytes, true),
        fmt_gib(total_cache_bytes, true),
        fmt_gib(total_vhdx_bytes, true),
        if truncated { " Tarama süre sınırında kesildi." } else { "" }
    );
    let summary_en = format!(
        "{} projects found; rebuildable load {} ({} untouched 14+ days), local model & package caches {}, WSL/Docker VHDX {}.{}",
        projects.len(),
        fmt_gib(total_artifact_bytes, false),
        fmt_gib(stale_artifact_bytes, false),
        fmt_gib(total_cache_bytes, false),
        fmt_gib(total_vhdx_bytes, false),
        if truncated { " Scan stopped at its time budget." } else { "" }
    );

    DevWorkspaceAnalysis {
        disk_id: disk_id.to_owned(),
        letter: letter.to_owned(),
        replay: false,
        scanned_roots: cfg
            .roots
            .iter()
            .map(|r| r.to_string_lossy().into_owned())
            .collect(),
        scan_ms: started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64,
        truncated,
        total_artifact_bytes,
        stale_artifact_bytes,
        total_cache_bytes,
        total_vhdx_bytes,
        total_reclaimable_bytes,
        offload_target: None,
        projects,
        global_caches,
        vhdx_files,
        summary_tr,
        summary_en,
    }
}

fn list_profile_dirs(letter: &str) -> Vec<PathBuf> {
    if letter.starts_with('/') {
        let mut out = Vec::new();
        let mount_path = Path::new(letter);
        let home_dir = if letter == "/" {
            PathBuf::from("/home")
        } else if mount_path.file_name().is_some_and(|n| n == "home") {
            mount_path.to_path_buf()
        } else {
            mount_path.join("home")
        };
        if let Ok(read) = std::fs::read_dir(&home_dir) {
            for entry in read.flatten() {
                let lower = entry.file_name().to_string_lossy().to_ascii_lowercase();
                if lower != "lost+found"
                    && entry
                        .metadata()
                        .map(|m| m.is_dir() && !meta_is_reparse(&m))
                        .unwrap_or(false)
                {
                    out.push(entry.path());
                }
            }
        }
        if let Some(env_home) = std::env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
        {
            if drive_letter(&env_home.to_string_lossy()).as_deref() == Some(letter)
                && env_home.is_dir()
                && !path_is_reparse(&env_home)
                && !out.contains(&env_home)
            {
                out.push(env_home);
            }
        }
        out.sort();
        return out;
    }
    let users = PathBuf::from(format!("{letter}:\\Users"));
    let Ok(read) = std::fs::read_dir(users) else {
        return Vec::new();
    };
    let mut out: Vec<PathBuf> = read
        .flatten()
        .filter(|entry| {
            let lower = entry.file_name().to_string_lossy().to_ascii_lowercase();
            !SKIP_USER_PROFILES.contains(&lower.as_str())
                && entry
                    .metadata()
                    .map(|m| m.is_dir() && !meta_is_reparse(&m))
                    .unwrap_or(false)
        })
        .map(|e| e.path())
        .collect();
    out.sort();
    out
}

fn build_roots(letter: &str, profiles: &[PathBuf], custom: Option<&Path>) -> Vec<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(custom) = custom {
        candidates.push(custom.to_path_buf());
    }
    if letter.starts_with('/') {
        let base = Path::new(letter);
        for name in ROOT_DEV_DIRS {
            candidates.push(base.join(name));
        }
    } else {
        for name in ROOT_DEV_DIRS {
            candidates.push(PathBuf::from(format!("{letter}:\\{name}")));
        }
    }
    for profile in profiles {
        for name in USER_DEV_DIRS {
            if letter.starts_with('/') && name.contains('\\') {
                candidates.push(profile.join(name.replace('\\', "/")));
            } else {
                candidates.push(profile.join(name));
            }
        }
    }
    #[cfg(unix)]
    let root_dev = if letter.starts_with('/') {
        use std::os::unix::fs::MetadataExt;
        std::fs::metadata(letter).map(|m| m.dev()).ok()
    } else {
        None
    };
    let mut seen = HashSet::new();
    candidates
        .into_iter()
        .filter(|p| {
            let meta_ok = std::fs::metadata(p).is_ok_and(|m| {
                #[cfg(unix)]
                if let Some(r_dev) = root_dev {
                    use std::os::unix::fs::MetadataExt;
                    if m.dev() != r_dev {
                        return false;
                    }
                }
                m.is_dir()
            });
            meta_ok && !path_is_reparse(p) && seen.insert(path_key(&p.to_string_lossy()))
        })
        .collect()
}

pub fn validate_custom_root(
    raw: &str,
    letter: &str,
    forbidden: &dyn Fn(&Path) -> bool,
) -> Result<PathBuf, String> {
    let text = raw.trim();
    if text.is_empty() || text.len() > 520 || text.chars().any(char::is_control) {
        return Err("Proje klasörü yolu geçersiz.".into());
    }
    let path = PathBuf::from(text);
    if path.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err("Proje klasörü yolu üst dizin içeremez.".into());
    }
    if letter.starts_with('/') {
        if !text.starts_with('/') {
            return Err("Proje klasörü seçili Linux bağlama noktasında olmalıdır.".into());
        }
        if drive_letter(text).as_deref() != Some(letter) {
            return Err("Proje klasörü seçili bölümde olmalıdır.".into());
        }
    } else {
        let path_letter = text
            .strip_prefix("\\\\?\\")
            .unwrap_or(text)
            .chars()
            .next()
            .filter(|c| c.is_ascii_alphabetic())
            .map(|c| c.to_ascii_uppercase().to_string())
            .ok_or("Proje klasörü bir sürücü harfiyle başlamalıdır.")?;
        if !path_letter.eq_ignore_ascii_case(letter) {
            return Err("Proje klasörü seçili bölümde olmalıdır.".into());
        }
    }
    let meta = std::fs::symlink_metadata(&path).map_err(|_| "Proje klasörü bulunamadı.")?;
    if !meta.is_dir() || meta_is_reparse(&meta) {
        return Err("Proje klasörü normal bir klasör olmalıdır.".into());
    }
    if forbidden(&path) {
        return Err("Sistem veya yasaklı klasör taranamaz.".into());
    }
    Ok(path)
}

/// Live, strictly read-only analysis for one NTFS volume.
pub fn analyze_dev_workspace(
    disks: &[Disk],
    selected: &Disk,
    letter: &str,
    custom_root: Option<&str>,
) -> Result<Value, String> {
    let forbidden: &dyn Fn(&Path) -> bool = &tiering::is_forbidden_path;
    let custom = match custom_root.map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw) => Some(validate_custom_root(raw, letter, forbidden)?),
        None => None,
    };
    let profiles = list_profile_dirs(letter);
    let roots = build_roots(letter, &profiles, custom.as_deref());
    let cfg = ScanConfig {
        roots,
        profile_dirs: profiles,
        vhdx: vhdx_candidates(),
        min_cache_bytes: MIN_CACHE_BYTES,
        project_budget: DEV_SCAN_TIME_BUDGET,
        cache_budget: DEV_CACHE_TIME_BUDGET,
        forbidden,
    };
    let mut analysis = analyze_dev_workspace_root(&cfg, &selected.id, letter);
    analysis.offload_target = find_dev_offload_target(disks, &selected.id);
    serde_json::to_value(analysis).map_err(|e| e.to_string())
}

/// Snapshot replay never touches the filesystem.
pub fn analyze_dev_workspace_replay(disks: &[Disk], selected: &Disk, letter: &str) -> Value {
    let analysis = DevWorkspaceAnalysis {
        disk_id: selected.id.clone(),
        letter: letter.to_owned(),
        replay: true,
        scanned_roots: Vec::new(),
        scan_ms: 0,
        truncated: false,
        total_artifact_bytes: 0,
        stale_artifact_bytes: 0,
        total_cache_bytes: 0,
        total_vhdx_bytes: 0,
        total_reclaimable_bytes: 0,
        offload_target: find_dev_offload_target(disks, &selected.id),
        projects: Vec::new(),
        global_caches: Vec::new(),
        vhdx_files: Vec::new(),
        summary_tr: "Kayıt modunda canlı proje taraması kapalıdır; canlı bir makinede proje ve önbellek analizi etkinleşir.".into(),
        summary_en: "Live project scanning is disabled in snapshot replay; switch to a live machine to analyze projects and caches.".into(),
    };
    serde_json::to_value(analysis).unwrap_or(Value::Null)
}

// ---------------------------------------------------------------------------------------------
// Safe deletion
// ---------------------------------------------------------------------------------------------

/// Volume letter (`C`) of an absolute Windows path, or Linux mount point (`/home`) of a POSIX path.
pub fn drive_letter(path: &str) -> Option<String> {
    let text = path.strip_prefix("\\\\?\\").unwrap_or(path);
    let bytes = text.as_bytes();
    if bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/')
    {
        return Some((bytes[0] as char).to_ascii_uppercase().to_string());
    }
    #[cfg(target_os = "linux")]
    if text.starts_with('/') {
        let mountinfo = std::fs::read_to_string("/proc/self/mountinfo").unwrap_or_default();
        let mounts = crate::platform_linux::parse_mountinfo_str(&mountinfo);
        let best = mounts
            .into_iter()
            .filter(|m| {
                let mp = m.mount_point.as_str();
                mp == "/"
                    || text == mp
                    || text
                        .strip_prefix(mp)
                        .is_some_and(|rest| rest.starts_with('/'))
            })
            .max_by_key(|m| m.mount_point.len());
        return Some(best.map(|m| m.mount_point).unwrap_or_else(|| "/".into()));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::Duration as StdDuration;

    fn sandbox(path: &Path) -> bool {
        tiering::is_forbidden_in_test_sandbox(path, None)
    }

    fn write(path: &Path, bytes: &[u8]) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, bytes).unwrap();
    }

    fn age(path: &Path, days: u64) {
        let file = fs::OpenOptions::new().write(true).open(path).unwrap();
        file.set_modified(SystemTime::now() - StdDuration::from_secs(days * 86_400))
            .unwrap();
    }

    fn config<'a>(
        roots: Vec<PathBuf>,
        profiles: Vec<PathBuf>,
        vhdx: Vec<(PathBuf, &'static str)>,
        forbidden: &'a dyn Fn(&Path) -> bool,
    ) -> ScanConfig<'a> {
        ScanConfig {
            roots,
            profile_dirs: profiles,
            vhdx,
            min_cache_bytes: 1,
            project_budget: StdDuration::from_secs(20),
            cache_budget: StdDuration::from_secs(20),
            forbidden,
        }
    }

    #[test]
    fn clean_token_is_deterministic_and_case_insensitive() {
        let a = clean_token("disk1", "C:\\Dev\\App\\node_modules");
        let b = clean_token("disk1", "c:/dev/app/NODE_MODULES/");
        assert_eq!(a, b);
        assert!(a.starts_with("dev_clean:disk1:"));
        assert_ne!(a, clean_token("disk2", "C:\\Dev\\App\\node_modules"));
    }

    #[test]
    fn discovers_projects_pairs_artifacts_and_protects_env_and_git() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("Projects");
        let web = root.join("web");
        write(&web.join("package.json"), b"{}");
        write(&web.join(".env"), b"SECRET=1");
        write(&web.join("src").join("index.ts"), b"export {}");
        write(
            &web.join("node_modules").join("a").join("b.js"),
            &[0u8; 4096],
        );
        write(&web.join(".next").join("cache.bin"), &[0u8; 2048]);
        write(&web.join(".git").join("index"), b"x");
        let rs = root.join("engine");
        write(&rs.join("Cargo.toml"), b"[package]");
        write(&rs.join("target").join("debug").join("x.bin"), &[0u8; 8192]);
        age(&rs.join("Cargo.toml"), 40);
        // Looks like an artifact but has no manifest -> must not be offered.
        write(&root.join("loose").join("node_modules").join("z.js"), b"z");
        // Artifact folder that hides a git repo -> protected.
        write(&web.join("dist").join(".git").join("HEAD"), b"ref");
        write(&web.join("dist").join("bundle.js"), b"js");

        let cfg = config(vec![root.clone()], vec![], vec![], &sandbox);
        let out = analyze_dev_workspace_root(&cfg, "disk1", "C");
        assert_eq!(out.projects.len(), 2, "{:?}", out.projects);

        let web_p = out.projects.iter().find(|p| p.name == "web").unwrap();
        assert_eq!(web_p.stack, "Node / JS");
        assert!(web_p.has_git);
        assert!(web_p.has_env);
        let names: Vec<_> = web_p.artifacts.iter().map(|a| a.name.as_str()).collect();
        assert!(names.contains(&"node_modules"));
        assert!(names.contains(&".next"));
        assert!(!names.contains(&"dist"), "dist hides .git: {names:?}");
        assert_eq!(web_p.artifact_bytes, 4096 + 2048);
        assert!(web_p
            .artifacts
            .iter()
            .all(|a| a.clean_token.starts_with("dev_clean:disk1:")));

        let rs_p = out.projects.iter().find(|p| p.name == "engine").unwrap();
        assert_eq!(rs_p.stack, "Rust");
        assert!(rs_p.stale, "40 day old project must be stale");
        assert!(rs_p.days_untouched >= 39);
        assert_eq!(rs_p.artifacts.len(), 1);
        assert_eq!(out.stale_artifact_bytes, 8192);
        assert_eq!(out.total_artifact_bytes, 4096 + 2048 + 8192);
    }

    #[test]
    fn forbidden_roots_are_never_scanned() {
        let tmp = tempfile::tempdir().unwrap();
        let win = tmp.path().join("Windows");
        write(&win.join("package.json"), b"{}");
        write(&win.join("node_modules").join("a.js"), b"a");
        let cfg = config(vec![win], vec![], vec![], &sandbox);
        let out = analyze_dev_workspace_root(&cfg, "d", "C");
        assert!(out.projects.is_empty());
    }

    #[test]
    fn global_cache_classification_respects_size_floor_and_clean_flags() {
        let tmp = tempfile::tempdir().unwrap();
        let profile = tmp.path().join("Users").join("dev");
        write(
            &profile.join(".ollama").join("models").join("blob.bin"),
            &[1u8; 20_000],
        );
        write(
            &profile.join(".npm").join("_cacache").join("x"),
            &[1u8; 5_000],
        );
        write(
            &profile.join(".cache").join("pip").join("w.whl"),
            &[1u8; 100],
        );
        let mut cfg = config(vec![], vec![profile.clone()], vec![], &sandbox);
        cfg.min_cache_bytes = 1_000;
        let out = analyze_dev_workspace_root(&cfg, "disk1", "C");
        assert_eq!(out.global_caches.len(), 2, "{:?}", out.global_caches);
        let ollama = out
            .global_caches
            .iter()
            .find(|c| c.kind == "ai_model")
            .unwrap();
        assert!(ollama.can_offload && !ollama.can_clean && ollama.clean_token.is_none());
        let npm = out
            .global_caches
            .iter()
            .find(|c| c.kind == "pkg_cache")
            .unwrap();
        assert!(npm.can_clean && npm.clean_token.is_some());
        assert_eq!(out.total_cache_bytes, 25_000);
        assert_eq!(out.total_reclaimable_bytes, 5_000);
    }

    #[test]
    fn safe_clean_removes_only_the_allowlisted_artifact() {
        let tmp = tempfile::tempdir().unwrap();
        let app = tmp.path().join("app");
        write(&app.join("package.json"), b"{}");
        write(&app.join(".env"), b"KEY=1");
        write(&app.join("src").join("main.ts"), b"code");
        write(
            &app.join("node_modules").join("p").join("i.js"),
            &[7u8; 1024],
        );
        write(&app.join("node_modules").join("q.js"), &[7u8; 512]);
        let cancel = AtomicBool::new(false);
        let res =
            clean_dev_artifact_path(&app.join("node_modules"), &cancel, &mut |_, _| {}, &sandbox)
                .unwrap();
        assert_eq!(res["freed_bytes"], 1536);
        assert_eq!(res["root_removed"], true);
        assert!(!app.join("node_modules").exists());
        assert_eq!(fs::read(app.join(".env")).unwrap(), b"KEY=1");
        assert_eq!(fs::read(app.join("src").join("main.ts")).unwrap(), b"code");
        assert!(app.join("package.json").is_file());
    }

    #[test]
    fn safe_clean_rejects_source_unpaired_and_protected_directories() {
        let tmp = tempfile::tempdir().unwrap();
        let app = tmp.path().join("app");
        write(&app.join("package.json"), b"{}");
        write(&app.join("src").join("main.ts"), b"code");
        write(&app.join("dist").join(".env"), b"S=1");
        write(&app.join("build").join(".git").join("HEAD"), b"ref");
        let loose = tmp.path().join("loose");
        write(&loose.join("node_modules").join("a.js"), b"a");
        let cancel = AtomicBool::new(false);
        for bad in [
            app.join("src"),
            app.clone(),
            app.join("dist"),
            app.join("build"),
            loose.join("node_modules"),
            tmp.path().join("missing"),
        ] {
            assert!(
                clean_dev_artifact_path(&bad, &cancel, &mut |_, _| {}, &sandbox).is_err(),
                "{} must be rejected",
                bad.display()
            );
        }
        assert_eq!(fs::read(app.join("src").join("main.ts")).unwrap(), b"code");
        assert_eq!(fs::read(app.join("dist").join(".env")).unwrap(), b"S=1");
        assert!(loose.join("node_modules").join("a.js").is_file());
        // Production firewall blocks protected system components outright.
        let win = Path::new("C:\\Windows\\node_modules");
        assert!(validate_cleanable_dev_path(win, &tiering::is_forbidden_path).is_err());
    }

    #[test]
    fn package_cache_leaf_requires_user_profile_layout() {
        let tmp = tempfile::tempdir().unwrap();
        let ok = tmp.path().join("Users").join("dev").join(".npm");
        write(&ok.join("_cacache").join("x"), b"x");
        assert_eq!(
            validate_cleanable_dev_path(&ok, &sandbox).unwrap(),
            CleanKind::PackageCache
        );
        let wrong = tmp.path().join("Other").join("dev").join(".npm");
        write(&wrong.join("x"), b"x");
        assert!(validate_cleanable_dev_path(&wrong, &sandbox).is_err());
        let ai = tmp
            .path()
            .join("Users")
            .join("dev")
            .join(".ollama")
            .join("models");
        write(&ai.join("m.bin"), b"m");
        assert!(
            validate_cleanable_dev_path(&ai, &sandbox).is_err(),
            "AI models must never be deletable"
        );
    }

    #[cfg(windows)]
    #[test]
    fn clean_unlinks_nested_junction_without_touching_its_target() {
        let tmp = tempfile::tempdir().unwrap();
        let app = tmp.path().join("app");
        write(&app.join("package.json"), b"{}");
        let outside = tmp.path().join("outside");
        write(&outside.join("keep.txt"), b"precious");
        write(&app.join("node_modules").join("a.js"), b"a");
        let link = app.join("node_modules").join("linked");
        let status = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&link)
            .arg(&outside)
            .output()
            .unwrap();
        assert!(status.status.success(), "mklink failed");
        let cancel = AtomicBool::new(false);
        clean_dev_artifact_path(&app.join("node_modules"), &cancel, &mut |_, _| {}, &sandbox)
            .unwrap();
        assert!(!app.join("node_modules").exists());
        assert_eq!(fs::read(outside.join("keep.txt")).unwrap(), b"precious");
    }

    #[test]
    fn clean_honours_cancellation() {
        let tmp = tempfile::tempdir().unwrap();
        let app = tmp.path().join("app");
        write(&app.join("package.json"), b"{}");
        write(&app.join("node_modules").join("a.js"), b"a");
        let cancel = AtomicBool::new(true);
        let err =
            clean_dev_artifact_path(&app.join("node_modules"), &cancel, &mut |_, _| {}, &sandbox)
                .unwrap_err();
        assert_eq!(err, process::CANCELLED);
        assert!(app.join("node_modules").join("a.js").is_file());
    }

    #[test]
    fn vhdx_validation_rejects_metacharacters_traversal_and_foreign_paths() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("wsl");
        let good = root.join("distro").join("ext4.vhdx");
        write(&good, b"vhdx");
        let roots = vec![root.clone()];
        let ok = validate_wsl_vhdx_path_with_roots(&good.to_string_lossy(), &roots).unwrap();
        assert!(ok.to_string_lossy().ends_with("ext4.vhdx"));

        for bad in [
            "".to_owned(),
            format!("{}\\..\\ext4.vhdx", root.display()),
            format!("{}\"; format c:", good.display()),
            format!("{}`whoami`", good.display()),
            format!("{} & calc", good.display()),
            format!("{}\r\nselect", good.display()),
        ] {
            assert!(
                validate_wsl_vhdx_path_with_roots(&bad, &roots).is_err(),
                "{bad:?} must be rejected"
            );
        }
        let other = tmp.path().join("elsewhere").join("ext4.vhdx");
        write(&other, b"vhdx");
        assert!(validate_wsl_vhdx_path_with_roots(&other.to_string_lossy(), &roots).is_err());
        let wrong_ext = root.join("distro").join("notes.txt");
        write(&wrong_ext, b"t");
        assert!(validate_wsl_vhdx_path_with_roots(&wrong_ext.to_string_lossy(), &roots).is_err());
        let renamed = root.join("distro").join("evil.vhdx");
        write(&renamed, b"v");
        assert!(validate_wsl_vhdx_path_with_roots(&renamed.to_string_lossy(), &roots).is_err());
        assert!(validate_wsl_vhdx_path_with_roots(&root.to_string_lossy(), &roots).is_err());
    }

    #[test]
    fn vhdx_scan_filters_by_volume_letter() {
        let tmp = tempfile::tempdir().unwrap();
        let f = tmp.path().join("ext4.vhdx");
        write(&f, &[0u8; 64]);
        let letter = drive_letter(&f.to_string_lossy()).unwrap_or_default();
        let items = scan_wsl_vhdx_files(&[(f.clone(), "wsl_vhdx")], &letter);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].size_bytes, 64);
        assert!(scan_wsl_vhdx_files(&[(f.clone(), "wsl_vhdx")], "Q").is_empty());
        #[cfg(unix)]
        {
            assert_eq!(
                scan_wsl_vhdx_files(&[(f.clone(), "wsl_vhdx")], "/").len(),
                1
            );
            let mount = tmp.path().to_string_lossy().into_owned();
            assert_eq!(
                scan_wsl_vhdx_files(&[(f.clone(), "wsl_vhdx")], &mount).len(),
                1
            );
            assert!(scan_wsl_vhdx_files(&[(f, "wsl_vhdx")], "/nonexistent-mount").is_empty());
        }
    }

    #[test]
    fn custom_root_validation_enforces_volume_and_firewall() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("mine");
        fs::create_dir_all(&dir).unwrap();
        let letter = drive_letter(&dir.to_string_lossy()).unwrap_or_default();
        assert!(validate_custom_root(&dir.to_string_lossy(), &letter, &sandbox).is_ok());
        assert!(validate_custom_root(&dir.to_string_lossy(), "Q", &sandbox).is_err());
        assert!(validate_custom_root("", &letter, &sandbox).is_err());
        assert!(validate_custom_root(&format!("{letter}:\\..\\x"), &letter, &sandbox).is_err());
        assert!(validate_custom_root("C:\\Windows", "C", &tiering::is_forbidden_path).is_err());
        assert!(validate_custom_root("C:\\", "C", &tiering::is_forbidden_path).is_err());
    }

    #[test]
    fn drive_letter_parses_plain_and_verbatim_paths() {
        assert_eq!(drive_letter("e:\\a").as_deref(), Some("E"));
        assert_eq!(drive_letter("\\\\?\\D:\\x").as_deref(), Some("D"));
        assert_eq!(drive_letter("relative\\x"), None);
        assert_eq!(drive_letter("C:"), None);
    }

    #[test]
    fn dev_workspace_deduplicates_hardlinked_artifacts_and_tracks_external_links() {
        let tmp = tempfile::tempdir().unwrap();
        let proj = tmp.path().join("my_app");
        let nm = proj.join("node_modules");
        let store = tmp.path().join("pnpm_store");
        fs::create_dir_all(&nm).unwrap();
        fs::create_dir_all(&store).unwrap();
        write(&proj.join("package.json"), b"{\"name\":\"demo\"}");
        age(&proj.join("package.json"), 30);

        let pkg_a = nm.join("pkg_a.js");
        let pkg_b = nm.join("pkg_b.js");
        write(&pkg_a, &vec![b'a'; 8192]);
        fs::hard_link(&pkg_a, &pkg_b).unwrap();

        // External hardlink inside pnpm_store keeps shared.js non-reclaimable if only node_modules is deleted.
        let ext_src = store.join("shared.js");
        let ext_link = nm.join("shared.js");
        write(&ext_src, &vec![b's'; 4096]);
        fs::hard_link(&ext_src, &ext_link).unwrap();

        // Use the test sandbox predicate so %TEMP% under Windows AppData is scannable.
        let cfg = config(vec![tmp.path().to_path_buf()], vec![], vec![], &sandbox);
        let analysis = analyze_dev_workspace_root(&cfg, "disk-cow", "C");
        assert_eq!(analysis.projects.len(), 1);
        assert_eq!(analysis.projects[0].artifacts.len(), 1);
        let art = &analysis.projects[0].artifacts[0];
        assert_eq!(art.size_bytes, 8192 + 4096);
        assert_eq!(art.reclaimable_bytes, 8192);
        assert_eq!(art.hardlinked_files, 3);
        assert!(!art.cow_warnings.is_empty());
        assert_eq!(analysis.total_reclaimable_bytes, 8192);
    }
}
