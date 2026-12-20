//! Interface language: the setting in the "About" dialog switches every
//! label at once and is remembered.

use domain::SessionStatus;
use gpui::{Modifiers, TestAppContext, VisualTestContext};

use super::Harness;
use crate::i18n::{self, LANGUAGES, t};
use crate::root::Dialog;

/// Puts the thread back in English even if the test fails: tests may share
/// a thread (`--test-threads=1`).
struct English;

impl Drop for English {
    fn drop(&mut self) {
        i18n::set_language(Some("en"));
    }
}

fn click(cx: &mut VisualTestContext, selector: &'static str) {
    let bounds = cx.debug_bounds(selector).expect(selector);
    cx.simulate_click(bounds.center(), Modifiers::default());
    cx.run_until_parked();
}

/// The German catalogue's text for `key`.
fn german(key: &str) -> String {
    let de = LANGUAGES.iter().find(|l| l.code == "de").expect("German");
    let (catalogue, _) = i18n::parse(de.source);
    catalogue[key].forms[0].clone()
}

#[gpui::test]
fn the_language_setting_switches_labels_at_once(cx: &mut TestAppContext) {
    let _english = English;
    let (h, cx) = Harness::new(cx, "language");
    i18n::set_language(Some("en"));
    assert_eq!(t("About"), "About");

    click(cx, "about-button");
    assert!(
        h.root
            .read_with(cx, |r, _| matches!(r.dialog, Some(Dialog::About { .. })))
    );
    click(cx, "about-language-de");
    // Remembered, applied on the UI thread, and the window still renders.
    assert_eq!(
        h.state
            .read_with(cx, |s, _| s.layout_prefs().language.clone())
            .as_deref(),
        Some("de")
    );
    assert_eq!(i18n::current_code(), "de");
    assert_eq!(t("About"), german("About"));
    assert_eq!(i18n::status_name(&SessionStatus::Connected), german("connected"));
    assert!(
        cx.debug_bounds("about-language-system").is_some(),
        "the dialog is still shown"
    );

    // "System" forgets the choice and follows the operating system.
    click(cx, "about-language-system");
    assert_eq!(
        h.state.read_with(cx, |s, _| s.layout_prefs().language.clone()),
        None
    );
    click(cx, "about-language-en");
    assert_eq!(t("About"), "About");
    h.shutdown();
}

/// The sidebar buttons, whose texts are longer in some languages, stay
/// inside the 272 px sidebar and do not overlap, in every language.
#[gpui::test]
fn sidebar_buttons_fit_in_every_language(cx: &mut TestAppContext) {
    let _english = English;
    let (h, cx) = Harness::new(cx, "language-fit");
    h.add_profile(cx, "One", "one.example.test", &[], None);
    h.reload(cx);
    cx.simulate_resize(gpui::size(gpui::px(720.0), gpui::px(480.0)));
    let rows: [&[&str]; 3] = [
        &["save-workspace"],
        &["batch-select", "new-group"],
        &["export-button", "bulk-import-button", "import-button"],
    ];
    let mut problems = Vec::new();
    for (index, language) in LANGUAGES.iter().enumerate() {
        i18n::set_language_index(index);
        cx.update(|_, cx| cx.refresh_windows());
        cx.run_until_parked();
        let code = language.code;
        for row in rows {
            let mut left = gpui::px(0.0);
            for &selector in row {
                let bounds = cx.debug_bounds(selector).expect(selector);
                if bounds.left() < left {
                    problems.push(format!("{code}: {selector} overlaps: {bounds:?}"));
                }
                if bounds.right() > gpui::px(272.0) {
                    problems.push(format!("{code}: {selector} overflows: {bounds:?}"));
                }
                left = bounds.right();
            }
        }
    }
    assert!(problems.is_empty(), "{problems:#?}");
    h.shutdown();
}
