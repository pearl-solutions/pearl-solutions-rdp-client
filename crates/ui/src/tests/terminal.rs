//! Terminal alerts in connected mock sessions.

use super::*;
use crate::state::SessionView;
use domain::ProfileId;
use gpui::{ClipboardItem, MouseButton, MouseDownEvent, MouseUpEvent};
use session_manager::SessionEvent;

use crate::terminal_view::TerminalView;

fn terminal_view(h: &Harness, cx: &mut VisualTestContext, id: SessionId) -> Entity<TerminalView> {
    match h.state.read_with(cx, |s, _| s.existing_view(id)) {
        Some(SessionView::Terminal(terminal)) => terminal,
        _ => panic!("no terminal"),
    }
}

fn paste(terminal: &Entity<TerminalView>, cx: &mut VisualTestContext, text: &str) {
    terminal.update(cx, |view, cx| {
        cx.write_to_clipboard(ClipboardItem::new_string(text.to_owned()));
        view.paste(cx);
    });
    cx.run_until_parked();
}

/// Row and column of `text` on the screen.
fn find_on_screen(terminal: &Entity<TerminalView>, cx: &mut VisualTestContext, text: &str) -> (u16, u16) {
    let screen = terminal.read_with(cx, |v, _| v.screen_text());
    let (row, line) = screen
        .lines()
        .enumerate()
        .find(|(_, line)| line.contains(text))
        .expect(text);
    let col = line[..line.find(text).expect(text)].chars().count();
    (u16::try_from(col).expect("col"), u16::try_from(row).expect("row"))
}

fn click_cell(
    terminal: &Entity<TerminalView>,
    cx: &mut VisualTestContext,
    (col, row): (u16, u16),
    clicks: usize,
) {
    let position = terminal
        .read_with(cx, |v, _| v.cell_center(col, row))
        .expect("laid out");
    for click_count in 1..=clicks {
        cx.simulate_event(MouseDownEvent {
            position,
            modifiers: gpui::Modifiers::default(),
            button: MouseButton::Left,
            click_count,
            first_mouse: false,
        });
        cx.simulate_event(MouseUpEvent {
            position,
            modifiers: gpui::Modifiers::default(),
            button: MouseButton::Left,
            click_count,
        });
    }
    cx.run_until_parked();
}

#[gpui::test]
fn oversized_ssh_paste_has_a_visible_refusal(cx: &mut TestAppContext) {
    let (h, cx) = Harness::new(cx, "paste-size");
    let id = file_explorer::open_session(&h, cx, ProfileId::new(), Protocol::Ssh, None);
    let Some(SessionView::Terminal(terminal)) = h.state.read_with(cx, |s, _| s.existing_view(id)) else {
        panic!("no terminal");
    };
    terminal.update(cx, |view, cx| {
        cx.write_to_clipboard(ClipboardItem::new_string("a".repeat(100 * 1024)));
        view.paste(cx);
    });
    cx.run_until_parked();
    h.state.read_with(cx, |s, _| {
        assert_eq!(s.notices.len(), 1);
        assert_eq!(s.notices[0].level, NoticeLevel::Error);
        assert_eq!(
            s.notices[0].text,
            "Paste refused. SSH accepts up to 64 KiB after encoding."
        );
    });
    h.shutdown();
}

