//! Session area: status banner of a disconnected session, the session
//! actions menu and the welcome placeholder.

use domain::{Protocol, SessionId, SessionStatus};
use gpui::{AnyElement, Context, FontWeight, Window, anchored, deferred, div, prelude::*, px};

use super::{Dialog, MENU_WIDTH, RootView, credentials, menu_item, menu_separator, status_dot};
use crate::brand;
use crate::state::{ReconnectAction, SessionView};
use crate::theme;
use crate::widgets::small_button;

impl RootView {
    /// Banner shown only when a session is not connected (failure or
    /// disconnection), with the actions to recover. Connected sessions use
    /// the whole area.
    pub(super) fn render_status_banner(&self, id: SessionId, cx: &mut Context<Self>) -> Option<AnyElement> {
        let state = self.state.read(cx);
        let status = state.session(id)?.snapshot.status.clone();
        let (text, failed) = match &status {
            SessionStatus::Failed(failure) => (failure.to_string(), true),
            SessionStatus::Disconnected => ("Disconnected.".to_owned(), false),
            _ => return None,
        };
        let reconnect = state.reconnect_action(id).map(|action| match action {
            ReconnectAction::Reconnect => "Reconnect",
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
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.reconnect_session(id, cx);
                            })),
                    )
                })
                .child(
                    small_button("banner-close", "Close").on_click(cx.listener(move |this, _, _, cx| {
                        this.dialog = Some(Dialog::CloseSession(id));
                        cx.notify();
                    })),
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
                            .child(status.to_string()),
                    ),
            );

        if status.is_active() {
            items = items.child(
                menu_item("menu-disconnect", "Disconnect", false).on_click(cx.listener(
                    move |this, _, _, cx| {
                        this.session_menu = None;
                        this.disconnect_session(id, cx);
                        cx.notify();
                    },
                )),
            );
        }
        if state.reconnect_action(id).is_some() {
            items = items.child(
                menu_item("menu-reconnect", "Reconnect", false).on_click(cx.listener(
                    move |this, _, _, cx| {
                        this.session_menu = None;
                        this.reconnect_session(id, cx);
                        cx.notify();
                    },
                )),
            );
        }
        if let Some(terminal) = terminal {
            let copy = terminal.clone();
            let paste = terminal.clone();
            items = items
                .child(
                    menu_item("menu-copy", "Copy  (Ctrl+Shift+C)", false).on_click(cx.listener(
                        move |this, _, _, cx| {
                            this.session_menu = None;
                            copy.update(cx, |v, cx| v.copy_selection(cx));
                            cx.notify();
                        },
                    )),
                )
                .child(
                    menu_item("menu-paste", "Paste  (Ctrl+Shift+V)", false).on_click(cx.listener(
                        move |this, _, _, cx| {
                            this.session_menu = None;
                            paste.update(cx, |v, cx| v.paste(cx));
                            cx.notify();
                        },
                    )),
                );
            if terminal.read(cx).sftp_available() && status == SessionStatus::Connected {
                let label = if terminal.read(cx).sftp_open() {
                    "Hide files"
                } else {
                    "Files (SFTP)"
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
                menu_item("menu-file-explorer", "Open file explorer", false).on_click(cx.listener(
                    move |this, _, _, cx| {
                        this.session_menu = None;
                        this.open_file_explorer(profile.clone(), cx);
                        cx.notify();
                    },
                )),
            );
        }
        if self.keys_target(cx) == Some(id) {
            items = self.render_session_keys(items, id, menu.show_keys, cx);
        }
        let full_screen_label = if window.is_fullscreen() {
            "Exit full screen"
        } else {
            "Full screen"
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
                menu_item("menu-detach", "Send to background", false).on_click(cx.listener(
                    move |this, _, _, cx| {
                        this.session_menu = None;
                        this.detach(id, cx);
                        cx.notify();
                    },
                )),
            )
            .child(
                menu_item("menu-window", "Move to a new window", false).on_click(cx.listener(
                    move |this, _, _, cx| {
                        this.session_menu = None;
                        this.move_to_new_window(id, cx);
                        cx.notify();
                    },
                )),
            )
            .child(menu_separator())
            .child(
                menu_item("menu-close", "Close session…", true).on_click(cx.listener(
                    move |this, _, _, cx| {
                        this.session_menu = None;
                        this.dialog = Some(Dialog::CloseSession(id));
                        cx.notify();
                    },
                )),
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
                                    .child(format!("by {}", brand::COMPANY)),
                            ),
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(theme::muted())
                            .child("Select a connection and press Connect, or create a new one."),
                    )
                    .child(
                        div().text_xs().text_color(theme::muted()).child(
                            "Sessions keep running when you switch tabs or send them to the background.",
                        ),
                    ),
            )
            .into_any_element()
    }
}
