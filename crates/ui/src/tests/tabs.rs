//! Tab shortcuts, middle click, closing ended sessions, duplicating a
//! session and the shell menu of the "+" button. Local terminals run
//! `/bin/sh` (Unix); mock sessions stand for remote ones.

use application::DetectedShell;
use domain::{LocalShell, ProfileId};
use gpui::{Keystroke, Modifiers, MouseButton};
use protocol_api::{EngineCommand, SessionSurface};

use super::*;
use crate::root::close_hint;

/// Tab shortcuts of this platform: (go to tab modifier, close, reconnect).
const KEYS: (&str, &str, &str) = if cfg!(target_os = "macos") {
    ("cmd", "cmd-w", "cmd-r")
} else {
    ("ctrl-alt", "ctrl-shift-w", "ctrl-shift-r")
};

fn sh(script: &str) -> LocalShell {
    LocalShell::Program {
        program: "/bin/sh".into(),
        args: vec!["-c".into(), script.into()],
    }
}

/// Text of the terminal of a session.
fn screen(h: &Harness, id: SessionId) -> String {
    let Some(SessionSurface::Terminal { terminal, .. }) = h.services.sessions().surface(id) else {
        panic!("terminal surface expected");
    };
    let snapshot = terminal.lock().expect("terminal").snapshot();
    snapshot
        .lines
        .iter()
        .map(|l| l.text())
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_owned()
}

fn input(h: &Harness, id: SessionId, bytes: &[u8]) {
    h.services
        .sessions()
        .send(id, EngineCommand::TerminalInput(bytes.to_vec()))
        .expect("input");
}

fn session_ids(h: &Harness, cx: &mut VisualTestContext) -> Vec<SessionId> {
    h.state
        .read_with(cx, |s, _| s.sessions.iter().map(|i| i.snapshot.id).collect())
}

fn wait_removed(h: &Harness, cx: &mut VisualTestContext, id: SessionId) {
    let state = &h.state;
    wait_until(cx, "session removed", |cx| {
        state.read_with(cx, |s, _| s.session(id).is_none())
    });
}

/// Waits for a connected session that is not in `known`.
fn wait_new_connected(h: &Harness, cx: &mut VisualTestContext, known: &[SessionId]) -> SessionId {
    let state = &h.state;
    wait_until(cx, "new session connected", |cx| {
        state.read_with(cx, |s, _| {
            s.sessions
                .iter()
                .any(|i| !known.contains(&i.snapshot.id) && i.snapshot.status == SessionStatus::Connected)
        })
    });
    state.read_with(cx, |s, _| {
        s.sessions
            .iter()
            .find(|i| !known.contains(&i.snapshot.id))
            .map(|i| i.snapshot.id)
            .expect("session")
    })
}

fn close_dialog_for(h: &Harness, cx: &mut VisualTestContext) -> Option<SessionId> {
    h.root.read_with(cx, |r, _| match r.dialog {
        Some(Dialog::CloseSession(id)) => Some(id),
        _ => None,
    })
}

#[gpui::test]
fn tab_shortcuts_act_before_the_terminal(cx: &mut TestAppContext) {
    let (h, cx) = Harness::new(cx, "tab-shortcuts");
    let (modifier, close, reconnect) = KEYS;
    let first = file_explorer::open_session(&h, cx, ProfileId::new(), Protocol::Ssh, None);
    let second = file_explorer::open_session(&h, cx, ProfileId::new(), Protocol::Ssh, None);
    assert_eq!(h.active_tab(cx), Some(second));
    // The terminal has the keyboard: a plain key reaches it.
    cx.simulate_keystrokes("a");
    wait_until(cx, "typed key echoed", |_| screen(&h, second) == "a");

    cx.simulate_keystrokes(&format!("{modifier}-1"));
    assert_eq!(h.active_tab(cx), Some(first));
    cx.simulate_keystrokes(&format!("{modifier}-2"));
    assert_eq!(h.active_tab(cx), Some(second));
    // No third tab: nothing changes.
    cx.simulate_keystrokes(&format!("{modifier}-3"));
    assert_eq!(h.active_tab(cx), Some(second));

    // Reconnecting a live session does nothing.
    cx.simulate_keystrokes(reconnect);
    assert_eq!(
        h.services.sessions().snapshot(second).map(|s| s.status),
        Some(SessionStatus::Connected)
    );
    // Closing a live session asks first and keeps it.
    cx.simulate_keystrokes(close);
    assert_eq!(close_dialog_for(&h, cx), Some(second));
    assert!(h.sessions_alive(&[first, second]));
    h.root.update(cx, |r, cx| {
        r.dialog = None;
        cx.notify();
    });
    cx.run_until_parked();
    // The bindings never reached either terminal.
    assert_eq!(screen(&h, second), "a");
    assert_eq!(screen(&h, first), "");

    // Once ended, the shortcut reconnects it in place.
    input(&h, second, b"exit");
    wait_status(&h, cx, second, &SessionStatus::Disconnected);
    cx.simulate_keystrokes(reconnect);
    wait_status(&h, cx, second, &SessionStatus::Connected);
    assert_eq!(h.active_tab(cx), Some(second));

    // An ended session closes without a question.
    input(&h, second, b"exit");
    wait_status(&h, cx, second, &SessionStatus::Disconnected);
    cx.simulate_keystrokes(close);
    assert!(h.root.read_with(cx, |r, _| r.dialog.is_none()));
    wait_removed(&h, cx, second);
    assert!(h.sessions_alive(&[first]));
    h.shutdown();
}