#[gpui::test]
fn background_bells_are_acknowledged_on_display(cx: &mut TestAppContext) {
    let (h, cx) = Harness::new(cx, "terminal-bell");
    cx.simulate_resize(size(px(1200.0), px(800.0)));
    let profile = h.add_profile(cx, "Shell", "host.example.test", &[], None);
    let id = file_explorer::open_session(&h, cx, profile.id, Protocol::Ssh, None);
    // GPUI keeps debug bounds from earlier frames. Check the underlying
    // session flag when the badge disappears.
    let pending =
        |cx: &mut VisualTestContext| h.state.read_with(cx, |s, _| s.session(id).unwrap().bell_pending);
    let ring = |cx: &mut VisualTestContext| {
        h.state.update(cx, |s, cx| {
            for _ in 0..100 {
                s.on_session_event(SessionEvent::Bell { id }, cx);
            }
        });
        cx.run_until_parked();
    };
    ring(cx);
    assert!(!pending(cx));
    assert!(cx.debug_bounds("tab-bell").is_none());
    let other = file_explorer::open_session(&h, cx, ProfileId::new(), Protocol::Ssh, None);
    ring(cx);
    assert!(pending(cx));
    assert_eq!(h.active_tab(cx), Some(other));
    assert!(cx.debug_bounds("tab-bell").is_some());
    assert!(cx.debug_bounds("profile-bell").is_some());
    assert!(h.state.read_with(cx, |s, _| s.notices.is_empty()));
    h.root.update(cx, |r, cx| r.activate(id, cx));
    cx.run_until_parked();
    assert!(!pending(cx));
    h.root.update(cx, |r, cx| r.detach(id, cx));
    ring(cx);
    assert!(cx.debug_bounds("background-bell").is_some());
    click_inside(cx, "background-bell");
    assert_eq!(h.active_tab(cx), Some(id));
    assert!(!pending(cx));
    assert!(h.sessions_alive(&[id, other]));
    h.shutdown();
}

#[gpui::test]
fn multi_line_paste_asks_first(cx: &mut TestAppContext) {
    let (h, cx) = Harness::new(cx, "paste-confirm");
    cx.simulate_resize(size(px(1200.0), px(800.0)));
    let id = file_explorer::open_session(&h, cx, ProfileId::new(), Protocol::Ssh, None);
    let terminal = terminal_view(&h, cx, id);
    let pending = |cx: &mut VisualTestContext| terminal.read_with(cx, |v, _| v.paste_pending());
    let screen = |cx: &mut VisualTestContext| terminal.read_with(cx, |v, _| v.screen_text());

    paste(&terminal, cx, "echo one\necho two\n");
    assert!(pending(cx));
    assert!(cx.debug_bounds("paste-confirm").is_some());
    click_inside(cx, "paste-cancel");
    assert!(!pending(cx));
    assert!(!screen(cx).contains("echo"), "nothing sent on cancel");

    // Escape cancels too; nothing reaches the remote side meanwhile.
    paste(&terminal, cx, "echo one\necho two\n");
    let handle = terminal.read_with(cx, |v, cx| v.focus_handle(cx));
    cx.update(|window, _| window.focus(&handle));
    cx.simulate_keystrokes("x escape");
    assert!(!pending(cx));
    assert!(!screen(cx).contains('x'));

    paste(&terminal, cx, "echo one\necho two\n");
    click_inside(cx, "paste-confirm");
    assert!(!pending(cx));
    wait_until(cx, "the confirmed paste", |cx| screen(cx).contains("echo two"));

    // A single line goes through at once.
    paste(&terminal, cx, "single");
    assert!(!pending(cx));
    wait_until(cx, "the single-line paste", |cx| screen(cx).contains("single"));
    assert!(h.sessions_alive(&[id]));
    h.shutdown();
}

