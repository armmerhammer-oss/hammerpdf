//! Whose app this is: the home screen names HammerPDF alone, and the About dialog shows the credits
//! of the project it comes from.

use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use pdfcraft_ui_egui::PdfCraftApp;

fn harness(setup: impl FnOnce(&mut PdfCraftApp) + 'static) -> Harness<'static, PdfCraftApp> {
    let mut h = Harness::builder().with_size(egui::vec2(1400.0, 900.0)).build_eframe(move |cc| {
        crate::support::install_runtime(&cc.egui_ctx);
        {
            let mut app = crate::control::new_app();
            app.set_option(&egui::Context::default(), "language", "en").unwrap();
            setup(&mut app);
            app
        }
    });
    h.run_steps(4);
    h
}

/// The catalogs are the upstream project's, and the build writes this app's name into them: a
/// translation must neither be lost nor bring the old name back.
#[test]
fn home_names_hammerpdf_and_not_the_upstream_project() {
    for (language, welcome) in [("en", "Welcome to HammerPDF"), ("th", "ยินดีต้อนรับสู่ HammerPDF")] {
        if language != "en" && !pdfcraft_ui_egui::i18n::catalogs_embedded() {
            continue;
        }
        let h = harness(move |app| app.set_option(&egui::Context::default(), "language", language).unwrap());
        h.get_by_label_contains(welcome);
        for upstream in ["PdfCraft", "ArtCraft"] {
            assert_eq!(h.query_all_by_label_contains(upstream).count(), 0, "{upstream} on Home in {language}");
        }
    }
}

/// The upstream chat is a link in the Help menu, not a button beside this app's own, and
/// Preferences speaks of this app.
#[test]
fn the_title_bar_and_preferences_name_hammerpdf() {
    for (language, reopen) in
        [("en", "Reopen the files that were open when HammerPDF last closed"), ("th", "เปิดไฟล์ที่เปิดค้างไว้ตอนปิด HammerPDF ครั้งล่าสุดอีกครั้ง")]
    {
        if language != "en" && !pdfcraft_ui_egui::i18n::catalogs_embedded() {
            continue;
        }
        let mut h = harness(move |app| app.set_option(&egui::Context::default(), "language", language).unwrap());
        assert_eq!(h.query_all_by_label_contains("Discord").count(), 0, "in {language}");
        h.state_mut().set_option(&egui::Context::default(), "dialog", "preferences").unwrap();
        h.run_steps(4);
        assert!(h.query_all_by_label_contains(reopen).count() >= 1, "in {language}");
        assert_eq!(h.query_all_by_label_contains("PdfCraft").count(), 0, "in {language}");
    }
}

/// Runs frames until the node labelled `label` exists and has stopped moving, then returns it. A table row is named by
/// its first cell, so a name may be the row's and its cell's: the first (outer) node is the one returned.
///
/// The About dialog is a modal centred on its own size, and switching tabs changes that size, so
/// for a few frames afterwards the modal grows and recentres and every control in it moves. A
/// fixed number of frames is a guess at how long that takes: it was too few after the 0.5.0
/// contributors refresh (78 names instead of 5) on some machines, the click on Table landed where
/// the button had been, and the table never opened (#671).
fn settled<'a>(h: &'a mut Harness<'static, PdfCraftApp>, label: &'a str) -> egui_kittest::Node<'a> {
    let mut last = None;
    for _ in 0..60 {
        h.run_steps(1);
        let now = h.query_all_by_label(label).next().map(|n| n.rect());
        if now.is_some() && now == last {
            return h.query_all_by_label(label).next().expect("the node was just found");
        }
        last = now;
    }
    panic!("{label:?} never appeared or never stopped moving");
}

#[test]
fn about_dialog_has_contributors_and_models_tabs() {
    let mut h = harness(|app| app.set_option(&egui::Context::default(), "dialog", "about").unwrap());
    settled(&mut h, "Contributors").click();
    // The owner is always in the compiled-in credits (contributors/contributors.json), shown by username.
    settled(&mut h, "@echelon");
    settled(&mut h, "Table").click();
    settled(&mut h, "PRs");
    settled(&mut h, "Display name").click();
    settled(&mut h, "Brandon Thomas");
    settled(&mut h, "Models").click();
    h.run_steps(4);
    assert!(h.query_all_by_label("Anthropic").count() >= 1);
}
