//! Session area: status banner of a disconnected session, the session
//! actions menu and the welcome placeholder.

use domain::{Protocol, SessionId, SessionKind, SessionStatus};
use gpui::{AnyElement, Context, FontWeight, Window, anchored, deferred, div, prelude::*, px};

use super::shortcuts::{CLOSE_TAB_LABEL, RECONNECT_TAB_LABEL};
use super::{MENU_WIDTH, RootView, credentials, menu_item, menu_separator, status_dot};
use crate::brand;
use crate::i18n::{failure_text, status_display, status_name, t, tf};
use crate::state::{ReconnectAction, SessionView};
use crate::terminal_view::{Shortcut, menu_label};
use crate::theme;
use crate::widgets::{small_button, tooltip};

impl RootView {
    /// Banner shown only when a session is not connected (failure or
    /// disconnection), with the actions to recover. Connected sessions use
    /// the whole area.
    pub(super) fn render_status_banner(&self, id: SessionId, cx: &mut Context<Self>) -> Option<AnyElement> {
        let state = self.state.read(cx);
        let info = state.session(id)?;
        let status = info.snapshot.status.clone();
        // A local terminal ends when its shell exits: it restarts in place.
        let local = info.snapshot.protocol == Protocol::Local;
        let (text, failed) = match &status {
            SessionStatus::Failed(failure) => (failure_text(failure), true),
            SessionStatus::Disconnected if local => (t("The shell has exited.").to_owned(), false),
            SessionStatus::Disconnected => (t("Disconnected.").to_owned(), false),
            _ => return None,
        };
        let reconnect = state.reconnect_action(id).map(|action| match action {
            ReconnectAction::Reconnect if local => t("Restart"),
            ReconnectAction::Reconnect => t("Reconnect"),
            ReconnectAction::AskCredentials(retry) => credentials::ask_label(retry.need),
        });
        Some(
            div()
                .flex()
                .flex_row()
                .flex_none()
                .items_center()
                .justify_center()
                .gap_3()
                .px_4()
                .py_2()
                .bg(if failed {
                    theme::danger_soft()
                } else {
                    theme::panel()
                })
                .border_b_1()
                .border_color(if failed { theme::danger() } else { theme::border() })
                .text_sm()
                .text_color(theme::text())
                .child(div().min_w(px(0.0)).text_center().child(text))
                .when_some(reconnect, |row, label| {
                    row.child(
                        small_button("banner-reconnect", label)
                            .debug_selector(|| "banner-reconnect".into())
                            .tooltip(tooltip(format!("{label} ({RECONNECT_TAB_LABEL})")))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.reconnect_session(id, cx);
                            })),
                    )
                })
                .child(
                    small_button("banner-close", t("Close"))
                        .debug_selector(|| "banner-close".into())
                        .tooltip(tooltip(tf("Close ({keys})", &[("keys", &CLOSE_TAB_LABEL)])))
                        .on_click(cx.listener(move |this, _, _, cx| this.request_close(id, cx))),
                )
                .into_any_element(),
        )
    }

    /// What a session that is not connected yet is doing, over its still
    /// empty view. It floats: a row of the layout would resize the session
    /// once connected. The file explorer shows it in its server pane, and a
    /// local terminal starts at once.
    pub(super) fn render_connecting(&self, id: SessionId, cx: &Context<Self>) -> Option<AnyElement> {
        let info = self.state.read(cx).session(id)?;
        let snapshot = &info.snapshot;
        let status = match &snapshot.status {
            // The engine is being prepared: it may wait for the keychain.
            SessionStatus::Created => &SessionStatus::Connecting,
            status => status,
        };
        if !status.is_active()
            || *status == SessionStatus::Connected
            || snapshot.kind == SessionKind::Files
            || snapshot.protocol == Protocol::Local
        {
            return None;
        }
        Some(
            div()
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .p_4()
                .child(
                    div()
                        .debug_selector(|| "session-connecting".into())
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap_2()
                        .max_w_full()
                        .px_4()
                        .py_2()
                        .rounded_lg()
                        .bg(theme::panel())
                        .border_1()
                        .border_color(theme::border())
                        .text_sm()
                        .text_color(theme::text())
                        .child(status_dot(status))
                        .child(div().truncate().child(info.label()))
                        .child(
                            div()
                                .flex_none()
                                .text_color(theme::muted())
                                .child(format!("{}…", status_name(status))),
                        ),
                )
                .into_any_element(),
        )
    }

    /// The actions menu of a session, with a transparent backdrop that
    /// closes it on any click outside.
    pub(super) fn render_session_menu(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let menu = self.session_menu.as_ref()?;
        let id = menu.session;
        let state = self.state.read(cx);
        let info = state.session(id)?;
        let status = info.snapshot.status.clone();
        let label = info.label();
        let terminal = match state.existing_view(id) {
            Some(SessionView::Terminal(t)) => Some(t),
            _ => None,
        };
        let explorer_profile = state
            .catalog
            .profiles
            .iter()
            .find(|p| p.id == info.snapshot.profile_id)
            .filter(|p| terminal.is_some() && p.protocol() == Protocol::Ssh)
            .cloned();

        let mut items = div()
            .id("session-menu")
            .debug_selector(|| "session-menu".into())
            .occlude()
            .flex()
            .flex_col()
            .w(px(MENU_WIDTH))
            .p_1()
            .rounded_lg()
            .bg(theme::panel())
            .border_1()
            .border_color(theme::border())
            .shadow_lg()
            .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                this.session_menu = None;
                cx.notify();
            }))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .px_2()
                    .pt_1()
                    .pb_2()
                    .mb_1()
                    .border_b_1()
                    .border_color(theme::border())
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme::text())
                            .truncate()
                            .child(label),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_2()
                            .text_xs()
                            .text_color(theme::status_color(&status))
                            .child(status_dot(&status))
                            .child(status_display(&status)),
                    ),
            );

        if status.is_active() {
            items = items.child(
                menu_item("menu-disconnect", t("Disconnect"), false).on_click(cx.listener(
                    move |this, _, _, cx| {
                        this.session_menu = None;
                        this.disconnect_session(id, cx);
                        cx.notify();
                    },
                )),
            );
        }
        let local = info.snapshot.protocol == Protocol::Local;
        if state.reconnect_action(id).is_some() {
            let label = if local { t("Restart") } else { t("Reconnect") };
            items = items.child(
                menu_item(
                    "menu-reconnect",
                    format!("{label}  ({RECONNECT_TAB_LABEL})"),
                    false,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.session_menu = None;
                    this.reconnect_session(id, cx);
                    cx.notify();
                })),
            );
        }
        if let Some(terminal) = terminal {
            let copy = terminal.clone();
            let paste = terminal.clone();
            items = items
                .child(
                    menu_item("menu-copy", menu_label(t("Copy"), Shortcut::Copy), false).on_click(
                        cx.listener(move |this, _, _, cx| {
                            this.session_menu = None;
                            copy.update(cx, |v, cx| v.copy_selection(cx));
                            cx.notify();
                        }),
                    ),
                )
                .child(
                    menu_item("menu-paste", menu_label(t("Paste"), Shortcut::Paste), false).on_click(
                        cx.listener(move |this, _, _, cx| {
                            this.session_menu = None;
                            paste.update(cx, |v, cx| v.paste(cx));
                            cx.notify();
                        }),
                    ),
                );
            if terminal.read(cx).sftp_available() && status == SessionStatus::Connected {
                let label = if terminal.read(cx).sftp_open() {
                    t("Hide files")
                } else {
                    t("Files (SFTP)")
                };
                items = items.child(menu_item("menu-files", label, false).on_click(cx.listener(
                    move |this, _, _, cx| {
                        this.session_menu = None;
                        terminal.update(cx, |v, cx| v.toggle_sftp(cx));
                        cx.notify();
                    },
                )));
            }
        }
        if let Some(profile) = explorer_profile {
            items = items.child(
                menu_item("menu-file-explorer", t("Open file explorer"), false).on_click(cx.listener(
                    move |this, _, _, cx| {
                        this.session_menu = None;
                        this.open_file_explorer(profile.clone(), cx);
                        cx.notify();
                    },
                )),
            );
        }
        if self.can_duplicate(id, cx) {
            items = items.child(
                menu_item("menu-duplicate", t("Duplicate"), false)
                    .debug_selector(|| "menu-duplicate".into())
                    .on_click(cx.listener(move |this, _, _, cx| this.duplicate_session(id, cx))),
            );
        }
        if self.keys_target(cx) == Some(id) {
            items = self.render_session_keys(items, id, menu.show_keys, cx);
        }
        let full_screen_label = if window.is_fullscreen() {
            t("Exit full screen")
        } else {
            t("Full screen")
        };
        items = items
            .child(menu_separator())
            .child(
                menu_item("menu-full-screen", full_screen_label, false).on_click(cx.listener(
                    |this, _, window, cx| {
                        this.toggle_full_screen(window, cx);
                    },
                )),
            )
            .child(
                menu_item("menu-detach", t("Send to background"), false).on_click(cx.listener(
                    move |this, _, _, cx| {
                        this.session_menu = None;
                        this.detach(id, cx);
                        cx.notify();
                    },
                )),
            )
            .child(
                menu_item("menu-window", t("Move to a new window"), false).on_click(cx.listener(
                    move |this, _, _, cx| {
                        this.session_menu = None;
                        this.move_to_new_window(id, cx);
                        cx.notify();
                    },
                )),
            )
            .child(menu_separator())
            .child(
                // Ended sessions close without a question.
                menu_item(
                    "menu-close",
                    if status.can_reconnect() {
                        tf("Close session  ({keys})", &[("keys", &CLOSE_TAB_LABEL)])
                    } else {
                        tf("Close session…  ({keys})", &[("keys", &CLOSE_TAB_LABEL)])
                    },
                    true,
                )
                .on_click(cx.listener(move |this, _, _, cx| this.request_close(id, cx))),
            );

        Some(
            deferred(
                anchored()
                    .position(menu.position)
                    .snap_to_window_with_margin(px(8.0))
                    .child(items),
            )
            .with_priority(1)
            .into_any_element(),
        )
    }

    pub(super) fn render_welcome(&self) -> AnyElement {
        div()
            .flex()
            .flex_col()
            .size_full()
            .items_center()
            .justify_center()
            .p_6()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap_3()
                    .max_w(px(460.0))
                    .px_8()
                    .py_8()
                    .rounded_lg()
                    .bg(theme::panel())
                    .border_1()
                    .border_color(theme::border())
                    .text_center()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .items_center()
                            .gap_1()
                            .child(
                                div()
                                    .text_xl()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme::text())
                                    .child(brand::PRODUCT_SHORT),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme::muted())
                                    .child(tf("by {company}", &[("company", &brand::COMPANY)])),
                            ),
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(theme::muted())
                            .child(t("Select a connection and press Connect, or create a new one.")),
                    )
                    .child(div().text_xs().text_color(theme::muted()).child(t(
                        "Sessions keep running when you switch tabs or send them to the background.",
                    ))),
            )
            .into_any_element()
    }
}