#[gpui::test]
fn terminal_menu_selection_and_search(cx: &mut TestAppContext) {
    let (h, cx) = Harness::new(cx, "terminal-menu");
    cx.simulate_resize(size(px(1200.0), px(800.0)));
    let id = file_explorer::open_session(&h, cx, ProfileId::new(), Protocol::Ssh, None);
    let terminal = terminal_view(&h, cx, id);
    let selection = |cx: &mut VisualTestContext| terminal.read_with(cx, |v, _| v.selection_text());
    paste(&terminal, cx, "alpha beta");
    wait_until(cx, "the echo", |cx| {
        terminal.read_with(cx, |v, _| v.screen_text().contains("alpha beta"))
    });
    let (col, row) = find_on_screen(&terminal, cx, "beta");

    // Double click selects a word, triple click the line.
    click_cell(&terminal, cx, (col + 1, row), 2);
    assert_eq!(selection(cx).as_deref(), Some("beta"));
    click_cell(&terminal, cx, (col + 1, row), 3);
    assert_eq!(selection(cx).as_deref().map(str::trim_end), Some("alpha beta"));
    click_cell(&terminal, cx, (col + 1, row), 1);
    assert_eq!(selection(cx), None);

    // Right click: the menu; Copy is disabled without a selection.
    let position = terminal
        .read_with(cx, |v, _| v.cell_center(col, row))
        .expect("laid out");
    cx.simulate_mouse_down(position, MouseButton::Right, gpui::Modifiers::default());
    cx.run_until_parked();
    assert!(cx.debug_bounds("terminal-menu").is_some());
    click_inside(cx, "terminal-menu-select-all");
    assert!(selection(cx).is_some_and(|text| text.contains("alpha beta")));

    cx.simulate_mouse_down(position, MouseButton::Right, gpui::Modifiers::default());
    cx.run_until_parked();
    click_inside(cx, "terminal-menu-find");
    assert!(terminal.read_with(cx, |v, _| v.search_open()));
    cx.simulate_input("BETA");
    cx.run_until_parked();
    assert_eq!(selection(cx).as_deref(), Some("beta"));
    assert!(cx.debug_bounds("terminal-search").is_some());
    // Escape closes the bar and gives the keyboard back to the terminal.
    cx.simulate_keystrokes("escape");
    assert!(!terminal.read_with(cx, |v, _| v.search_open()));
    let focused = terminal.read_with(cx, |v, cx| v.focus_handle(cx));
    assert!(cx.update(|window, _| focused.is_focused(window)));
    assert_eq!(selection(cx).as_deref(), Some("beta"), "the match stays selected");

    // The platform shortcut opens it from the terminal.
    cx.simulate_keystrokes(if cfg!(target_os = "macos") {
        "cmd-f"
    } else {
        "ctrl-shift-f"
    });
    assert!(terminal.read_with(cx, |v, _| v.search_open()));
    cx.simulate_input("nothing-like-this");
    cx.run_until_parked();
    assert!(cx.debug_bounds("terminal-search-up").is_some());
    cx.simulate_keystrokes("escape");
    assert!(!terminal.read_with(cx, |v, _| v.search_open()));
    assert!(h.sessions_alive(&[id]));
    h.shutdown();
}

#[gpui::test]
fn a_resize_refused_by_the_session_is_sent_once_it_runs(cx: &mut TestAppContext) {
    let (h, cx) = Harness::new(cx, "terminal-resize");
    cx.simulate_resize(size(px(1200.0), px(800.0)));
    let id = file_explorer::open_session(&h, cx, ProfileId::new(), Protocol::Ssh, None);
    let terminal = terminal_view(&h, cx, id);
    let grid = |cx: &mut VisualTestContext| terminal.read_with(cx, |v, _| v.grid_size());
    let laid_out = |cx: &mut VisualTestContext| terminal.read_with(cx, |v, _| v.laid_out_size());
    wait_until(cx, "the first size", |cx| grid(cx) == laid_out(cx));
    let before = grid(cx);

    h.services.sessions().disconnect(id).expect("disconnect");
    wait_status(&h, cx, id, &SessionStatus::Disconnected);
    // Drawn like a session whose engine has not started yet. Without this,
    // the "Disconnected" banner goes away on reconnection, which changes the
    // size once more and hides a lost one.
    h.state.update(cx, |s, cx| {
        let info = s.sessions.iter_mut().find(|i| i.snapshot.id == id).unwrap();
        info.snapshot.status = SessionStatus::Created;
        cx.notify();
    });
    cx.simulate_resize(size(px(900.0), px(500.0)));
    cx.run_until_parked();
    assert_eq!(grid(cx), before);

    h.services.sessions().reconnect(id).expect("reconnect");
    wait_status(&h, cx, id, &SessionStatus::Connected);
    wait_until(cx, "the new size", |cx| grid(cx) == laid_out(cx));
    assert!(grid(cx).0 < before.0 && grid(cx).1 < before.1);
    h.shutdown();
}

