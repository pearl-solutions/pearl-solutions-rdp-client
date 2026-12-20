//! True full screen for remote desktops.
//!
//! When the window is in full screen and its active tab is an RDP session,
//! the tab bar and the sidebar are not drawn: the remote desktop takes the
//! whole window and its resolution follows (ADR 0011). Nothing is changed
//! to hide them, so leaving full screen (or switching to another kind of
//! tab) gives back the layout as it was; the window itself is restored by
//! the system.
//!
//! Moving the pointer to the top edge shows a thin bar over the desktop
//! (session name, keys menu, exit full screen, disconnect); it hides again
//! once the pointer moves away below it. The bar is only drawn while shown,
//! so it never takes a click from the desktop elsewhere, and it never takes
//! the keyboard focus from the session.

use domain::SessionId;
use gpui::{AnyElement, App, Context, MouseButton, MouseMoveEvent, Window, div, prelude::*, px};

use super::{RootView, status_dot};
use crate::i18n::t;
use crate::state::SessionView;
use crate::theme;
use crate::widgets::{small_button, tooltip};

/// Height of the bar.
pub(crate) const BAR_HEIGHT: f32 = 36.0;
/// The bar appears when the pointer is this close to the top edge.
const REVEAL_EDGE: f32 = 4.0;
/// Once shown, the bar stays until the pointer is this far below it.
const HIDE_MARGIN: f32 = 16.0;

/// Whether the bar is shown after the pointer moved to `pointer_y` (window
/// coordinates), `shown` telling whether it was shown before. The gap
/// between the reveal edge and the hide line keeps it from flickering.
pub(crate) fn bar_visible(shown: bool, pointer_y: f32) -> bool {
    if shown {
        pointer_y <= BAR_HEIGHT + HIDE_MARGIN
    } else {
        pointer_y <= REVEAL_EDGE
    }
}

impl RootView {
    /// The RDP session that fills this window: the active tab, when it is a
    /// remote desktop and the window is in full screen.
    pub(crate) fn full_screen_session(&self, window: &Window, cx: &App) -> Option<SessionId> {
        self.active_rdp(cx).filter(|_| window.is_fullscreen())
    }

    /// The active tab of this window, when it is a remote desktop.
    pub(super) fn active_rdp(&self, cx: &App) -> Option<SessionId> {
        let state = self.state.read(cx);
        let id = state.workspace.window(self.window_id)?.active?;
        matches!(state.existing_view(id), Some(SessionView::Rdp(_))).then_some(id)
    }

    /// Shows or hides the bar as the pointer moves over the window.
    pub(super) fn track_full_screen_pointer(
        &mut self,
        event: &MouseMoveEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // A drag on the remote desktop never opens the bar.
        if !self.full_screen_bar && event.pressed_button.is_some() {
            return;
        }
        let shown = bar_visible(self.full_screen_bar, f32::from(event.position.y));
        if shown != self.full_screen_bar {
            self.full_screen_bar = shown;
            cx.notify();
        }
    }

    /// The bar over the desktop of `session`, when it is shown (or one of
    /// its menus is open).
    pub(super) fn render_full_screen_bar(
        &self,
        session: SessionId,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.full_screen_bar && self.keys_menu.is_none() {
            return None;
        }
        let info = self.state.read(cx).session(session)?;
        let (label, status) = (info.label(), info.snapshot.status.clone());
        let mut bar = div()
            .id("full-screen-bar")
            .debug_selector(|| "full-screen-bar".into())
            .occlude()
            // A click on the bar leaves the keyboard with the remote desktop.
            .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
            .absolute()
            .top_0()
            .left_0()
            .right_0()
            .h(px(BAR_HEIGHT))
            .flex()
            .flex_row()
            .items_center()
            .gap_2()
            .pl_3()
            .pr_2()
            .bg(theme::panel())
            .border_b_1()
            .border_color(theme::border())
            .shadow_lg()
            .text_sm()
            .text_color(theme::text())
            .child(status_dot(&status))
            .child(div().flex_1().min_w(px(0.0)).truncate().child(label))
            .children(self.render_keys_button(cx))
            .child(
                small_button("full-screen-exit", t("Exit full screen"))
                    .debug_selector(|| "full-screen-exit".into())
                    .tooltip(tooltip(t("Exit full screen (Ctrl+Alt+Enter)")))
                    .on_click(cx.listener(|this, _, window, cx| this.toggle_full_screen(window, cx))),
            );
        if status.is_active() {
            bar = bar.child(
                small_button("full-screen-disconnect", t("Disconnect"))
                    .debug_selector(|| "full-screen-disconnect".into())
                    .text_color(theme::danger())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.disconnect_session(session, cx);
                        cx.notify();
                    })),
            );
        }
        Some(bar.into_any_element())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_bar_appears_at_the_top_edge_and_hides_below_it() {
        // Hidden: only the top edge shows it.
        assert!(bar_visible(false, 0.0));
        assert!(bar_visible(false, REVEAL_EDGE));
        assert!(!bar_visible(false, REVEAL_EDGE + 1.0));
        assert!(!bar_visible(false, BAR_HEIGHT));
        // Shown: it stays over itself and a little below (no flicker).
        assert!(bar_visible(true, 0.0));
        assert!(bar_visible(true, BAR_HEIGHT));
        assert!(bar_visible(true, BAR_HEIGHT + HIDE_MARGIN));
        assert!(!bar_visible(true, BAR_HEIGHT + HIDE_MARGIN + 1.0));
        assert!(!bar_visible(true, 400.0));
    }
}