#[gpui::test]
fn ctrl_alt_typing_a_character_is_not_a_tab_shortcut(cx: &mut TestAppContext) {
    let (h, cx) = Harness::new(cx, "tab-shortcuts-altgr");
    file_explorer::open_session(&h, cx, ProfileId::new(), Protocol::Ssh, None);
    let second = file_explorer::open_session(&h, cx, ProfileId::new(), Protocol::Ssh, None);
    // AltGr+1 as Windows reports it on a layout GPUI does not know.
    let altgr = Keystroke {
        key_char: Some("|".into()),
        ..Keystroke::parse("ctrl-alt-1").expect("keystroke")
    };
    cx.update(|window, cx| window.dispatch_keystroke(altgr, cx));
    cx.run_until_parked();
    assert!(crate::root::keystroke_types_text());
    assert_eq!(h.active_tab(cx), Some(second));
    h.shutdown();
}

#[gpui::test]
fn shortcuts_wait_for_an_open_dialog(cx: &mut TestAppContext) {
    let (h, cx) = Harness::new(cx, "tab-shortcuts-dialog");
    let (modifier, close, _) = KEYS;
    let first = file_explorer::open_session(&h, cx, ProfileId::new(), Protocol::Ssh, None);
    let second = file_explorer::open_session(&h, cx, ProfileId::new(), Protocol::Ssh, None);
    h.root.update(cx, |r, cx| {
        r.dialog = Some(Dialog::About { copied: false });
        cx.notify();
    });
    cx.run_until_parked();
    cx.simulate_keystrokes(&format!("{modifier}-1"));
    cx.simulate_keystrokes(close);
    assert_eq!(h.active_tab(cx), Some(second));
    assert!(
        h.root
            .read_with(cx, |r, _| matches!(r.dialog, Some(Dialog::About { .. })))
    );
    assert!(h.sessions_alive(&[first, second]));
    h.shutdown();
}

#[gpui::test]
fn middle_click_closes_a_tab(cx: &mut TestAppContext) {
    let (h, cx) = Harness::new(cx, "tab-middle-click");
    let id = file_explorer::open_session(&h, cx, ProfileId::new(), Protocol::Ssh, None);
    let middle = |cx: &mut VisualTestContext| {
        let at = cx.debug_bounds("tab-0").expect("tab").center();
        cx.simulate_mouse_down(at, MouseButton::Middle, Modifiers::none());
        cx.simulate_mouse_up(at, MouseButton::Middle, Modifiers::none());
        cx.run_until_parked();
    };
    // Live: the close question, the session stays.
    middle(cx);
    assert_eq!(close_dialog_for(&h, cx), Some(id));
    assert!(h.sessions_alive(&[id]));
    h.root.update(cx, |r, cx| {
        r.dialog = None;
        cx.notify();
    });
    // Ended: closed at once.
    input(&h, id, b"exit");
    wait_status(&h, cx, id, &SessionStatus::Disconnected);
    middle(cx);
    assert!(h.root.read_with(cx, |r, _| r.dialog.is_none()));
    wait_removed(&h, cx, id);
    h.shutdown();
}

#[gpui::test]
fn duplicate_opens_a_second_session_where_connect_reuses(cx: &mut TestAppContext) {
    let (h, cx) = Harness::new(cx, "tab-duplicate");
    let profile = h.add_closed_profile(cx, "Closed", "duplicate-test-secret");
    h.root.update(cx, |r, cx| r.connect(profile.clone(), cx));
    let first = h.wait_refused_session(cx);
    // Opening the connection again shows the session it has.
    h.root.update(cx, |r, cx| r.open_profile(profile.clone(), cx));
    cx.run_until_parked();
    assert_eq!(session_ids(&h, cx), vec![first]);
    assert!(h.root.read_with(cx, |r, cx| r.can_duplicate(first, cx)));

    h.root.update(cx, |r, cx| r.duplicate_session(first, cx));
    let state = &h.state;
    wait_until(cx, "second session", |cx| {
        state.read_with(cx, |s, _| s.sessions.len() == 2)
    });
    let ids = session_ids(&h, cx);
    let second = ids[1];
    assert_ne!(first, second);
    assert_eq!(h.tab_profiles(cx), vec![profile.id, profile.id]);
    assert_eq!(h.active_tab(cx), Some(second));
    h.shutdown();
}