#[gpui::test]
fn a_size_accepted_by_a_failed_attempt_is_sent_again(cx: &mut TestAppContext) {
    use session_manager::testing::{MockBehavior, MockFactory};

    let mut config = AppConfig::default();
    config.limits.stop_timeout_secs = 1;
    let (h, cx) = Harness::with_config(cx, "terminal-resize-failed", None, &config);
    cx.simulate_resize(size(px(1200.0), px(800.0)));
    let factory = MockFactory::new(MockBehavior::Echo);
    let id = {
        let _guard = h.runtime.enter();
        h.services
            .sessions()
            .open(session_manager::OpenSession {
                profile_id: ProfileId::new(),
                title: "Server".into(),
                protocol: Protocol::Ssh,
                kind: domain::SessionKind::Terminal,
                surface: factory.surface(),
                factory: Arc::clone(&factory) as Arc<dyn protocol_api::EngineFactory>,
            })
            .expect("open")
    };
    wait_status(&h, cx, id, &SessionStatus::Connected);
    h.root.update(cx, |r, cx| r.activate(id, cx));
    cx.run_until_parked();
    let terminal = terminal_view(&h, cx, id);
    let grid = |cx: &mut VisualTestContext| terminal.read_with(cx, |v, _| v.grid_size());
    let laid_out = |cx: &mut VisualTestContext| terminal.read_with(cx, |v, _| v.laid_out_size());
    wait_until(cx, "the first size", |cx| grid(cx) == laid_out(cx));
    let before = grid(cx);

    // An attempt that never reaches the shell accepts the new size without
    // applying it, then ends.
    let attempt = |cx: &mut VisualTestContext, behavior, status| {
        h.services.sessions().disconnect(id).expect("disconnect");
        wait_status(&h, cx, id, &SessionStatus::Disconnected);
        factory.set_behavior(behavior);
        h.services.sessions().reconnect(id).expect("reconnect");
        wait_status(&h, cx, id, &status);
    };
    attempt(cx, MockBehavior::Hang, SessionStatus::Reconnecting);
    cx.simulate_resize(size(px(900.0), px(500.0)));
    cx.run_until_parked();
    let after = laid_out(cx);
    assert_eq!(grid(cx), before);
    assert_ne!(after, before);

    attempt(cx, MockBehavior::Echo, SessionStatus::Connected);
    wait_until(cx, "the size", |cx| grid(cx) == laid_out(cx));
    assert_eq!(grid(cx), after, "the window did not change meanwhile");
    h.shutdown();
}

#[gpui::test]
fn a_session_shows_that_it_is_connecting(cx: &mut TestAppContext) {
    let (h, cx) = Harness::new(cx, "connecting");
    cx.simulate_resize(size(px(1200.0), px(800.0)));
    let id = file_explorer::open_session(&h, cx, ProfileId::new(), Protocol::Ssh, None);
    // Checked first: GPUI keeps debug bounds from earlier frames.
    assert!(cx.debug_bounds("session-connecting").is_none(), "connected");
    let size = terminal_view(&h, cx, id).read_with(cx, |v, _| v.laid_out_size());

    let set = |cx: &mut VisualTestContext, status: SessionStatus| {
        h.state.update(cx, |s, cx| {
            let info = s.sessions.iter_mut().find(|i| i.snapshot.id == id).unwrap();
            info.snapshot.status = status;
            cx.notify();
        });
        cx.run_until_parked();
    };
    set(cx, SessionStatus::Disconnected);
    assert!(cx.debug_bounds("session-connecting").is_none(), "disconnected");
    // From the start, before the engine reports anything.
    set(cx, SessionStatus::Created);
    let shown = cx.debug_bounds("session-connecting").expect("shown");
    let terminal = cx.debug_bounds("terminal-grid").expect("terminal");
    assert!(shown.is_contained_within(&terminal), "{shown:?} {terminal:?}");
    // It floats: the terminal keeps its size.
    let after = terminal_view(&h, cx, id).read_with(cx, |v, _| v.laid_out_size());
    assert_eq!(after, size);
    h.shutdown();
}
