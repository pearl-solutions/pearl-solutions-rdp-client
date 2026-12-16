//! Floating notices: transfer progress, messages and the update card.

use gpui::{AnyElement, Context, SharedString, div, prelude::*, px};

use super::RootView;
use crate::state::{NoticeLevel, UpdatePhase};
use crate::theme;
use crate::widgets::button;

impl RootView {
    pub(super) fn render_notices(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let state = self.state.read(cx);
        let transfers: Vec<_> = state.transfers.values().cloned().collect();
        let notices = state.notices.clone();
        let update = self.render_update(cx);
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
                div()
                    .text_xs()
                    .text_center()
                    .text_color(theme::muted())
                    .child(format!(
                        "{}: {} / {} bytes",
                        transfer.name,
                        transfer.done,
                        transfer
                            .total
                            .map(|t| t.to_string())
                            .unwrap_or_else(|| "?".into())
                    )),
            );
        }
        for notice in notices {
            let id = notice.id;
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
                    .child(div().flex_1().min_w(px(0.0)).text_center().child(notice.text))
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
                format!("Version {} is available.", offer.version),
                offer.error.clone(),
            ),
            UpdatePhase::Installing { done, total } => (
                format!("Downloading version {}…", offer.version),
                Some(match total {
                    Some(total) if total > 0 => format!("{}%", done.saturating_mul(100) / total),
                    _ => format!("{} MiB", done / (1024 * 1024)),
                }),
            ),
            UpdatePhase::Installed => (
                format!("Version {} is installed.", offer.version),
                Some("Restart to use it.".to_owned()),
            ),
        };
        let mut actions = div().flex().flex_row().flex_wrap().justify_center().gap_2();
        match offer.phase {
            UpdatePhase::Offered => {
                if offer.installable {
                    let window = self.window_id;
                    let label = if offer.error.is_some() {
                        "Retry"
                    } else {
                        "Install and restart"
                    };
                    actions = actions.child(button("update-install", label, true).on_click(cx.listener(
                        move |this, _, _, cx| {
                            this.state.update(cx, |s, cx| s.install_update(window, cx));
                        },
                    )));
                }
            }
            UpdatePhase::Installing { .. } => {}
            UpdatePhase::Installed => {
                actions = actions.child(
                    button("update-restart", "Restart now", true)
                        .on_click(cx.listener(|this, _, _, cx| this.restart_for_update(cx))),
                );
            }
        }
        if !offer.page_url.is_empty() {
            let url = offer.page_url.clone();
            actions = actions.child(
                button("update-notes", "Release notes", false).on_click(move |_, _, cx| cx.open_url(&url)),
            );
        }
        if !matches!(offer.phase, UpdatePhase::Installing { .. }) {
            actions = actions.child(button("update-later", "Later", false).on_click(cx.listener(
                |this, _, _, cx| {
                    this.state.update(cx, |s, cx| s.dismiss_update(cx));
                },
            )));
        }
        let failed = offer.error.is_some() && offer.phase == UpdatePhase::Offered;
        Some(
            div()
                .id("update-card")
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
                .child(actions)
                .into_any_element(),
        )
    }
}
