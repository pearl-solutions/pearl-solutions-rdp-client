//! Tab bar of a window: session tabs (drag and drop to reorder) and the
//! sidebar and full-screen toggles.

use domain::{SessionId, SessionKind};
use gpui::{
    AnyElement, App, AppContext, Context, FontWeight, MouseButton, MouseDownEvent, SharedString, Window,
    anchored, deferred, div, prelude::*, px,
};

use super::shortcuts::CLOSE_TAB_LABEL;
use super::{DraggedTab, MENU_WIDTH, RootView, menu_item, menu_item_disabled, menu_separator, status_dot};
use crate::i18n::{status_display, t, tf};
use crate::theme;
use crate::widgets::tooltip;

impl RootView {
    pub(super) fn render_tabs(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let state = self.state.read(cx);
        let tabs = state
            .workspace
            .window(self.window_id)
            .cloned()
            .unwrap_or_default();
        let sidebar_open = self.sidebar_open;
        let full_screen = window.is_fullscreen();
        let toggle = div()
            .flex()
            .flex_row()
            .flex_none()
            .items_center()
            .justify_center()
            .gap_1()
            .px(px(5.0))
            .h_full()
            .border_r_1()
            .border_color(theme::border())
            .child(
                tab_icon("sidebar-toggle", if sidebar_open { "«" } else { "»" })
                    .w(px(26.0))
                    .h(px(26.0))
                    .tooltip(tooltip(if sidebar_open {
                        t("Hide the connections (Ctrl+Alt+B)")
                    } else {
                        t("Show the connections (Ctrl+Alt+B)")
                    }))
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_sidebar(cx))),
            )
            .child(
                tab_icon("full-screen-toggle", "⛶")
                    .w(px(26.0))
                    .h(px(26.0))
                    .when(full_screen, |s| s.text_color(theme::accent()))
                    .tooltip(tooltip(if full_screen {
                        t("Exit full screen (F11 or Ctrl+Alt+Enter)")
                    } else {
                        t("Full screen (F11 or Ctrl+Alt+Enter)")
                    }))
                    .on_click(cx.listener(|this, _, window, cx| this.toggle_full_screen(window, cx))),
            );
        let mut bar = div()
            .id("tab-bar")
            .flex()
            .flex_row()
            .flex_1()
            .h_full()
            .overflow_x_scroll();
        for (index, id) in tabs.tabs.iter().copied().enumerate() {
            let Some(info) = state.session(id) else {
                continue;
            };
            let active = tabs.active == Some(id);
            let dragged = DraggedTab {
                session: id,
                label: info.label(),
                status: info.snapshot.status.clone(),
            };
            bar = bar.child(
                div()
                    .id(SharedString::from(format!("tab-{id}")))
                    .debug_selector(move || format!("tab-{index}"))
                    .on_drag(dragged, |dragged: &DraggedTab, _, _, cx: &mut App| {
                        cx.new(|_| dragged.clone())
                    })
                    .drag_over::<DraggedTab>(move |s, dragged: &DraggedTab, _, _| {
                        if dragged.session == id {
                            s
                        } else {
                            s.bg(theme::accent_soft())
                        }
                    })
                    .on_drop(cx.listener(move |this, dragged: &DraggedTab, _, cx| {
                        this.place_tab(dragged.session, index, cx);
                    }))
                    .flex()
                    .flex_row()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .gap_2()
                    .h_full()
                    .pl_3()
                    .pr_1()
                    .min_w(px(120.0))
                    .max_w(px(260.0))
                    .bg(if active {
                        theme::background()
                    } else {
                        theme::panel()
                    })
                    .when(active, |s| s.border_b_2().border_color(theme::accent()))
                    .when(!active, |s| s.border_b_2().border_color(theme::panel()))
                    .hover(|s| s.bg(theme::background()))
                    .cursor_pointer()
                    .tooltip(tooltip(status_display(&info.snapshot.status)))
                    .on_click(cx.listener(move |this, _, _, cx| this.activate(id, cx)))
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                            this.open_session_menu(id, event.position, cx);
                        }),
                    )
                    .on_mouse_down(
                        MouseButton::Middle,
                        cx.listener(move |this, _: &MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            this.request_close(id, cx);
                        }),
                    )
                    .child(status_dot(&info.snapshot.status))
                    .when(info.bell_pending, |tab| tab.child(bell_badge("tab-bell")))
                    .when(info.snapshot.kind == SessionKind::Files, |tab| {
                        tab.child(
                            div()
                                .flex_none()
                                .px_1()
                                .rounded_sm()
                                .border_1()
                                .border_color(theme::border())
                                .text_xs()
                                .text_color(theme::muted())
                                .child(t("Files")),
                        )
                    })
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .text_sm()
                            .text_color(if active { theme::text() } else { theme::muted() })
                            .truncate()
                            .child(info.label()),
                    )
                    .child(
                        tab_icon(SharedString::from(format!("tab-menu-{id}")), "⋯")
                            .tooltip(tooltip(t("Session actions")))
                            .on_click(cx.listener(move |this, event: &gpui::ClickEvent, _, cx| {
                                cx.stop_propagation();
                                this.open_session_menu(id, event.position(), cx);
                            })),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("tab-close-{id}")))
                            .flex()
                            .flex_none()
                            .items_center()
                            .justify_center()
                            .w(px(20.0))
                            .h(px(20.0))
                            .rounded_sm()
                            .text_color(theme::muted())
                            .hover(|s| s.bg(theme::surface_hover()).text_color(theme::text()))
                            .tooltip(tooltip(tf(
                                "Close ({keys} or middle click)",
                                &[("keys", &CLOSE_TAB_LABEL)],
                            )))
                            .child("×")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.request_close(id, cx);
                            })),
                    ),
            );
        }
        // Like Windows Terminal: a new local terminal after the last tab,
        // and the other shells in the menu next to it (or on right click).
        bar = bar.child(
            div()
                .flex()
                .flex_row()
                .flex_none()
                .items_center()
                .h_full()
                .px_1()
                .child(
                    tab_icon("new-local-terminal", "+")
                        .debug_selector(|| "new-local-terminal".into())
                        .w(px(26.0))
                        .h(px(26.0))
                        .tooltip(tooltip(t(
                            "New local terminal (Ctrl+Alt+T); right click to pick the shell",
                        )))
                        .on_click(cx.listener(|this, _, _, cx| this.open_local_terminal(cx)))
                        .on_mouse_down(
                            MouseButton::Right,
                            cx.listener(|this, event: &MouseDownEvent, _, cx| {
                                this.open_shell_menu(event.position, cx);
                            }),
                        ),
                )
                .child(
                    tab_icon("new-local-terminal-menu", "▾")
                        .debug_selector(|| "new-local-terminal-menu".into())
                        .w(px(16.0))
                        .h(px(26.0))
                        .tooltip(tooltip(t("Pick the shell")))
                        .on_click(cx.listener(|this, event: &gpui::ClickEvent, _, cx| {
                            this.open_shell_menu(event.position(), cx);
                        })),
                ),
        );
        // Dropping a tab after the last one moves it to the end.
        bar = bar.child(
            div()
                .id("tab-bar-end")
                .flex_1()
                .min_w(px(24.0))
                .h_full()
                .drag_over::<DraggedTab>(|s, _, _, _| s.bg(theme::accent_soft()))
                .on_drop(cx.listener(|this, dragged: &DraggedTab, _, cx| {
                    this.place_tab(dragged.session, usize::MAX, cx);
                })),
        );
        div()
            .flex()
            .flex_row()
            .flex_none()
            .h(px(36.0))
            .bg(theme::panel())
            .border_b_1()
            .border_color(theme::border())
            .child(toggle)
            .child(bar)
            .children(self.render_keys_button(cx))
            .into_any_element()
    }

    /// Menu of the "+" button: the default shell, then the shells found on
    /// this computer (detected once, off the UI thread).
    pub(super) fn render_shell_menu(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let position = self.shell_menu?;
        let shells = self.state.read(cx).local_shells.clone();
        let mut items = div()
            .id("shell-menu")
            .debug_selector(|| "shell-menu".into())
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
                this.shell_menu = None;
                cx.notify();
            }))
            .child(
                div()
                    .px_2()
                    .pt_1()
                    .pb_1()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::muted())
                    .child(t("New local terminal")),
            )
            .child(
                menu_item("shell-default", t("Default shell"), false)
                    .debug_selector(|| "shell-default".into())
                    .on_click(cx.listener(|this, _, _, cx| this.open_local_terminal(cx))),
            )
            .child(menu_separator());
        items = match shells {
            None => items.child(menu_item_disabled("shell-detecting", t("Detecting shells…"))),
            Some(shells) if shells.is_empty() => {
                items.child(menu_item_disabled("shell-none", t("No other shell found")))
            }
            Some(shells) => shells
                .into_iter()
                .enumerate()
                .fold(items, |items, (index, found)| {
                    let shell = found.shell;
                    items.child(
                        menu_item(("shell-item", index), found.label, false)
                            .debug_selector(move || format!("shell-item-{index}"))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.open_local_shell(shell.clone(), cx);
                            })),
                    )
                }),
        };
        Some(
            deferred(
                anchored()
                    .position(position)
                    .snap_to_window_with_margin(px(8.0))
                    .child(items),
            )
            .with_priority(1)
            .into_any_element(),
        )
    }

    /// Moves a dragged tab to `index` in this window's tab bar (see
    /// [`application::Workspace::place_tab`]). Only the view moves.
    pub(crate) fn place_tab(&mut self, session: SessionId, index: usize, cx: &mut Context<Self>) {
        let window_id = self.window_id;
        self.state.update(cx, |s, cx| {
            if s.workspace.place_tab(window_id, session, index) {
                cx.notify();
            }
        });
        cx.notify();
    }
}

/// One visual alert per background terminal, shared by tabs and sidebar rows.
pub(super) fn bell_badge(selector: &'static str) -> gpui::Div {
    div()
        .debug_selector(move || selector.into())
        .flex_none()
        .rounded_sm()
        .px_1()
        .text_xs()
        .bg(theme::accent_soft())
        .text_color(theme::accent())
        .child(t("Bell"))
}

/// Small square button of a tab.
fn tab_icon(id: impl Into<gpui::ElementId>, glyph: &'static str) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id.into())
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .w(px(20.0))
        .h(px(20.0))
        .rounded_sm()
        .text_color(theme::muted())
        .hover(|s| s.bg(theme::surface_hover()).text_color(theme::text()))
        .child(glyph)
}
