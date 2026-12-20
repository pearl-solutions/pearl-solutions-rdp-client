//! Overview of all open sessions, including detached and inactive views.
//! Only profile names and typed error categories are shown here. Terminal
//! titles and raw server messages never enter the dashboard or loss notices.

use domain::{Protocol, SessionId, SessionStatus};
use gpui::{AnyElement, Context, FontWeight, SharedString, div, prelude::*, px};

use super::{Dialog, RootView, actions_row, credentials, plain_modal, status_dot};
use crate::i18n::{failure_title, status_name, t, tf};
use crate::state::{AppState, ReconnectAction, SessionInfo};
use crate::theme;
use crate::widgets::{button, chip, small_button, tooltip};

/// Omit the action while the credential check is pending. Recheck at click
/// time through the same flow as the session menu (ADR 0008).
pub(super) fn retry_label(state: &AppState, id: SessionId) -> Option<&'static str> {
    match state.reconnect_action(id)? {
        ReconnectAction::AskCredentials(retry) => Some(credentials::ask_label(retry.need)),
        ReconnectAction::Reconnect if state.session(id)?.snapshot.protocol == Protocol::Local => {
            Some(t("Restart"))
        }
        ReconnectAction::Reconnect => Some(t("Reconnect")),
    }
}

fn status_text(status: &SessionStatus, connection_lost: bool, bell_pending: bool) -> &'static str {
    match status {
        SessionStatus::Failed(failure) => failure_title(failure.kind),
        SessionStatus::Disconnected if connection_lost => t("Connection ended"),
        SessionStatus::Connected if bell_pending => t("Connected · Bell"),
        status => status_name(status),
    }
}

impl RootView {
    pub(crate) fn open_dashboard(&mut self, cx: &mut Context<Self>) {
        self.dialog = Some(Dialog::Dashboard {
            attention_only: false,
        });
        cx.notify();
    }

    pub(super) fn render_dashboard(&self, cx: &mut Context<Self>) -> AnyElement {
        let attention_only = matches!(self.dialog, Some(Dialog::Dashboard { attention_only: true }));
        let state = self.state.read(cx);
        let all = state.sessions.len();
        let attention = state
            .sessions
            .iter()
            .filter(|info| info.needs_attention())
            .count();
        let connected = state
            .sessions
            .iter()
            .filter(|info| info.snapshot.status == SessionStatus::Connected)
            .count();
        let mut filters = div().flex().items_center().gap_2();
        for (id, label, filter) in [
            ("dashboard-all", tf("All ({count})", &[("count", &all)]), false),
            (
                "dashboard-attention",
                tf("Needs attention ({count})", &[("count", &attention)]),
                true,
            ),
        ] {
            filters = filters.child(
                chip(id, label, attention_only == filter)
                    .debug_selector(move || id.into())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.dialog = Some(Dialog::Dashboard {
                            attention_only: filter,
                        });
                        cx.notify();
                    })),
            );
        }
        filters = filters.child(
            div()
                .flex_1()
                .text_right()
                .text_xs()
                .text_color(theme::muted())
                .child(tf("{count} connected", &[("count", &connected)])),
        );
        let mut rows = div()
            .id(if attention_only {
                "attention-sessions"
            } else {
                "all-sessions"
            })
            .flex()
            .flex_col()
            .max_h(px(240.0))
            .overflow_y_scroll();
        if all == 0 || (attention_only && attention == 0) {
            rows = rows.child(
                div()
                    .debug_selector(|| "dashboard-empty".into())
                    .py_5()
                    .text_center()
                    .text_sm()
                    .text_color(theme::muted())
                    .child(if all == 0 {
                        t("No open sessions.")
                    } else {
                        t("No sessions need attention.")
                    }),
            );
        }
        for info in &state.sessions {
            if !attention_only || info.needs_attention() {
                rows = rows.child(self.dashboard_row(info, cx));
            }
        }
        let body = div()
            .debug_selector(|| "session-dashboard".into())
            .flex()
            .flex_col()
            .gap_2()
            .child(filters)
            .child(rows)
            .child(
                actions_row().child(
                    button("dashboard-close", t("Close"), false)
                        .debug_selector(|| "dashboard-close".into())
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.dialog = None;
                            cx.notify();
                        })),
                ),
            );
        plain_modal(t("Sessions"), body.into_any_element())
    }

    fn dashboard_row(&self, info: &SessionInfo, cx: &Context<Self>) -> gpui::Div {
        let state = self.state.read(cx);
        let snapshot = &info.snapshot;
        let id = snapshot.id;
        let (location, view_label) = match state.workspace.window_of(id) {
            Some(window) if window != self.window_id => (t("Other window"), t("Move here")),
            Some(_) if state.active_session(self.window_id) == Some(id) => (t("Current tab"), t("View")),
            Some(_) => (t("This window"), t("View")),
            None => (t("Background"), t("View")),
        };
        let status = status_text(&snapshot.status, info.connection_lost, info.bell_pending);
        let details = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w(px(0.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .min_w(px(0.0))
                            .truncate()
                            .child(snapshot.title.clone()),
                    )
                    .child(
                        div()
                            .flex_none()
                            .text_xs()
                            .text_color(theme::muted())
                            .child(location),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .text_xs()
                    .child(div().text_color(theme::muted()).child(info.protocol_label()))
                    .child(status_dot(&snapshot.status))
                    .child(
                        div()
                            .min_w(px(0.0))
                            .truncate()
                            .text_color(if info.needs_attention() {
                                theme::warning()
                            } else {
                                theme::muted()
                            })
                            .child(status),
                    ),
            );
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap_2()
            .py_2()
            .border_b_1()
            .border_color(theme::border())
            .child(details)
            .when_some(retry_label(state, id), |row, label| {
                row.child(
                    small_button(SharedString::from(format!("dashboard-retry-{id}")), label)
                        .debug_selector(|| "dashboard-retry".into())
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.dialog = None;
                            this.reconnect_session(id, cx);
                            cx.notify();
                        })),
                )
            })
            .child(
                small_button(SharedString::from(format!("dashboard-view-{id}")), view_label)
                    .debug_selector(|| "dashboard-view".into())
                    .tooltip(tooltip(format!("{} · {status}", snapshot.title)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if this.state.read(cx).session(id).is_some() {
                            this.dialog = None;
                            this.activate(id, cx);
                        }
                    })),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use domain::{FailureKind, SessionFailure};

    #[test]
    fn status_only_shows_the_failure_category() {
        let failed = SessionStatus::Failed(SessionFailure::new(FailureKind::Network, "remote details"));
        assert_eq!(status_text(&failed, true, true), "Network error");
        assert_eq!(
            status_text(&SessionStatus::Connected, false, true),
            "Connected · Bell"
        );
        assert_eq!(
            status_text(&SessionStatus::Disconnected, false, false),
            "disconnected"
        );
    }
}
