use super::classifier::category_for_extension;
use super::codecs::decode_hex;
#[cfg(target_os = "linux")]
use super::linux_rec;
use super::pe_intel::analyze_pe_binary;
#[cfg(windows)]
use super::win;
use crate::platform;
use serde_json::Value;
use std::{
    fs::File,
    io::Read,
    path::{Path, PathBuf},
};

pub(super) fn sanitize_filename(raw: &str) -> String {
    raw.chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-' || *c == '.' || *c == ' ')
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join("_")
        .trim_matches('.')
        .chars()
        .take(48)
        .collect()
}

fn is_windows_reserved_device_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name).trim();
    matches!(
        stem.to_ascii_uppercase().as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

pub(super) fn sanitize_dest_filename(raw: &str) -> String {
    let base = Path::new(raw)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("kurtarilan_dosya.bin");
    let cleaned: String = base
        .chars()
        .filter(|c| {
            !c.is_control() && !matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*')
        })
        .collect();
    // Only trailing dots are stripped (Windows rejects them); a leading dot is the Unix
    // hidden-file marker and must survive (".bashrc", ".gitignore").
    let truncated: String = cleaned.trim().chars().take(120).collect();
    let trimmed = truncated.trim().trim_end_matches('.');
    if trimmed.is_empty() || trimmed.bytes().all(|b| b == b'.') {
        "kurtarilan_dosya.bin".into()
    } else if is_windows_reserved_device_name(trimmed) {
        format!("_{trimmed}")
    } else {
        trimmed.to_owned()
    }
}

pub(super) fn unique_dest_path(dest_dir: &Path, filename: &str) -> PathBuf {
    let initial = dest_dir.join(filename);
    if !initial.exists() {
        return initial;
    }
    let p = Path::new(filename);
    let stem = p
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("kurtarilan");
    let ext = p.extension().and_then(|s| s.to_str());
    for n in 2..=9999u32 {
        let candidate = match ext {
            Some(e) if !e.is_empty() => dest_dir.join(format!("{stem}_{n}.{e}")),
            _ => dest_dir.join(format!("{stem}_{n}")),
        };
        if !candidate.exists() {
            return candidate;
        }
    }
    dest_dir.join(format!("{}_{}", uuid::Uuid::new_v4().simple(), filename))
}

pub fn semantic_name_from_bytes(bytes: &[u8], ext: &str, index: usize) -> String {
    if let Some(pe) = analyze_pe_binary(bytes) {
        if let Some(orig) = pe.original_filename {
            let clean = sanitize_filename(&orig);
            if clean.len() >= 4 {
                if clean.to_ascii_lowercase().ends_with(&format!(".{ext}")) {
                    return clean;
                }
                return format!("{clean}_{index:03}.{ext}");
            }
        }
        if let Some(prod) = pe.product_name {
            let clean = sanitize_filename(&prod);
            if clean.len() >= 3 {
                return format!("{clean}_{index:03}.{ext}");
            }
        }
    }
    let text = String::from_utf8_lossy(&bytes[..bytes.len().min(8192)]);
    if let Some(pos) = text.find("/Title (") {
        if let Some(end) = text[pos + 8..].find(')') {
            let clean = sanitize_filename(&text[pos + 8..pos + 8 + end]);
            if clean.len() >= 3 {
                return format!("{clean}_{index:03}.{ext}");
            }
        }
    }
    let prefix = match category_for_extension(ext, bytes) {
        "exe_setup" | "game_portable" => "Kurtarilan_Uygulama",
        "document" => "Kurtarilan_Belge",
        "photo" => "Kurtarilan_Foto",
        "video_audio" => "Kurtarilan_Medya",
        "archive" => "Kurtarilan_Arsiv",
        "database_code" => "Kurtarilan_Veritabani",
        "system_lib" => "Kurtarilan_Sistem",
        _ => "Kurtarilan_Dosya",
    };
    format!("{prefix}_{index:03}.{ext}")
}

pub(super) fn extension_of(path: &str) -> String {
    Path::new(path)
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
}

pub(super) fn drive_letter_of(path: &Path) -> Option<char> {
    let s = path.to_string_lossy();
    let trimmed = s.strip_prefix("\\\\?\\").unwrap_or(&s);
    // Recognize UNC admin-share loopback paths such as `\\localhost\D$\...` or `\\127.0.0.1\C$\...`.
    if let Some(unc) = trimmed
        .strip_prefix("UNC\\")
        .or_else(|| trimmed.strip_prefix("unc\\"))
        .or_else(|| trimmed.strip_prefix("\\\\"))
    {
        let mut parts = unc.split(['\\', '/']).filter(|p| !p.is_empty());
        if let (Some(host), Some(share)) = (parts.next(), parts.next()) {
            let is_local = host.eq_ignore_ascii_case("localhost") || host == "127.0.0.1";
            let sb = share.as_bytes();
            if is_local && sb.len() == 2 && sb[0].is_ascii_alphabetic() && sb[1] == b'$' {
                return Some((sb[0] as char).to_ascii_uppercase());
            }
        }
    }
    let mut chars = trimmed.chars();
    let c0 = chars.next()?;
    let c1 = chars.next()?;
    (c0.is_ascii_alphabetic() && c1 == ':').then(|| c0.to_ascii_uppercase())
}

pub(super) fn same_source_volume(source_id: &str, dest_path: &Path) -> bool {
    let trimmed = source_id.trim();
    if trimmed.is_empty() {
        return false;
    }
    #[cfg(target_os = "linux")]
    if trimmed.starts_with('/') {
        use std::os::unix::fs::MetadataExt;
        let src_norm = platform::normalize_volume_id(trimmed);
        // Compare st_dev directly when both paths exist (catches bind mounts and Btrfs subvolumes).
        let mut dest_probe = dest_path;
        while !dest_probe.exists() {
            match dest_probe.parent() {
                Some(p) if !p.as_os_str().is_empty() => dest_probe = p,
                _ => break,
            }
        }
        if let (Ok(sm), Ok(dm)) = (
            std::fs::metadata(Path::new(&src_norm)),
            std::fs::metadata(dest_probe),
        ) {
            if sm.dev() == dm.dev() {
                return true;
            }
        }
        let dest_str = dest_probe.to_string_lossy();
        let mounts = crate::platform_linux::mounted_volumes();
        let best_dest = mounts
            .iter()
            .filter(|v| {
                let mp = v.mount_point.as_str();
                mp == "/" || dest_str == mp || dest_str.starts_with(&format!("{mp}/"))
            })
            .max_by_key(|v| v.mount_point.len());
        if let Some(bd) = best_dest {
            if platform::normalize_volume_id(&bd.mount_point) == src_norm {
                return true;
            }
            // Compare underlying block device (handles `/dev/*` source_id and Btrfs subvolumes).
            let src_dev = if trimmed.starts_with("/dev/") {
                Some(trimmed.to_owned())
            } else {
                mounts
                    .iter()
                    .find(|v| platform::normalize_volume_id(&v.mount_point) == src_norm)
                    .map(|v| v.source.clone())
            };
            if let Some(sd) = src_dev {
                let c_src = std::fs::canonicalize(&sd).unwrap_or_else(|_| PathBuf::from(&sd));
                let c_dst =
                    std::fs::canonicalize(&bd.source).unwrap_or_else(|_| PathBuf::from(&bd.source));
                if c_src == c_dst {
                    return true;
                }
            }
        }
        return false;
    }
    let clean_letter = trimmed.trim_end_matches([':', '\\', '/']);
    if let Some(src_char) = clean_letter
        .chars()
        .next()
        .filter(|c| c.is_ascii_alphabetic() && clean_letter.len() == 1)
        .map(|c| c.to_ascii_uppercase())
    {
        #[cfg(windows)]
        return drive_letter_of(dest_path) == Some(src_char);
        #[cfg(not(windows))]
        return drive_letter_of(dest_path).unwrap_or('C') == src_char;
    }
    false
}

pub(super) fn read_item_bytes_readonly(
    source_letter: &str,
    item: &Value,
    max_bytes: usize,
) -> Result<(Vec<u8>, u64), String> {
    let source = item["source"].as_str().unwrap_or("");
    let reported_size = item["size_bytes"].as_u64().unwrap_or(0);
    match source {
        "recycle_bin" | "vss_shadow" | "installer_cache" => {
            let src_str = item["locator"]["r_path"]
                .as_str()
                .or_else(|| item["locator"]["src_path"].as_str())
                .ok_or("Kaynak dosya yolu eksik.")?;
            let src_file = PathBuf::from(src_str);
            let is_vss = source == "vss_shadow";
            if !src_file.exists() || (!is_vss && platform::reparse(&src_file)) {
                return Err("Kaynak dosya artık disk üzerinde erişilebilir değil.".into());
            }
            let file_len = std::fs::metadata(&src_file)
                .map(|m| m.len())
                .unwrap_or(reported_size);
            let f = File::open(&src_file).map_err(|e| e.to_string())?;
            let mut buf = Vec::with_capacity((file_len as usize).min(max_bytes));
            f.take(max_bytes as u64)
                .read_to_end(&mut buf)
                .map_err(|e| e.to_string())?;
            Ok((buf, file_len))
        }
        "mft_resident" => {
            let hex = item["locator"]["resident_hex"]
                .as_str()
                .ok_or("MFT resident verisi bulunamadı.")?;
            let mut data = decode_hex(hex)?;
            let total = data.len() as u64;
            if data.len() > max_bytes {
                data.truncate(max_bytes);
            }
            Ok((data, total))
        }
        "mft_nonresident" | "carved" => {
            let src_trim = source_letter.trim();
            if src_trim.is_empty() {
                return Err("Kaynak bölüm bilgisi geçersiz.".into());
            }
            #[cfg(windows)]
            {
                let src_char = src_trim
                    .chars()
                    .next()
                    .map(|c| c.to_ascii_uppercase())
                    .ok_or("Kaynak bölüm harfi geçersiz.")?;
                let data = win::read_raw_bytes_from_volume(src_char, item, max_bytes)?;
                let total = reported_size.max(data.len() as u64);
                Ok((data, total))
            }
            #[cfg(target_os = "linux")]
            {
                let data = linux_rec::read_raw_bytes_from_volume(src_trim, item, max_bytes)?;
                let total = reported_size.max(data.len() as u64);
                Ok((data, total))
            }
            #[cfg(not(any(windows, target_os = "linux")))]
            {
                let _ = src_trim;
                Err("Ham sektör önizlemesi bu işletim sisteminde desteklenmiyor.".into())
            }
        }
        _ => Err("Bu kurtarma kaynağı için doğrudan okuma desteklenmiyor.".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::sanitize_dest_filename;

    #[test]
    fn sanitize_dest_filename_keeps_leading_dot_of_unix_hidden_files() {
        assert_eq!(sanitize_dest_filename(".bashrc"), ".bashrc");
        assert_eq!(sanitize_dest_filename(".gitignore"), ".gitignore");
        assert_eq!(sanitize_dest_filename(".config.tar.gz"), ".config.tar.gz");
    }

    #[test]
    fn sanitize_dest_filename_still_rejects_dot_only_names_and_trims_trailing_dots() {
        assert_eq!(sanitize_dest_filename("."), "kurtarilan_dosya.bin");
        assert_eq!(sanitize_dest_filename(".."), "kurtarilan_dosya.bin");
        assert_eq!(sanitize_dest_filename("..."), "kurtarilan_dosya.bin");
        assert_eq!(sanitize_dest_filename("report.txt."), "report.txt");
        assert_eq!(sanitize_dest_filename("a/b/photo.jpg"), "photo.jpg");
    }
}
