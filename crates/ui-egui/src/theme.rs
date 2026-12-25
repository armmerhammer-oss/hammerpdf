//! The framework's Graphite theme with its PdfCraft colours filed under HammerPDF's app id, so the
//! app looks as it did while its id was `pdfcraft`.

use std::sync::{Arc, LazyLock};

use craft::theme::{AppId, ThemeDef, builtins};

/// The theme the app draws with; `None` when the framework has no Graphite theme.
pub(crate) fn hammerpdf() -> Option<Arc<ThemeDef>> {
    static THEME: LazyLock<Option<Arc<ThemeDef>>> = LazyLock::new(|| build().map(Arc::new));
    THEME.clone()
}

fn build() -> Option<ThemeDef> {
    let mut theme = builtins().iter().find(|theme| theme.id.as_str() == "craft.graphite")?.clone();
    let colours = theme.apps.iter().find(|(id, _)| id.as_str() == "pdfcraft").map(|(_, colours)| colours.clone());
    if let (Some(colours), Ok(id)) = (colours, AppId::parse(crate::APP_INFO.id)) {
        theme.apps.insert(id, colours);
    }
    Some(theme)
}

#[cfg(test)]
mod tests {
    use craft::theme::{AppId, Appearance, Contrast, Mode, builtins, resolve};

    #[test]
    fn hammerpdf_keeps_the_colours_it_had_under_the_pdfcraft_id() {
        let ours = super::hammerpdf().expect("the framework has the Graphite theme");
        let graphite = builtins().iter().find(|theme| theme.id.as_str() == "craft.graphite").unwrap();
        let (new, old) = (AppId::parse(crate::APP_INFO.id).unwrap(), AppId::parse("pdfcraft").unwrap());
        for mode in [Mode::Light, Mode::Dark] {
            for contrast in [Contrast::Standard, Contrast::High] {
                let look = Appearance { mode, contrast, size: Default::default(), text_size: Default::default(), reduced_motion: false };
                let before = resolve(graphite, look, Some(&old)).tokens;
                assert_eq!(resolve(&ours, look, Some(&new)).tokens, before, "{mode:?} {contrast:?}");
                assert_ne!(resolve(graphite, look, None).tokens, before, "the app has colours of its own in {mode:?} {contrast:?}");
            }
        }
    }
}
