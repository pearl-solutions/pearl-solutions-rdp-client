//! Floating notices: transfer progress, messages and the update card.

use gpui::{AnyElement, Context, SharedString, div, prelude::*, px};

use super::{RootView, dashboard::retry_label};
use crate::i18n::{t, tf};
use crate::state::{NoticeLevel, UpdatePhase};
use crate::theme;
use crate::widgets::{button, small_button};

impl RootView {
    pub(super) fn render_notices(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let update = self.render_update(cx);
        let state = self.state.read(cx);
        let transfers: Vec<_> = state.transfers.values().cloned().collect();
        let notices = state.notices.clone();
        if transfers.is_empty() && notices.is_empty() && update.is_none() {
            return None;
        }
        let mut column = div()
            .absolute()
            .bottom_3()
            .right_3()
            .w(px(380.0))
            .flex()
            .flex_col()
            .gap_1()
            .children(update);
        for transfer in transfers {
            column = column.child(
                div().text_xs().text_center().text_color(theme::muted()).child(tf(
                    "{name}: {done} / {total} bytes",
                    &[
                        ("name", &transfer.name),
                        ("done", &transfer.done),
                        (
                            "total",
                            &transfer
                                .total
                                .map(|total| total.to_string())
                                .unwrap_or_else(|| "?".into()),
                        ),
                    ],
                )),
            );
        }
        for notice in notices {
            let id = notice.id;
            let lost = notice.lost_session.and_then(|session| state.session(session));
            let retry = lost.and_then(|info| {
                let session = info.snapshot.id;
                retry_label(state, session).map(|label| (session, label))
            });
            let message = div()
                .flex_1()
                .min_w(px(0.0))
                .text_center()
                .child(notice.text)
                .when_some(lost, |message, info| {
                    message.child(div().text_xs().truncate().child(info.snapshot.title.clone()))
                });
            let (bg, edge) = match notice.level {
                NoticeLevel::Info => (theme::surface(), theme::border()),
                NoticeLevel::Error => (theme::danger_soft(), theme::danger()),
            };
            column = column.child(
                div()
                    .id(SharedString::from(format!("notice-{id}")))
                    // The remote desktop below neither gets the clicks nor
                    // shows its cursor.
                    .occlude()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .min_h(px(36.0))
                    .pl_4()
                    .pr_2()
                    .py_1()
                    .rounded_md()
                    .bg(bg)
                    .border_1()
                    .border_color(edge)
                    .text_sm()
                    .text_color(theme::text())
                    .child(message)
                    .when_some(retry, |row, (session, label)| {
                        row.child(
                            small_button(("notice-retry", id), label)
                                .debug_selector(|| "notice-retry".into())
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.reconnect_session(session, cx);
                                })),
                        )
                    })
                    .child(
                        div()
                            .id(SharedString::from(format!("notice-close-{id}")))
                            .flex()
                            .flex_none()
                            .items_center()
                            .justify_center()
                            .w(px(22.0))
                            .h(px(22.0))
                            .rounded_sm()
                            .cursor_pointer()
                            .text_color(theme::muted())
                            .hover(|s| s.bg(theme::surface_hover()).text_color(theme::text()))
                            .child("×")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.state.update(cx, |s, cx| s.dismiss_notice(id, cx));
                            })),
                    ),
            );
        }
        Some(column.into_any_element())
    }

    /// Card offering a newer version (ADR 0018).
    fn render_update(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let offer = self.state.read(cx).update.clone()?;
        let (title, detail) = match offer.phase {
            UpdatePhase::Offered => (
                tf("Version {version} is available.", &[("version", &offer.version)]),
                offer.error.clone(),
            ),
            UpdatePhase::Installing { done, total } => (
                tf("Downloading version {version}…", &[("version", &offer.version)]),
                Some(match total {
                    Some(total) if total > 0 => format!("{}%", done.saturating_mul(100) / total),
                    _ => tf("{size} MiB", &[("size", &(done / (1024 * 1024)))]),
                }),
            ),
            UpdatePhase::Installed => (
                tf("Version {version} is installed.", &[("version", &offer.version)]),
                Some(t("Restart to use it.").to_owned()),
            ),
        };
        let mut actions = div().flex().flex_row().flex_wrap().justify_center().gap_2();
        match offer.phase {
            UpdatePhase::Offered => {
                if offer.installable {
                    let window = self.window_id;
                    let label = if offer.error.is_some() {
                        t("Retry")
                    } else {
                        t("Install and restart")
                    };
                    actions = actions.child(
                        button("update-install", label, true)
                            .debug_selector(|| "update-install".into())
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.state.update(cx, |s, cx| s.install_update(window, cx));
                            })),
                    );
                }
            }
            UpdatePhase::Installing { .. } => {}
            UpdatePhase::Installed => {
                actions = actions.child(
                    button("update-restart", t("Restart now"), true)
                        .on_click(cx.listener(|this, _, _, cx| this.restart_for_update(cx))),
                );
            }
        }
        if !offer.page_url.is_empty() {
            let url = offer.page_url.clone();
            actions = actions.child(
                button("update-notes", t("Release notes"), false).on_click(move |_, _, cx| cx.open_url(&url)),
            );
        }
        if !matches!(offer.phase, UpdatePhase::Installing { .. }) {
            actions = actions.child(button("update-later", t("Later"), false).on_click(cx.listener(
                |this, _, _, cx| {
                    this.state.update(cx, |s, cx| s.dismiss_update(cx));
                },
            )));
        }
        let failed = offer.error.is_some() && offer.phase == UpdatePhase::Offered;
        Some(
            div()
                .id("update-card")
                .debug_selector(|| "update-card".into())
                .occlude()
                .flex()
                .flex_col()
                .gap_2()
                .p_3()
                .rounded_md()
                .bg(theme::surface())
                .border_1()
                .border_color(if failed { theme::danger() } else { theme::border() })
                .text_sm()
                .text_color(theme::text())
                .child(
                    div()
                        .text_center()
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .child(title),
                )
                .children(detail.map(|detail| {
                    div()
                        .text_xs()
                        .text_center()
                        .text_color(if failed { theme::danger() } else { theme::muted() })
                        .child(detail)
                }))
                .children((!offer.notes.is_empty()).then(|| whats_new(&offer.notes)))
                .child(actions)
                .into_any_element(),
        )
    }
}

/// "What's new": the notes of the versions an update brings, newest first,
/// in a bounded scrolling list. Plain text from GitHub: nothing is a link.
fn whats_new(notes: &[(String, String)]) -> AnyElement {
    let mut list = div()
        .id("update-whats-new")
        .debug_selector(|| "update-whats-new".into())
        .flex()
        .flex_col()
        .gap_0p5()
        .max_h(px(160.0))
        .overflow_y_scroll()
        .text_xs()
        .text_color(theme::muted());
    for (version, text) in notes {
        list = list.child(
            div()
                .flex_none()
                .pt_1()
                .font_weight(gpui::FontWeight::MEDIUM)
                .text_color(theme::text())
                .child(tf("Version {version}", &[("version", &version)])),
        );
        list = list.children(text.lines().map(|line| div().flex_none().child(line.to_owned())));
    }
    div()
        .flex()
        .flex_col()
        .gap_1()
        .child(
            div()
                .text_xs()
                .font_weight(gpui::FontWeight::MEDIUM)
                .child(t("What's new")),
        )
        .child(list)
        .into_any_element()
}
