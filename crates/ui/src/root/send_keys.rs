//! "Send keys" menu of remote desktops: key combinations that the local
//! system keeps for itself (Ctrl+Alt+Del, the Windows key, Alt+Tab...) and
//! that therefore never reach the remote computer from the keyboard.
//!
//! The menu opens from a button at the right end of the tab bar, and the
//! same entries are in the actions menu of the session. Both are offered
//! only for the active tab of the window, when it is a connected RDP
//! session: keys are never sent to a desktop the user does not see, and
//! only on a click.
//!
//! # Order of the inputs
//!
//! A combination is sent as `ReleaseAll`, the presses in order, the releases
//! in reverse order, then `ReleaseAll`:
//! * the first one ([`RdpView::release_all`](crate::rdp_view::RdpView)) also
//!   resets what the view believes to be held, so a modifier physically held
//!   is not mixed in;
//! * the last one releases nothing when every input arrived, and frees what
//!   is left when one was dropped on its way (the queues are bounded). The
//!   engine remembers a `ReleaseAll` that does not fit in its own queue, so
//!   no key stays pressed; the combination itself is then lost without a
//!   notice, like any other input sent to a stalled connection.
//!
//! The view sends `ReleaseAll` as well when it loses the focus. That cannot
//! cut a combination: the whole sequence is queued by one click handler on
//! the UI thread, the only thread that sends input, and the queues keep the
//! order. A late release is thus either before the first press or after the
//! last release, where it has no effect (the engine only releases the keys
//! it knows to be pressed). The focus goes back to the view afterwards, at
//! the next render.

use std::time::Duration;

use domain::{Protocol, SessionId, SessionStatus};
use gpui::{
    AnyElement, App, Context, Corner, MouseButton, SharedString, Stateful, anchored, deferred, div, point,
    prelude::*, px,
};
use protocol_api::{EngineCommand, RdpInput};
use rdp_engine::keymap::scancode_for_key;
use session_manager::ManagerError;

use super::{MENU_WIDTH, RootView, menu_item, menu_separator};
use crate::i18n::{t, t_key, tf};
use crate::state::{NoticeLevel, SessionView};
use crate::theme;
use crate::widgets::{small_button, tooltip};

/// Delay between two attempts to release the keys of a busy session.
const RELEASE_RETRY_DELAY: Duration = Duration::from_millis(100);
/// Height of the list in the session menu. It shows half an entry at the
/// end, so that the list visibly scrolls and the menu fits in the smallest
/// window.
const SESSION_LIST_HEIGHT: f32 = 182.0;

/// A key combination of the menu.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct KeyCombo {
    /// Suffix of the element identifiers.
    id: &'static str,
    /// Keys, as shown to the user.
    label: &'static str,
    /// What it does on the remote computer.
    purpose: &'static str,
    /// Key names for [`scancode_for_key`], in the order they are pressed.
    /// Scancodes are positions on the keyboard: only letters that are at
    /// the same place on the usual layouts may be used here.
    keys: &'static [&'static str],
    /// Last entry of its group in the button menu.
    ends_group: bool,
}

/// Entries of the menu, in order.
pub(crate) const COMBOS: &[KeyCombo] = &[
    KeyCombo {
        id: "ctrl-alt-del",
        label: "Ctrl+Alt+Del",
        purpose: t_key("Security screen"),
        keys: &["ctrl", "alt", "delete"],
        ends_group: false,
    },
    KeyCombo {
        id: "ctrl-shift-esc",
        label: "Ctrl+Shift+Esc",
        purpose: t_key("Task Manager"),
        keys: &["ctrl", "shift", "escape"],
        ends_group: true,
    },
    KeyCombo {
        id: "win",
        label: t_key("Windows key"),
        purpose: t_key("Start menu"),
        keys: &["win"],
        ends_group: false,
    },
    KeyCombo {
        id: "win-r",
        label: "Win+R",
        purpose: t_key("Run"),
        keys: &["win", "r"],
        ends_group: false,
    },
    KeyCombo {
        id: "win-e",
        label: "Win+E",
        purpose: t_key("File Explorer"),
        keys: &["win", "e"],
        ends_group: true,
    },
    KeyCombo {
        id: "alt-tab",
        label: "Alt+Tab",
        purpose: t_key("Switch window"),
        keys: &["alt", "tab"],
        ends_group: false,
    },
    KeyCombo {
        id: "alt-f4",
        label: "Alt+F4",
        purpose: t_key("Close window"),
        keys: &["alt", "f4"],
        ends_group: false,
    },
    KeyCombo {
        id: "print-screen",
        label: t_key("Print Screen"),
        purpose: t_key("Screenshot"),
        keys: &["printscreen"],
        ends_group: false,
    },
];

