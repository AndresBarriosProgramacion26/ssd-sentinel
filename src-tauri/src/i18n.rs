//! Tiny bilingual helpers shared by the Rust core so user-visible text follows the UI language.

/// Returns the English text when `en` is true, otherwise the Turkish text.
#[inline]
pub fn pick<'a>(en: bool, tr: &'a str, en_str: &'a str) -> &'a str {
    if en {
        en_str
    } else {
        tr
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pick_selects_turkish_or_english_without_allocation() {
        assert_eq!(
            pick(false, "Tarama tamamlandı", "Scan finished"),
            "Tarama tamamlandı"
        );
        assert_eq!(
            pick(true, "Tarama tamamlandı", "Scan finished"),
            "Scan finished"
        );
        assert_eq!(pick(false, "", "fallback"), "");
        assert_eq!(pick(true, "tr", ""), "");
    }
}
