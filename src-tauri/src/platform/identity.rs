//! Physical disk identity normalization, model compatibility, byte-swapped serial decoding, and PCIe link ceilings.

pub(super) fn canonical(text: &str) -> String {
    text.trim().to_lowercase()
}

pub(super) fn normalize_model(s: &str) -> String {
    let mut cur: String = s
        .trim()
        .to_ascii_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    loop {
        let mut changed = false;
        for prefix in [
            "nvme ", "ata ", "scsi ", "sata ", "usb ", "raid ", "nvme-", "ata-",
        ] {
            if let Some(rest) = cur.strip_prefix(prefix) {
                cur = rest.trim().to_owned();
                changed = true;
                break;
            }
        }
        if changed {
            continue;
        }
        for suffix in [
            " scsi disk device",
            " ata device",
            " usb device",
            " disk device",
        ] {
            if let Some(rest) = cur.strip_suffix(suffix) {
                cur = rest.trim().to_owned();
                changed = true;
                break;
            }
        }
        if !changed {
            break;
        }
    }
    cur
}

fn compact_alnum(s: &str) -> String {
    normalize_model(s)
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect()
}

pub(super) fn model_strings_compatible(a: &str, b: &str) -> bool {
    let na = normalize_model(a);
    let nb = normalize_model(b);
    if na.is_empty() || nb.is_empty() {
        return false;
    }
    if na == nb {
        return true;
    }
    let ca = compact_alnum(&na);
    let cb = compact_alnum(&nb);
    if ca.is_empty() || cb.is_empty() {
        return false;
    }
    if ca == cb {
        return true;
    }
    let (short, long) = if ca.len() <= cb.len() {
        (&ca, &cb)
    } else {
        (&cb, &ca)
    };
    short.len() >= 8 && (long.starts_with(short.as_str()) || long.ends_with(short.as_str()))
}

pub(super) fn swap_byte_pairs(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len());
    for chunk in bytes.chunks(2) {
        if chunk.len() == 2 {
            out.push(chunk[1]);
            out.push(chunk[0]);
        } else {
            out.push(chunk[0]);
        }
    }
    out
}

pub(super) fn bytes_to_clean_ascii(bs: &[u8]) -> Option<String> {
    if !bs.iter().all(|&b| b == 0 || (0x20..=0x7E).contains(&b)) {
        return None;
    }
    let text: String = bs.iter().filter(|&&b| b != 0).map(|&b| b as char).collect();
    let trimmed = text.trim().to_owned();
    (trimmed.len() >= 4 && trimmed.chars().any(|c| c.is_ascii_alphanumeric())).then_some(trimmed)
}

pub(super) fn push_unique_str(out: &mut Vec<String>, val: String) {
    if !val.is_empty() && !out.iter().any(|existing| existing == &val) {
        out.push(val);
    }
}

pub(super) fn decode_serial_variants(raw: &str) -> Vec<String> {
    let trimmed = raw.trim().trim_end_matches('.').trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let mut out = vec![trimmed.to_owned()];
    let no_ws: String = trimmed
        .chars()
        .filter(|c| !c.is_ascii_whitespace())
        .collect();
    if (12..=80).contains(&no_ws.len())
        && no_ws.len().is_multiple_of(2)
        && no_ws.bytes().all(|b| b.is_ascii_hexdigit())
    {
        let mut raw_bytes = Vec::with_capacity(no_ws.len() / 2);
        let bytes = no_ws.as_bytes();
        let mut valid = true;
        for pair in bytes.as_chunks::<2>().0 {
            let Ok(s) = std::str::from_utf8(pair) else {
                valid = false;
                break;
            };
            let Ok(b) = u8::from_str_radix(s, 16) else {
                valid = false;
                break;
            };
            raw_bytes.push(b);
        }
        if valid {
            if let Some(s) = bytes_to_clean_ascii(&raw_bytes) {
                push_unique_str(&mut out, s);
            }
            if let Some(s) = bytes_to_clean_ascii(&swap_byte_pairs(&raw_bytes)) {
                push_unique_str(&mut out, s);
            }
        }
    }
    if trimmed.len() >= 8 && trimmed.bytes().all(|b| (0x20..=0x7E).contains(&b)) {
        if trimmed.len().is_multiple_of(2) {
            let swapped = String::from_utf8_lossy(&swap_byte_pairs(trimmed.as_bytes()))
                .trim()
                .to_owned();
            push_unique_str(&mut out, swapped);
        } else {
            for padded in [format!("{trimmed} "), format!(" {trimmed}")] {
                let swapped = String::from_utf8_lossy(&swap_byte_pairs(padded.as_bytes()))
                    .trim()
                    .to_owned();
                push_unique_str(&mut out, swapped);
            }
        }
    }
    out
}

fn canon_serial_forms(s: &str) -> Vec<String> {
    let low = canonical(s);
    let base = low.trim_end_matches('.').trim();
    if base.is_empty() {
        return Vec::new();
    }
    let mut forms = vec![base.to_owned()];
    let compact: String = base
        .chars()
        .filter(|c| !matches!(c, ' ' | '_' | '-' | '.'))
        .collect();
    push_unique_str(&mut forms, compact);
    if let Some(rest) = base.strip_prefix("wd-") {
        if rest.len() >= 8 {
            push_unique_str(&mut forms, rest.to_owned());
            let rest_compact: String = rest
                .chars()
                .filter(|c| !matches!(c, ' ' | '_' | '-' | '.'))
                .collect();
            push_unique_str(&mut forms, rest_compact);
        }
    }
    forms
}