impl KeyCombo {
    /// The presses in order, then the releases in reverse order. `None` if
    /// a key has no scancode: nothing must be sent then.
    fn inputs(&self) -> Option<Vec<RdpInput>> {
        let codes = self
            .keys
            .iter()
            .map(|name| scancode_for_key(name))
            .collect::<Option<Vec<_>>>()?;
        let key = |code: rdp_engine::keymap::Scancode, down| RdpInput::Key {
            scancode: code.code,
            extended: code.extended,
            down,
        };
        let presses = codes.iter().map(|code| key(*code, true));
        let releases = codes.iter().rev().map(|code| key(*code, false));
        Some(presses.chain(releases).collect())
    }
}

/// Why a combination was not (completely) sent.
#[derive(Debug, PartialEq, Eq)]
struct SendFailure<E> {
    error: E,
    /// `ReleaseAll` was refused too: it must be sent later.
    release_pending: bool,
}

/// Sends `inputs` then `ReleaseAll`. Stops at the first refused input and
/// releases everything at once, so that no key stays pressed.
fn send_inputs<E>(
    inputs: Vec<RdpInput>,
    mut send: impl FnMut(RdpInput) -> Result<(), E>,
) -> Result<(), SendFailure<E>> {
    for input in inputs {
        if let Err(error) = send(input) {
            return Err(SendFailure {
                error,
                release_pending: send(RdpInput::ReleaseAll).is_err(),
            });
        }
    }
    send(RdpInput::ReleaseAll).map_err(|error| SendFailure {
        error,
        release_pending: true,
    })
}

impl RootView {
    /// Session that receives the keys: the active tab of this window, when
    /// it is a connected RDP session.
    pub(crate) fn keys_target(&self, cx: &App) -> Option<SessionId> {
        let state = self.state.read(cx);
        let id = state.workspace.window(self.window_id)?.active?;
        let snapshot = &state.session(id)?.snapshot;
        (snapshot.protocol == Protocol::Rdp && snapshot.status == SessionStatus::Connected).then_some(id)
    }

    /// Closes the menu when its session ended, is no longer the active tab,
    /// or when something opened in front of it. Called at each render: the
    /// menu does not come back by itself after a reconnection.
    pub(super) fn close_stale_keys_menu(&mut self, cx: &Context<Self>) {
        if self.keys_menu.is_some()
            && (self.keys_target(cx) != self.keys_menu
                || self.dialog.is_some()
                || self.editor.is_some()
                || !self.state.read(cx).prompts.is_empty())
        {
            self.keys_menu = None;
        }
    }

    /// Opens the menu of the button for `session`.
    fn open_keys_menu(&mut self, session: SessionId, cx: &mut Context<Self>) {
        self.session_menu = None;
        self.profile_menu = None;
        self.keys_menu = Some(session);
        cx.notify();
    }

    /// Sends `combo` to `session`, closes the menus and gives the keyboard
    /// back to the remote desktop. See the module documentation for the
    /// order of the inputs.
    fn send_keys(&mut self, session: SessionId, combo: &'static KeyCombo, cx: &mut Context<Self>) {
        self.keys_menu = None;
        self.session_menu = None;
        cx.notify();
        // The session may have ended since the menu was drawn.
        if self.keys_target(cx) != Some(session) {
            return;
        }
        let state = self.state.read(cx);
        let sessions = state.services.sessions().clone();
        let (Some(SessionView::Rdp(view)), Some(inputs)) = (state.existing_view(session), combo.inputs())
        else {
            return;
        };
        self.focus_active = true;
        view.update(cx, |view, _| view.release_all());
        let sent = send_inputs(inputs, |input| sessions.send(session, EngineCommand::Rdp(input)));
        let Err(failure) = sent else {
            return;
        };
        self.state.update(cx, |s, cx| {
            s.notify_user(
                NoticeLevel::Error,
                tf(
                    "Could not send {keys} to the remote computer: {err}.",
                    &[("keys", &t(combo.label)), ("err", &failure.error)],
                ),
                cx,
            );
        });
        if !failure.release_pending {
            return;
        }
        // The queue is full: release the keys as soon as it has room. This
        // ends when the session stops or closes, whatever this window does.
        let view = view.downgrade();
        cx.spawn(async move |_, cx| {
            loop {
                cx.background_executor().timer(RELEASE_RETRY_DELAY).await;
                match sessions.send(session, EngineCommand::Rdp(RdpInput::ReleaseAll)) {
                    Err(ManagerError::Busy) => {}
                    Err(_) => return,
                    Ok(()) => {
                        // The view must not believe that a key pressed
                        // meanwhile is still held.
                        let _ = view.update(cx, |view, _| view.release_all());
                        return;
                    }
                }
            }
        })
        .detach();
    }