#[cfg(unix)]
#[gpui::test]
fn a_local_terminal_duplicates_and_its_close_question_says_local(cx: &mut TestAppContext) {
    let (h, cx) = Harness::new(cx, "tab-duplicate-local");
    h.services.set_quick_terminal_shell(sh("echo quick; sleep 300"));
    h.root.update(cx, |r, cx| r.open_local_terminal(cx));
    let first = wait_new_connected(&h, cx, &[]);
    h.root.update(cx, |r, cx| r.duplicate_session(first, cx));
    let second = wait_new_connected(&h, cx, &[first]);
    assert!(h.sessions_alive(&[first, second]));
    assert!(h.state.read_with(cx, |s, _| s.catalog.profiles.is_empty()));

    h.root.update(cx, |r, cx| r.request_close(second, cx));
    cx.run_until_parked();
    assert_eq!(close_dialog_for(&h, cx), Some(second));
    assert!(cx.debug_bounds("close-hint").is_some());
    assert!(close_hint(true).contains("local terminal"));
    assert!(!close_hint(true).contains("remote"));
    assert!(close_hint(false).contains("remote session"));
    h.shutdown();
}

#[cfg(unix)]
#[gpui::test]
fn the_shell_menu_opens_the_picked_shell(cx: &mut TestAppContext) {
    let (h, cx) = Harness::new(cx, "tab-shell-menu");
    // Detected once; preset here so no real shell is started.
    h.state.update(cx, |s, _| {
        s.local_shells = Some(vec![DetectedShell {
            label: "Test shell".into(),
            shell: sh("echo picked-shell; sleep 300"),
        }]);
    });
    click_inside(cx, "new-local-terminal-menu");
    assert!(cx.debug_bounds("shell-menu").is_some());
    assert!(cx.debug_bounds("shell-default").is_some());
    click_inside(cx, "shell-item-0");
    let id = wait_new_connected(&h, cx, &[]);
    assert!(h.root.read_with(cx, |r, _| r.shell_menu.is_none()));
    assert_eq!(h.active_tab(cx), Some(id));
    wait_until(cx, "picked shell output", |_| {
        screen(&h, id).contains("picked-shell")
    });

    // A right click on "+" opens the menu too.
    let plus = cx.debug_bounds("new-local-terminal").expect("+").center();
    cx.simulate_mouse_down(plus, MouseButton::Right, Modifiers::none());
    cx.simulate_mouse_up(plus, MouseButton::Right, Modifiers::none());
    cx.run_until_parked();
    assert!(h.root.read_with(cx, |r, _| r.shell_menu.is_some()));
    h.shutdown();
}

#[gpui::test]
fn the_shell_menu_detects_shells_once(cx: &mut TestAppContext) {
    let (h, cx) = Harness::new(cx, "tab-shell-detect");
    click_inside(cx, "new-local-terminal-menu");
    let state = &h.state;
    wait_until(cx, "shells detected", |cx| {
        state.read_with(cx, |s, _| s.local_shells.is_some())
    });
    // Nothing was started.
    assert!(h.services.sessions().is_empty());
    h.shutdown();
}

#[cfg(unix)]
#[gpui::test]
fn an_exited_shell_restarts_in_the_same_tab(cx: &mut TestAppContext) {
    let (h, cx) = Harness::new(cx, "tab-restart");
    h.services.set_quick_terminal_shell(sh("read line"));
    h.root.update(cx, |r, cx| r.open_local_terminal(cx));
    let id = wait_new_connected(&h, cx, &[]);
    input(&h, id, b"\n");
    wait_status(&h, cx, id, &SessionStatus::Disconnected);
    assert!(cx.debug_bounds("banner-reconnect").is_some());
    click_inside(cx, "banner-reconnect");
    wait_status(&h, cx, id, &SessionStatus::Connected);
    assert_eq!(session_ids(&h, cx), vec![id]);
    assert_eq!(h.active_tab(cx), Some(id));

    // Ended again, Close needs no confirmation.
    input(&h, id, b"\n");
    wait_status(&h, cx, id, &SessionStatus::Disconnected);
    click_inside(cx, "banner-close");
    assert!(h.root.read_with(cx, |r, _| r.dialog.is_none()));
    wait_removed(&h, cx, id);
    h.shutdown();
}
