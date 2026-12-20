//! "About" dialog: the version and where this build comes from, and the
//! interface language setting.
//!
//! The executable path is shown (several copies may be installed side by
//! side) but left out of the copied details: it can contain the user name,
//! and the details are meant to be pasted in a bug report.

use std::path::PathBuf;

use gpui::{AnyElement, ClipboardItem, Context, FontWeight, div, prelude::*, px};

use super::{Dialog, RootView, actions_row, plain_modal};
use crate::brand;
use crate::i18n::{LANGUAGES, t};
use crate::theme;
use crate::widgets::{button, chip};

/// Width of the label and value columns. Fixed, because GPUI measures
/// wrapped text wrongly in a column whose width depends on the window.
const LABEL_WIDTH: f32 = 112.0;
const VALUE_WIDTH: f32 = 364.0;

/// Description of the running build, filled in by the application binary.
/// Empty values are unknown and not shown.
#[derive(Debug, Clone, Default)]
pub struct BuildInfo {
    /// Version (`1.2.3`).
    pub version: &'static str,
    /// Abbreviated commit the build was made from.
    pub commit: &'static str,
    /// Date of that commit.
    pub commit_date: &'static str,
    /// The sources had uncommitted changes.
    pub modified: bool,
    /// When the build was made (UTC).
    pub built_at: &'static str,
    /// Cargo profile (`release`, `debug`).
    pub profile: &'static str,
    /// Target triple.
    pub target: &'static str,
    /// Version of the Rust compiler.
    pub rustc: &'static str,
    /// Version of the linked FreeRDP library, if RDP is built in.
    pub freerdp: Option<String>,
    /// Running executable.
    pub executable: Option<PathBuf>,
}

impl BuildInfo {
    /// Label and value of each known detail, without the executable.
    fn details(&self) -> Vec<(&'static str, String)> {
        let mut commit = self.commit.to_owned();
        if !commit.is_empty() {
            if !self.commit_date.is_empty() {
                commit.push_str(&format!(" ({})", self.commit_date));
            }
            if self.modified {
                commit.push_str(t(" + uncommitted changes"));
            }
        }
        [
            (t("Version"), self.version.to_owned()),
            (t("Commit"), commit),
            (t("Built"), self.built_at.to_owned()),
            (t("Profile"), self.profile.to_owned()),
            (t("Platform"), self.target.to_owned()),
            (
                "FreeRDP",
                self.freerdp
                    .clone()
                    .unwrap_or_else(|| t("not included").to_owned()),
            ),
            ("Rust", self.rustc.to_owned()),
        ]
        .into_iter()
        .filter(|(_, value)| !value.is_empty())
        .collect()
    }

    /// Details as text, for a bug report.
    pub(crate) fn report(&self) -> String {
        let mut text = brand::PRODUCT.to_owned();
        for (label, value) in self.details() {
            text.push_str(&format!("\n{label}: {value}"));
        }
        text
    }
}

impl RootView {
    /// Opens the dialog, unless another one is open: its sidebar button can
    /// be clicked behind a dialog, which must not lose what was typed.
    pub(crate) fn open_about(&mut self, cx: &mut Context<Self>) {
        if self.dialog.is_some() {
            return;
        }
        self.dialog = Some(Dialog::About { copied: false });
        cx.notify();
    }

    pub(crate) fn copy_build_details(&mut self, cx: &mut Context<Self>) {
        let report = self.state.read(cx).build.report();
        cx.write_to_clipboard(ClipboardItem::new_string(report));
        if let Some(Dialog::About { copied }) = &mut self.dialog {
            *copied = true;
        }
        cx.notify();
    }