    fn keys_item(&self, prefix: &str, session: SessionId, index: usize, cx: &Context<Self>) -> AnyElement {
        let combo = &COMBOS[index];
        let id = SharedString::from(format!("{prefix}-{}", combo.id));
        let selector = id.to_string();
        menu_item(id, t(combo.label), false)
            .debug_selector(move || selector)
            .flex_none()
            .justify_between()
            .whitespace_nowrap()
            .child(div().text_xs().text_color(theme::muted()).child(t(combo.purpose)))
            .on_click(cx.listener(move |this, _, _, cx| this.send_keys(session, combo, cx)))
            .into_any_element()
    }

    /// The button at the right end of the tab bar, with its menu when open.
    /// It takes its width from the tabs, which scroll.
    pub(super) fn render_keys_button(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let session = self.keys_target(cx)?;
        let open = self.keys_menu == Some(session);
        Some(
            div()
                .relative()
                .flex()
                .flex_none()
                .items_center()
                .h_full()
                .px(px(6.0))
                .border_l_1()
                .border_color(theme::border())
                .child(
                    small_button("send-keys", t("Keys ▾"))
                        .debug_selector(|| "send-keys".into())
                        .when(open, |s| s.bg(theme::surface_hover()))
                        .when(!open, |s| {
                            s.tooltip(tooltip(t(
                                "Send Ctrl+Alt+Del, the Windows key… to the remote computer",
                            )))
                        })
                        // On the press, like `on_mouse_down_out` of the
                        // menu: pressing the button again closes the menu
                        // instead of closing and reopening it.
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _, cx| {
                                if !open {
                                    this.open_keys_menu(session, cx);
                                }
                            }),
                        ),
                )
                .when(open, |s| {
                    s.child(
                        div()
                            .absolute()
                            .bottom_0()
                            .right(px(6.0))
                            .child(self.render_keys_menu(session, cx)),
                    )
                })
                .into_any_element(),
        )
    }

    /// The menu under the button, closed by any click outside.
    fn render_keys_menu(&self, session: SessionId, cx: &Context<Self>) -> AnyElement {
        let mut items = div()
            .id("keys-menu")
            .debug_selector(|| "keys-menu".into())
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
                this.keys_menu = None;
                cx.notify();
            }))
            .child(
                div()
                    .px_2()
                    .pt_1()
                    .pb_2()
                    .mb_1()
                    .border_b_1()
                    .border_color(theme::border())
                    .text_xs()
                    .text_color(theme::muted())
                    .child(t("Send to the remote computer")),
            );
        for (index, combo) in COMBOS.iter().enumerate() {
            items = items.child(self.keys_item("keys", session, index, cx));
            if combo.ends_group {
                items = items.child(menu_separator());
            }
        }
        deferred(
            anchored()
                .anchor(Corner::TopRight)
                // Just below the tab bar.
                .offset(point(px(0.0), px(4.0)))
                .snap_to_window_with_margin(px(8.0))
                .child(items),
        )
        .with_priority(1)
        .into_any_element()
    }

    /// Adds the "Send keys" entry to the actions menu of `session`; it
    /// expands in place, like "Move to group" in the connection menu.
    pub(super) fn render_session_keys(
        &self,
        menu: Stateful<gpui::Div>,
        session: SessionId,
        expanded: bool,
        cx: &Context<Self>,
    ) -> Stateful<gpui::Div> {
        let label = if expanded {
            t("Send keys ▾")
        } else {
            t("Send keys ▸")
        };
        let menu = menu.child(
            menu_item("menu-keys", label, false)
                .debug_selector(|| "menu-keys".into())
                .on_click(cx.listener(|this, _, _, cx| {
                    if let Some(menu) = &mut this.session_menu {
                        menu.show_keys = !menu.show_keys;
                    }
                    cx.notify();
                })),
        );
        if !expanded {
            return menu;
        }
        menu.child(
            div()
                .id("menu-keys-list")
                .flex()
                .flex_col()
                .max_h(px(SESSION_LIST_HEIGHT))
                .overflow_y_scroll()
                .pl_3()
                .children((0..COMBOS.len()).map(|index| self.keys_item("menu-keys", session, index, cx))),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(scancode: u8, extended: bool, down: bool) -> RdpInput {
        RdpInput::Key {
            scancode,
            extended,
            down,
        }
    }

    /// Keys pressed on a server that received `inputs`.
    fn held(inputs: &[RdpInput]) -> Vec<(u8, bool)> {
        let mut held = Vec::new();
        for input in inputs {
            match input {
                RdpInput::Key {
                    scancode,
                    extended,
                    down: true,
                } => held.push((*scancode, *extended)),
                RdpInput::Key {
                    scancode, extended, ..
                } => held.retain(|k| k != &(*scancode, *extended)),
                RdpInput::ReleaseAll => held.clear(),
                other => panic!("unexpected input: {other:?}"),
            }
        }
        held
    }

    #[test]
    fn entries_are_in_the_documented_order() {
        let labels: Vec<_> = COMBOS.iter().map(|c| c.label).collect();
        assert_eq!(
            labels,
            [
                "Ctrl+Alt+Del",
                "Ctrl+Shift+Esc",
                "Windows key",
                "Win+R",
                "Win+E",
                "Alt+Tab",
                "Alt+F4",
                "Print Screen",
            ]
        );
        assert!(COMBOS.iter().all(|c| !c.purpose.is_empty()));
    }

    #[test]
    fn every_entry_releases_its_keys_in_reverse_order() {
        for combo in COMBOS {
            let inputs = combo.inputs().unwrap_or_else(|| panic!("{}", combo.label));
            let (presses, releases) = inputs.split_at(combo.keys.len());
            let mirrored: Vec<RdpInput> = releases
                .iter()
                .rev()
                .map(|input| match input {
                    RdpInput::Key {
                        scancode,
                        extended,
                        down: false,
                    } => key(*scancode, *extended, true),
                    other => panic!("{}: not a release: {other:?}", combo.label),
                })
                .collect();
            assert_eq!(presses, mirrored, "{}", combo.label);
            assert!(held(&inputs).is_empty(), "{}", combo.label);
        }
    }

    #[test]
    fn scancodes_of_the_entries() {
        let presses = |label: &str| -> Vec<(u8, bool)> {
            let combo = COMBOS.iter().find(|c| c.label == label).expect("entry");
            held(&combo.inputs().expect("inputs")[..combo.keys.len()])
        };
        assert_eq!(
            presses("Ctrl+Alt+Del"),
            [(0x1D, false), (0x38, false), (0x53, true)]
        );
        assert_eq!(
            presses("Ctrl+Shift+Esc"),
            [(0x1D, false), (0x2A, false), (0x01, false)]
        );
        assert_eq!(presses("Windows key"), [(0x5B, true)]);
        assert_eq!(presses("Win+R"), [(0x5B, true), (0x13, false)]);
        assert_eq!(presses("Win+E"), [(0x5B, true), (0x12, false)]);
        assert_eq!(presses("Alt+Tab"), [(0x38, false), (0x0F, false)]);
        assert_eq!(presses("Alt+F4"), [(0x38, false), (0x3E, false)]);
        assert_eq!(presses("Print Screen"), [(0x37, true)]);
    }

    #[test]
    fn an_unknown_key_sends_nothing() {
        let combo = KeyCombo {
            id: "x",
            label: "x",
            purpose: "x",
            keys: &["ctrl", "no-such-key"],
            ends_group: false,
        };
        assert_eq!(combo.inputs(), None);
    }

    #[test]
    fn a_refused_input_leaves_no_key_pressed() {
        for combo in COMBOS {
            let inputs = combo.inputs().expect("inputs");
            // The queue is full for one input, at every possible place.
            for refused in 0..=inputs.len() {
                let mut received = Vec::new();
                let mut calls = 0;
                let result = send_inputs(inputs.clone(), |input| {
                    calls += 1;
                    if calls == refused + 1 {
                        return Err("busy");
                    }
                    received.push(input);
                    Ok(())
                });
                let failure = result.expect_err("refused");
                assert_eq!(failure.error, "busy");
                // Refusing the last `ReleaseAll` itself asks for a retry.
                assert_eq!(failure.release_pending, refused == inputs.len());
                assert!(held(&received).is_empty(), "{} at {refused}", combo.label);
            }
            // It stays full: the caller must release the keys later.
            let mut room = 2;
            let failure = send_inputs(inputs.clone(), |_| {
                if room == 0 {
                    return Err("busy");
                }
                room -= 1;
                Ok(())
            })
            .expect_err("refused");
            assert!(failure.release_pending);
        }
    }

    #[test]
    fn a_complete_combination_ends_with_a_release() {
        let combo = &COMBOS[3];
        let mut received = Vec::new();
        let result: Result<(), SendFailure<()>> = send_inputs(combo.inputs().expect("inputs"), |input| {
            received.push(input);
            Ok(())
        });
        assert_eq!(result, Ok(()));
        assert_eq!(
            received,
            [
                key(0x5B, true, true),
                key(0x13, false, true),
                key(0x13, false, false),
                key(0x5B, true, false),
                RdpInput::ReleaseAll,
            ]
        );
    }
}