pub(super) fn serials_match(disk_serial: &str, os_raw: &str) -> bool {
    if disk_serial.trim().is_empty() || os_raw.trim().is_empty() {
        return false;
    }
    let disk_forms = canon_serial_forms(disk_serial);
    if disk_forms.is_empty() {
        return false;
    }
    for variant in decode_serial_variants(os_raw) {
        for vf in canon_serial_forms(&variant) {
            if vf.len() >= 4 && disk_forms.iter().any(|df| df == &vf) {
                return true;
            }
        }
    }
    false
}

pub(super) fn normalize_hex_id(raw: &str) -> Option<String> {
    let low = raw.trim().to_ascii_lowercase();
    let stripped = low
        .strip_prefix("eui.")
        .or_else(|| low.strip_prefix("naa."))
        .or_else(|| low.strip_prefix("nguid."))
        .unwrap_or(&low);
    let hex: String = stripped
        .chars()
        .filter(|c| !matches!(c, '_' | '-' | '.') && !c.is_ascii_whitespace())
        .collect();
    (matches!(hex.len(), 16 | 32)
        && hex.bytes().all(|b| b.is_ascii_hexdigit())
        && hex.bytes().any(|b| b != b'0'))
    .then_some(hex)
}

pub(super) fn looks_like_synthesized_os_id(raw: &str) -> bool {
    let t = raw.trim();
    if t.is_empty() || normalize_hex_id(t).is_some() {
        return true;
    }
    let stripped: String = t
        .chars()
        .filter(|c| !matches!(c, '_' | '-' | '.'))
        .collect();
    !stripped.is_empty() && stripped.bytes().all(|b| b == b'0')
}

pub(super) fn pcie_ceiling_mb_s(gen: u64, width: u64) -> Option<u64> {
    let per_lane: u64 = match gen {
        1 => 250,
        2 => 500,
        3 => 985,
        4 => 1969,
        5 => 3938,
        _ => return None,
    };
    Some(per_lane.saturating_mul(width))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn byte_swap_clean_ascii_and_synthesized_id_helpers_cover_edge_cases() {
        assert_eq!(swap_byte_pairs(b"ABCD"), b"BADC");
        assert_eq!(swap_byte_pairs(b"ABCDE"), b"BADCE");

        assert_eq!(
            bytes_to_clean_ascii(b"  SN1234 \0\0"),
            Some("SN1234".into())
        );
        assert_eq!(bytes_to_clean_ascii(b"abc"), None);
        assert_eq!(bytes_to_clean_ascii(b"SN\x01234"), None);

        assert!(looks_like_synthesized_os_id(""));
        assert!(looks_like_synthesized_os_id("0000-0000_0000"));
        assert!(looks_like_synthesized_os_id("eui.0025-38B1-2345-6789"));
        assert!(!looks_like_synthesized_os_id("S4EVNX0M123456"));
    }

    #[test]
    fn hex_id_normalization_serial_variants_and_pcie_ceilings_work() {
        assert_eq!(
            normalize_hex_id("naa.5000C50012345678"),
            Some("5000c50012345678".into())
        );
        assert_eq!(
            normalize_hex_id("nguid.00112233445566778899aabbccddeeff"),
            Some("00112233445566778899aabbccddeeff".into())
        );
        assert_eq!(normalize_hex_id("0000000000000000"), None);
        assert_eq!(normalize_hex_id("not-hex-00112233"), None);
        // Correct length (16) but one non-hex character: must fail the hex-digit check itself.
        assert_eq!(
            normalize_hex_id("0123456789abcdef"),
            Some("0123456789abcdef".into())
        );
        assert_eq!(normalize_hex_id("0123456789abcdeg"), None);

        assert_eq!(
            decode_serial_variants("4142434431323334"),
            vec![
                "4142434431323334".to_string(),
                "ABCD1234".into(),
                "BADC2143".into(),
                "1424344413233343".into(),
            ]
        );
        assert_eq!(
            decode_serial_variants("ABCDEFG12"),
            vec![
                "ABCDEFG12".to_string(),
                "BADCFE1G 2".into(),
                "A CBEDGF21".into(),
            ]
        );

        assert_eq!(pcie_ceiling_mb_s(1, 4), Some(1000));
        assert_eq!(pcie_ceiling_mb_s(2, 4), Some(2000));
        assert_eq!(pcie_ceiling_mb_s(3, 4), Some(3940));
        assert_eq!(pcie_ceiling_mb_s(4, 4), Some(7876));
        assert_eq!(pcie_ceiling_mb_s(5, 4), Some(15752));
        assert_eq!(pcie_ceiling_mb_s(4, 0), Some(0));
        assert_eq!(pcie_ceiling_mb_s(0, 4), None);
        assert_eq!(pcie_ceiling_mb_s(99, 4), None);
    }
}
