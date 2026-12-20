//! Window-level keyboard shortcuts.
//!
//! GPUI matches a keystroke against the key bindings *before* calling the
//! `on_key_down` listeners of the focused element: a bound keystroke that
//! has an action handler on the focus path never reaches the session view.
//! Shortcuts that remote applications commonly use (`ctrl-tab`, `f11`) are
//! therefore only bound outside session views, through the key contexts
//! set by the root view ([`ROOT_CONTEXT`]) and around the session content
//! ([`SESSION_CONTEXT`]). The `ctrl-alt-…` alternatives work everywhere,
//! including inside sessions (they are not sent to the remote side).
//!
//! Tab shortcuts follow the platform: Cmd+W, Cmd+R and Cmd+1..9 on macOS
//! (terminals never send Cmd to the remote side); Ctrl+Shift+W,
//! Ctrl+Shift+R and Ctrl+Alt+1..9 elsewhere, because Ctrl+W, Ctrl+R and
//! Ctrl+digits are keys that remote shells use. Reconnecting and going to
//! a missing tab let the keystroke through to the session.

use std::cell::Cell;

use gpui::{Action, App, KeyBinding, Keystroke, actions};

actions!(
    remote_client,
    [
        /// Activates the next tab of the window.
        NextTab,
        /// Activates the previous tab of the window.
        PreviousTab,
        /// Shows or hides the connections sidebar.
        ToggleSidebar,
        /// Enters or leaves full screen.
        ToggleFullScreen,
        /// Clears the connection search.
        ClearSearch,
        /// Opens a local terminal with the default shell (ADR 0025).
        NewLocalTerminal,
        /// Shows the sidebar and puts the cursor in the connection search.
        FocusSearch,
        /// Picks the next connection of the search results.
        SelectNext,
        /// Picks the previous connection of the search results.
        SelectPrevious,
        /// Closes the active tab like its close button (asks first unless
        /// the session has already ended).
        CloseTab,
        /// Reconnects (or restarts) the active session once it has ended.
        ReconnectTab
    ]
);

/// Activates the tab at this position (1-based) of the window.
#[derive(Clone, PartialEq, Action)]
#[action(namespace = remote_client, no_json)]
pub struct GoToTab(pub usize);

/// Modifier of the tab shortcuts on this platform.
const TAB_MODIFIER: &str = if cfg!(target_os = "macos") {
    "cmd"
} else {
    "ctrl-alt"
};
/// Close and reconnect keys of the active tab on this platform.
const CLOSE_TAB_KEY: &str = if cfg!(target_os = "macos") {
    "cmd-w"
} else {
    "ctrl-shift-w"
};
const RECONNECT_TAB_KEY: &str = if cfg!(target_os = "macos") {
    "cmd-r"
} else {
    "ctrl-shift-r"
};

/// Shortcut labels shown in tooltips and menus.
pub(crate) const CLOSE_TAB_LABEL: &str = if cfg!(target_os = "macos") {
    "Cmd+W"
} else {
    "Ctrl+Shift+W"
};
pub(crate) const RECONNECT_TAB_LABEL: &str = if cfg!(target_os = "macos") {
    "Cmd+R"
} else {
    "Ctrl+Shift+R"
};

/// Key context of the root view of a window.
pub(crate) const ROOT_CONTEXT: &str = "RemoteClient";
/// Key context around the content of a session (terminal or remote
/// desktop), which captures the keyboard when focused.
pub(crate) const SESSION_CONTEXT: &str = "RemoteSession";
/// Key context around the connection search field.
pub(crate) const SEARCH_CONTEXT: &str = "ConnectionSearch";

/// Context predicate of shortcuts that must not be taken from a session.
const OUTSIDE_SESSIONS: &str = "RemoteClient && !RemoteSession";