    pub(super) fn render_about(&self, copied: bool, cx: &mut Context<Self>) -> AnyElement {
        let state = self.state.read(cx);
        let build = &state.build;
        let checking = state.checking_updates;
        let language = state.layout_prefs().language.clone();
        let mut rows = build.details();
        if let Some(path) = &build.executable {
            rows.push((t("Location"), path.display().to_string()));
        }
        // Bounded so that the dialog fits in the smallest window (480 px)
        // even with a long path: the details scroll, the buttons stay.
        let mut list = div()
            .id("about-details")
            .flex()
            .flex_col()
            .gap_1()
            .max_h(px(184.0))
            .overflow_y_scroll();
        for (label, value) in rows {
            list = list.child(
                div()
                    .flex()
                    .flex_none()
                    .flex_row()
                    .gap_3()
                    .text_sm()
                    .child(
                        div()
                            .flex_none()
                            .w(px(LABEL_WIDTH))
                            .text_color(theme::muted())
                            .child(label),
                    )
                    .child(div().flex_none().w(px(VALUE_WIDTH)).child(value)),
            );
        }
        let body = div()
            .flex()
            .flex_col()
            .gap_4()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap_2()
                    .child(brand::logo(48.0))
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(brand::PRODUCT),
                    ),
            )
            .child(list)
            .child(self.render_language_choice(language.as_deref(), cx))
            .child(
                actions_row()
                    .child(
                        button(
                            "about-copy",
                            if copied { t("Copied") } else { t("Copy details") },
                            true,
                        )
                        .debug_selector(|| "about-copy".into())
                        .on_click(cx.listener(|this, _, _, cx| this.copy_build_details(cx))),
                    )
                    .child(
                        button(
                            "about-updates",
                            if checking {
                                t("Checking…")
                            } else {
                                t("Check for updates")
                            },
                            false,
                        )
                        .debug_selector(|| "about-updates".into())
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.state.update(cx, |s, cx| s.check_for_updates(cx));
                        })),
                    )
                    .child(
                        button("about-close", t("Close"), false)
                            .debug_selector(|| "about-close".into())
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.dialog = None;
                                cx.notify();
                            })),
                    ),
            );
        plain_modal(t("About"), body.into_any_element())
    }

    /// "Language" row: System (follow the operating system), then each
    /// language named in itself. Applied at once.
    fn render_language_choice(&self, current: Option<&str>, cx: &mut Context<Self>) -> AnyElement {
        let current = current
            .and_then(crate::i18n::resolve_locale)
            .map(|i| LANGUAGES[i].code);
        let choices = std::iter::once((None, t("System")))
            .chain(LANGUAGES.iter().map(|l| (Some(l.code), l.native_name)));
        let mut row = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .items_center()
            .gap_1()
            .w(px(VALUE_WIDTH));
        for (index, (code, name)) in choices.enumerate() {
            row = row.child(
                chip(("about-language", index), name, current == code)
                    .debug_selector(move || format!("about-language-{}", code.unwrap_or("system")))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.state.update(cx, |s, cx| s.set_language(code, cx));
                    })),
            );
        }
        div()
            .flex()
            .flex_row()
            .items_center()
            .gap_3()
            .text_sm()
            .child(
                div()
                    .flex_none()
                    .w(px(LABEL_WIDTH))
                    .text_color(theme::muted())
                    .child(t("Language")),
            )
            .child(row)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build() -> BuildInfo {
        BuildInfo {
            version: "1.2.3",
            commit: "0123456789ab",
            commit_date: "2026-01-02",
            modified: false,
            built_at: "2026-01-03 04:05 UTC",
            profile: "release",
            target: "x86_64-test",
            rustc: "1.90.0",
            freerdp: Some("3.1.0".to_owned()),
            executable: Some(PathBuf::from("/home/someone/app")),
        }
    }

    #[test]
    fn report_lists_the_build_without_the_executable_path() {
        let report = build().report();
        assert_eq!(
            report,
            "Pearl Solutions Remote Client\nVersion: 1.2.3\nCommit: 0123456789ab (2026-01-02)\n\
             Built: 2026-01-03 04:05 UTC\nProfile: release\nPlatform: x86_64-test\nFreeRDP: 3.1.0\nRust: 1.90.0"
        );
        assert!(!report.contains("someone"));
    }

    #[test]
    fn uncommitted_changes_are_reported_and_unknown_values_skipped() {
        let modified = BuildInfo {
            modified: true,
            ..build()
        };
        assert!(
            modified
                .report()
                .contains("Commit: 0123456789ab (2026-01-02) + uncommitted changes")
        );
        // Built outside a git checkout, without RDP.
        let unknown = BuildInfo {
            commit: "",
            commit_date: "",
            modified: true,
            freerdp: None,
            ..build()
        };
        assert!(!unknown.report().contains("Commit"));
        assert!(!unknown.report().contains("uncommitted"));
        assert!(unknown.report().contains("FreeRDP: not included"));
    }
}
