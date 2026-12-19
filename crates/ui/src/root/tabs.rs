//! Tab bar of a window: session tabs (drag and drop to reorder) and the
//! sidebar and full-screen toggles.

use domain::{SessionId, SessionKind};
use gpui::{
    AnyElement, App, AppContext, Context, MouseButton, MouseDownEvent, SharedString, Window, div, prelude::*,
    px,
};

use super::{Dialog, DraggedTab, RootView, status_dot};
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
                        "Hide the connections (Ctrl+Alt+B)"
                    } else {
                        "Show the connections (Ctrl+Alt+B)"
                    }))
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_sidebar(cx))),
            )
            .child(
                tab_icon("full-screen-toggle", "⛶")
                    .w(px(26.0))
                    .h(px(26.0))
                    .when(full_screen, |s| s.text_color(theme::accent()))
                    .tooltip(tooltip(if full_screen {
                        "Exit full screen (F11 or Ctrl+Alt+Enter)"
                    } else {
                        "Full screen (F11 or Ctrl+Alt+Enter)"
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
                    .tooltip(tooltip(info.snapshot.status.to_string()))
                    .on_click(cx.listener(move |this, _, _, cx| this.activate(id, cx)))
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                            this.open_session_menu(id, event.position, cx);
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
                                .child("Files"),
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
                            .tooltip(tooltip("Session actions"))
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
                            .child("×")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.dialog = Some(Dialog::CloseSession(id));
                                cx.notify();
                            })),
                    ),
            );
        }
        // Like Windows Terminal: a new local terminal after the last tab.
        bar = bar.child(
            div().flex().flex_none().items_center().h_full().px_1().child(
                tab_icon("new-local-terminal", "+")
                    .debug_selector(|| "new-local-terminal".into())
                    .w(px(26.0))
                    .h(px(26.0))
                    .tooltip(tooltip("New local terminal (Ctrl+Alt+T)"))
                    .on_click(cx.listener(|this, _, _, cx| this.open_local_terminal(cx))),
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
        .child("Bell")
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