/// Registers the window shortcuts.
pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("ctrl-tab", NextTab, Some(OUTSIDE_SESSIONS)),
        KeyBinding::new("ctrl-shift-tab", PreviousTab, Some(OUTSIDE_SESSIONS)),
        KeyBinding::new("f11", ToggleFullScreen, Some(OUTSIDE_SESSIONS)),
        KeyBinding::new("ctrl-alt-pagedown", NextTab, Some(ROOT_CONTEXT)),
        KeyBinding::new("ctrl-alt-pageup", PreviousTab, Some(ROOT_CONTEXT)),
        KeyBinding::new("ctrl-alt-b", ToggleSidebar, Some(ROOT_CONTEXT)),
        KeyBinding::new("ctrl-alt-enter", ToggleFullScreen, Some(ROOT_CONTEXT)),
        KeyBinding::new("ctrl-alt-t", NewLocalTerminal, Some(ROOT_CONTEXT)),
        // Not `ctrl-alt-k`: GPUI reads AltGr+K as that on some layouts
        // (Latvian, Croatian), which would take the key from sessions.
        KeyBinding::new("ctrl-k", FocusSearch, Some(OUTSIDE_SESSIONS)),
        KeyBinding::new("escape", ClearSearch, Some(SEARCH_CONTEXT)),
        KeyBinding::new("down", SelectNext, Some(SEARCH_CONTEXT)),
        KeyBinding::new("up", SelectPrevious, Some(SEARCH_CONTEXT)),
        KeyBinding::new(CLOSE_TAB_KEY, CloseTab, Some(ROOT_CONTEXT)),
        KeyBinding::new(RECONNECT_TAB_KEY, ReconnectTab, Some(ROOT_CONTEXT)),
    ]);
    cx.bind_keys(
        (1..=9).map(|n| KeyBinding::new(&format!("{TAB_MODIFIER}-{n}"), GoToTab(n), Some(ROOT_CONTEXT))),
    );
    // Runs before the bindings are matched, for every keystroke.
    cx.intercept_keystrokes(|event, _, _| TYPES_TEXT.set(types_altgr_text(&event.keystroke)))
        .detach();
}

thread_local! {
    /// Whether the keystroke being dispatched types a character with
    /// Ctrl+Alt ([`types_altgr_text`]).
    static TYPES_TEXT: Cell<bool> = const { Cell::new(false) };
}

/// Whether the keystroke being dispatched is Ctrl+Alt typing a character:
/// [`GoToTab`] then lets it through to the session as text.
pub(crate) fn keystroke_types_text() -> bool {
    TYPES_TEXT.get()
}

/// Whether `keystroke` is Ctrl+Alt+key typing another character. Windows
/// types with Ctrl+Alt what AltGr types, and GPUI reports AltGr as
/// Ctrl+Alt on layouts it does not know (Belgian, Danish, Swiss…), where
/// AltGr+2 is "@": that must reach the session, not switch tabs.
pub(crate) fn types_altgr_text(keystroke: &Keystroke) -> bool {
    let m = &keystroke.modifiers;
    m.control
        && m.alt
        && keystroke
            .key_char
            .as_ref()
            .is_some_and(|typed| *typed != keystroke.key)
}

/// Index of the tab after (`forward`) or before `active` among `count`
/// tabs, wrapping around. `None` when there is no tab.
pub(crate) fn cycle_index(active: Option<usize>, count: usize, forward: bool) -> Option<usize> {
    if count == 0 {
        return None;
    }
    Some(match (active, forward) {
        (None, true) => 0,
        (None, false) => count - 1,
        (Some(i), true) => (i + 1) % count,
        (Some(i), false) => (i + count - 1) % count,
    })
}

#[cfg(test)]
mod tests {
    use super::{cycle_index, types_altgr_text};
    use gpui::Keystroke;

    #[test]
    fn ctrl_alt_digits_that_type_a_character_are_text() {
        let key = |source: &str, typed: Option<&str>| Keystroke {
            key_char: typed.map(str::to_owned),
            ..Keystroke::parse(source).expect("keystroke")
        };
        // AltGr+2 read as Ctrl+Alt on a Belgian layout (Windows).
        assert!(types_altgr_text(&key("ctrl-alt-2", Some("@"))));
        // US layout: nothing typed (Windows) or the digit itself (Linux).
        assert!(!types_altgr_text(&key("ctrl-alt-2", None)));
        assert!(!types_altgr_text(&key("ctrl-alt-2", Some("2"))));
        // Not Ctrl+Alt: never text for this rule.
        assert!(!types_altgr_text(&key("cmd-2", Some("@"))));
        assert!(!types_altgr_text(&key("alt-2", Some("@"))));
    }

    #[test]
    fn tab_cycling_wraps_around() {
        assert_eq!(cycle_index(None, 0, true), None);
        assert_eq!(cycle_index(Some(0), 1, true), Some(0));
        assert_eq!(cycle_index(Some(0), 3, true), Some(1));
        assert_eq!(cycle_index(Some(2), 3, true), Some(0));
        assert_eq!(cycle_index(Some(0), 3, false), Some(2));
        assert_eq!(cycle_index(Some(2), 3, false), Some(1));
        assert_eq!(cycle_index(None, 3, true), Some(0));
        assert_eq!(cycle_index(None, 3, false), Some(2));
    }
}
