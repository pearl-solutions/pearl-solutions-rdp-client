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

use gpui::{App, KeyBinding, actions};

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
        SelectPrevious
    ]
);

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
    ]);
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
    use super::cycle_index;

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
