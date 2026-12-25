//! The HammerPDF brand name and mark, the original geometric SVG in `docs/brand/`.

/// The application name shown in the window title, menus, and About dialog.
pub const APP_NAME: &str = "HammerPDF";

/// The name the shared catalogs write: they are PdfCraft's, and their English is the lookup key.
const CATALOG_NAME: &str = "PdfCraft";

/// A catalog text about this app with its own name in it. The text is translated first, under the
/// name the catalogs know, so renaming the app loses no translation.
pub(crate) fn named(translated: &str) -> String {
    translated.replace(CATALOG_NAME, APP_NAME)
}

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
