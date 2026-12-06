//! The HammerPDF brand name and mark, drawn from the original geometric SVG in `docs/brand/`.
//! The pictures come from the framework's SVG source, which bounds the decode and draws nothing
//! for bytes it cannot read.

use craft::ui::contract::Show as _;
use craft::ui::display::{Picture, PictureSize};

/// The application name shown in the window title, menus, and About dialog.
pub const APP_NAME: &str = "HammerPDF";

/// The HammerPDF geometric mark SVG bytes.
pub const MARK: &[u8] = include_bytes!("../../../docs/brand/hammerpdf-mark.svg");

/// The square HammerPDF mark at `size`.
pub(crate) fn mark(ui: &mut egui::Ui, size: PictureSize) {
    let _ = Picture::svg(APP_NAME.to_string(), MARK).extent(size).show(ui);
}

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
