//! The HammerPDF brand name and mark, the original geometric SVG in `docs/brand/`.

/// The application name shown in the window title, menus, and About dialog. `build.rs` writes the
/// same name into the embedded translations.
pub const APP_NAME: &str = "HammerPDF";

/// The HammerPDF geometric mark SVG bytes.
pub const MARK: &[u8] = include_bytes!("../../../docs/brand/hammerpdf-mark.svg");

#[cfg(test)]
mod tests {
    use super::{APP_NAME, MARK};
    use crate::i18n::default_language_for_locale;

    #[test]
    fn test_hammerpdf_brand_assets_and_default_locale() {
        assert_eq!(APP_NAME, "HammerPDF");
        assert!(std::str::from_utf8(MARK).is_ok_and(|svg| svg.contains("<svg")));
        assert_eq!(default_language_for_locale("th-TH"), "th");
        assert_eq!(default_language_for_locale("TH"), "th");
        assert_eq!(default_language_for_locale("en-US"), "en");
    }
}
