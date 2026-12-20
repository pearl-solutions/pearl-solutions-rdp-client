//! Remote desktop views: dropped and remote files, key release on focus
//! loss, the keys menu, and remote mouse drags.

use super::*;

#[gpui::test]
fn rdp_view_offers_dropped_files_and_saves_remote_ones(cx: &mut TestAppContext) {
    use protocol_api::{EngineFactory, FrameBuffer, RenderSignal, SessionSurface};
    use session_manager::OpenSession;
    use session_manager::testing::{MockBehavior, MockFactory};

    let (h, cx) = Harness::new(cx, "rdp-files");
    let state = h.state.clone();
    // An RDP-like session (frame surface) driven by the mock engine, which
    // reports file copy-paste and echoes offered files as remote ones.
    let factory = MockFactory::new(MockBehavior::Echo);
    let session = {
        let _guard = h.runtime.enter();
        h.services
            .sessions()
            .open(OpenSession {
                profile_id: domain::ProfileId::new(),
                title: "desktop".into(),
                protocol: Protocol::Rdp,
                kind: domain::SessionKind::Desktop,
                surface: SessionSurface::Frame {
                    frame: Arc::new(std::sync::Mutex::new(FrameBuffer::default())),
                    signal: Arc::new(RenderSignal::default()),
                },
                factory: Arc::clone(&factory) as Arc<dyn EngineFactory>,
            })
            .expect("open")
    };
    let services = h.services.clone();
    wait_until(cx, "file copy-paste ready", |_| {
        services.sessions().file_clipboard(session).is_some()
    });
    state.update(cx, |s, cx| {
        s.workspace.open_tab(h.window_id, session);
        cx.notify();
    });
    cx.run_until_parked();
    let Some(crate::state::SessionView::Rdp(view)) = state.read_with(cx, |s, _| s.existing_view(session))
    else {
        panic!("rdp view not rendered");
    };

    // Dropping files offers them; the engine confirms with a banner.
    let file = h.dir.join("setup.exe");
    std::fs::create_dir_all(&h.dir).expect("dir");
    std::fs::write(&file, b"MZ").expect("write");
    view.update(cx, |v, cx| v.drop_files(std::slice::from_ref(&file), cx));
    wait_until(cx, "offered banner", |cx| {
        view.read_with(cx, |v, _| {
            v.file_banner
                .as_ref()
                .is_some_and(|b| b.text.contains("ready: paste it in the remote session"))
        })
    });

    // The (mock) server now holds files: they can be saved here.
    wait_until(cx, "remote files", |_| {
        services
            .sessions()
            .file_clipboard(session)
            .is_some_and(|s| s.remote.is_some())
    });
    view.update(cx, |v, cx| v.save_remote_files(cx));
    wait_until(cx, "saved banner", |cx| {
        view.read_with(cx, |v, _| {
            v.file_banner
                .as_ref()
                .is_some_and(|b| b.text.starts_with("Saved in "))
        })
    });
    assert!(
        services
            .sessions()
            .snapshot(session)
            .is_some_and(|s| s.status == SessionStatus::Connected)
    );
    h.shutdown();
}

#[gpui::test]
fn rdp_keys_are_released_when_the_window_or_the_view_loses_focus(cx: &mut TestAppContext) {
    let (h, cx) = Harness::new(cx, "rdp-release-keys");
    let frame = Arc::new(std::sync::Mutex::new(protocol_api::FrameBuffer::default()));
    let signal = Arc::new(protocol_api::RenderSignal::default());
    let services = h.services.clone();
    // No session behind the view: inputs are dropped, only the state the
    // view keeps of the server's keys is checked.
    let (view, vcx) = cx.add_window_view(|_, cx| {
        crate::rdp_view::RdpView::new(SessionId::new(), frame, signal, services, cx)
    });
    let alt = gpui::Modifiers {
        alt: true,
        ..gpui::Modifiers::default()
    };
    let activate = |vcx: &mut VisualTestContext| {
        vcx.update(|window, _| window.activate_window());
        vcx.run_until_parked();
    };
    let focus = |vcx: &mut VisualTestContext| {
        let handle = view.read_with(vcx, |v, cx| v.focus_handle(cx));
        vcx.update(|window, _| window.focus(&handle));
        vcx.run_until_parked();
    };

    // Alt+Tab: Alt reaches the view, then the window is deactivated and the
    // Alt release goes to another application.
    activate(vcx);
    focus(vcx);
    vcx.simulate_modifiers_change(alt);
    assert!(view.read_with(vcx, |v, _| v.held_modifiers().alt));
    vcx.deactivate_window();
    vcx.run_until_parked();
    assert_eq!(
        view.read_with(vcx, |v, _| v.held_modifiers()),
        gpui::Modifiers::default()
    );

    // Focus moving to another view (another tab) releases them as well.
    activate(vcx);
    focus(vcx);
    vcx.simulate_modifiers_change(alt);
    assert!(view.read_with(vcx, |v, _| v.held_modifiers().alt));
    let other = vcx.update(|_, cx| cx.focus_handle());
    vcx.update(|window, _| window.focus(&other));
    vcx.run_until_parked();
    assert_eq!(
        view.read_with(vcx, |v, _| v.held_modifiers()),
        gpui::Modifiers::default()
    );
    h.shutdown();
}

#[gpui::test]
fn dropping_files_on_a_session_without_file_copy_explains_why(cx: &mut TestAppContext) {
    let (h, cx) = Harness::new(cx, "rdp-files-off");
    let (state, root) = (h.state.clone(), h.root.clone());
    let profile = h.create_ssh_profile(cx, "saved-test-secret");
    root.update(cx, |r, cx| r.connect(profile.clone(), cx));
    let session = h.wait_refused_session(cx);
    // A terminal session has no RDP view; build one directly over the
    // failed session to check the message.
    let frame = Arc::new(std::sync::Mutex::new(protocol_api::FrameBuffer::default()));
    let signal = Arc::new(protocol_api::RenderSignal::default());
    let services = h.services.clone();
    let view = cx.new(|cx| crate::rdp_view::RdpView::new(session, frame, signal, services, cx));
    view.update(cx, |v, cx| v.drop_files(&[h.dir.join("a.exe")], cx));
    let text = view.read_with(cx, |v, _| v.file_banner.clone().expect("banner").text);
    assert!(text.contains("Connect the session"), "{text}");
    assert!(state.read_with(cx, |s, _| s.sessions.len()) == 1);
    h.shutdown();
}

/// Opens a mock session in a new tab of the window and waits until the
/// interface shows it as connected.
fn open_mock_session(
    h: &Harness,
    cx: &mut VisualTestContext,
    protocol: Protocol,
) -> (SessionId, Arc<session_manager::testing::MockStats>) {
    use protocol_api::{EngineFactory, FrameBuffer, RenderSignal, SessionSurface};
    use session_manager::testing::{MockBehavior, MockFactory};

    let factory = MockFactory::new(MockBehavior::Echo);
    let (kind, surface) = match protocol {
        Protocol::Ssh | Protocol::Local => (domain::SessionKind::Terminal, factory.surface()),
        Protocol::Rdp => (
            domain::SessionKind::Desktop,
            SessionSurface::Frame {
                frame: Arc::new(std::sync::Mutex::new(FrameBuffer::default())),
                signal: Arc::new(RenderSignal::default()),
            },
        ),
        Protocol::Ftp => (
            domain::SessionKind::Files,
            SessionSurface::Files {
                files: protocol_api::FileSlot::new(),
            },
        ),
    };
    let session = {
        let _guard = h.runtime.enter();
        h.services
            .sessions()
            .open(session_manager::OpenSession {
                profile_id: domain::ProfileId::new(),
                title: "A remote computer with a long name".into(),
                protocol,
                kind,
                surface,
                factory: Arc::clone(&factory) as Arc<dyn EngineFactory>,
            })
            .expect("open")
    };
    wait_status(h, cx, session, &SessionStatus::Connected);
    h.root.update(cx, |r, cx| r.activate(session, cx));
    cx.run_until_parked();
    (session, Arc::clone(&factory.stats))
}

/// Press or release of a key, as received by the engine.
fn rdp_key(scancode: u8, extended: bool, down: bool) -> protocol_api::RdpInput {
    protocol_api::RdpInput::Key {
        scancode,
        extended,
        down,
    }
}

#[gpui::test]
fn keys_button_is_shown_only_for_a_connected_remote_desktop(cx: &mut TestAppContext) {
    let (h, cx) = Harness::new(cx, "keys-button");
    let root = h.root.clone();
    cx.simulate_resize(size(px(720.0), px(480.0)));
    root.update(cx, |r, cx| r.toggle_sidebar(cx));
    cx.run_until_parked();
    assert!(cx.debug_bounds("send-keys").is_none(), "no session");
    let (ssh, _) = open_mock_session(&h, cx, Protocol::Ssh);
    assert!(cx.debug_bounds("send-keys").is_none(), "SSH session");
    let (rdp, stats) = open_mock_session(&h, cx, Protocol::Rdp);
    let button = cx.debug_bounds("send-keys").expect("button").center();
    let menu_open = |cx: &mut VisualTestContext| root.read_with(cx, |r, _| r.keys_menu);
    // GPUI keeps the bounds of elements that are no longer drawn: clicking
    // at the place of the button tells whether it is there.
    let click_button = |cx: &mut VisualTestContext| {
        cx.simulate_click(button, gpui::Modifiers::default());
        cx.run_until_parked();
        menu_open(cx)
    };
    assert_eq!(click_button(cx), Some(rdp));
    assert!(cx.debug_bounds("keys-menu").is_some());

    // A second click on the button closes it, like a click outside.
    assert_eq!(click_button(cx), None);
    assert_eq!(click_button(cx), Some(rdp));
    cx.simulate_click(gpui::point(px(200.0), px(460.0)), gpui::Modifiers::default());
    cx.run_until_parked();
    assert_eq!(menu_open(cx), None);

    // Opening a menu closes the other one, both ways.
    assert_eq!(click_button(cx), Some(rdp));
    root.update(cx, |r, cx| {
        r.open_session_menu(rdp, gpui::point(px(300.0), px(60.0)), cx)
    });
    cx.run_until_parked();
    assert!(root.read_with(cx, |r, _| r.keys_menu.is_none() && r.session_menu.is_some()));
    assert_eq!(click_button(cx), Some(rdp));
    assert!(root.read_with(cx, |r, _| r.session_menu.is_none()));

    // A dialog closes it too.
    root.update(cx, |r, cx| {
        r.dialog = Some(Dialog::Quit);
        cx.notify();
    });
    cx.run_until_parked();
    assert_eq!(menu_open(cx), None);
    root.update(cx, |r, cx| {
        r.dialog = None;
        cx.notify();
    });
    cx.run_until_parked();

    // Another tab: the menu is closed and stays so on the way back.
    assert_eq!(click_button(cx), Some(rdp));
    root.update(cx, |r, cx| r.activate(ssh, cx));
    cx.run_until_parked();
    assert_eq!(menu_open(cx), None);
    assert_eq!(click_button(cx), None, "no button over a terminal");
    root.update(cx, |r, cx| r.activate(rdp, cx));
    cx.run_until_parked();
    assert_eq!(menu_open(cx), None);

    // Disconnected, then connected again: the same.
    assert_eq!(click_button(cx), Some(rdp));
    h.services.sessions().disconnect(rdp).expect("disconnect");
    wait_status(&h, cx, rdp, &SessionStatus::Disconnected);
    cx.run_until_parked();
    assert_eq!(menu_open(cx), None);
    assert_eq!(click_button(cx), None, "no button when disconnected");
    h.services.sessions().reconnect(rdp).expect("reconnect");
    wait_status(&h, cx, rdp, &SessionStatus::Connected);
    cx.run_until_parked();
    assert_eq!(menu_open(cx), None);

    // Closed while the menu is open.
    assert_eq!(click_button(cx), Some(rdp));
    h.state.update(cx, |s, cx| s.close_session(rdp, cx));
    wait_until(cx, "session removed", |cx| {
        h.state.read_with(cx, |s, _| s.session(rdp).is_none())
    });
    cx.run_until_parked();
    assert_eq!(menu_open(cx), None);
    assert_eq!(click_button(cx), None, "no button without a session");
    assert!(
        stats
            .rdp_inputs
            .lock()
            .expect("inputs")
            .iter()
            .all(|i| !matches!(i, protocol_api::RdpInput::Key { .. })),
        "the menu alone sends no key"
    );
    h.shutdown();
}

#[gpui::test]
fn keys_button_stays_inside_a_small_window_full_of_tabs(cx: &mut TestAppContext) {
    let (h, cx) = Harness::new(cx, "keys-small");
    cx.simulate_resize(size(px(720.0), px(480.0)));
    open_mock_session(&h, cx, Protocol::Rdp);
    let alone = cx.debug_bounds("send-keys").expect("button");
    for _ in 0..7 {
        open_mock_session(&h, cx, Protocol::Rdp);
    }
    // The tabs scroll; they neither move the button nor change its size.
    let crowded = cx.debug_bounds("send-keys").expect("button");
    assert_eq!(alone, crowded);
    assert!(crowded.right() <= px(720.0) && crowded.bottom() <= px(36.0));

    // The whole menu fits, and every entry can be clicked.
    click_inside(cx, "send-keys");
    let menu = cx.debug_bounds("keys-menu").expect("menu");
    assert!(
        menu.top() >= px(36.0) && menu.bottom() <= px(480.0) && menu.right() <= px(720.0),
        "{menu:?}"
    );
    let last = cx.debug_bounds("keys-print-screen").expect("last entry");
    assert!(last.bottom() <= menu.bottom());
    h.shutdown();
}

#[gpui::test]
fn keys_menu_sends_the_combination_and_gives_the_focus_back(cx: &mut TestAppContext) {
    use protocol_api::RdpInput;

    let (h, cx) = Harness::new(cx, "keys-send");
    cx.simulate_resize(size(px(720.0), px(480.0)));
    cx.update(|window, _| window.activate_window());
    let (session, stats) = open_mock_session(&h, cx, Protocol::Rdp);
    let Some(crate::state::SessionView::Rdp(view)) = h.state.read_with(cx, |s, _| s.existing_view(session))
    else {
        panic!("rdp view not rendered");
    };
    let focused =
        |cx: &mut VisualTestContext| cx.update(|window, cx| view.focus_handle(cx).is_focused(window));
    let received = |count: usize, cx: &mut VisualTestContext| {
        wait_until(cx, "inputs", |_| {
            stats.rdp_inputs.lock().expect("inputs").len() >= count
        });
        std::mem::take(&mut *stats.rdp_inputs.lock().expect("inputs"))
    };
    assert!(focused(cx));

    // A modifier held when the menu opens is released by the view, which
    // loses the focus, before anything is chosen.
    cx.simulate_modifiers_change(gpui::Modifiers {
        shift: true,
        ..gpui::Modifiers::default()
    });
    click_inside(cx, "send-keys");
    assert!(!focused(cx));
    let before = received(2, cx);
    assert_eq!(before[0], rdp_key(0x2A, false, true));
    assert!(before[1..].iter().all(|i| *i == RdpInput::ReleaseAll));
    assert!(before.len() >= 2);
    // Every input sent before the choice arrived.
    std::thread::sleep(Duration::from_millis(50));
    stats.rdp_inputs.lock().expect("inputs").clear();

    click_inside(cx, "keys-ctrl-alt-del");
    let expected = vec![
        RdpInput::ReleaseAll,
        rdp_key(0x1D, false, true),
        rdp_key(0x38, false, true),
        rdp_key(0x53, true, true),
        rdp_key(0x53, true, false),
        rdp_key(0x38, false, false),
        rdp_key(0x1D, false, false),
        RdpInput::ReleaseAll,
    ];
    assert_eq!(received(expected.len(), cx), expected);
    assert!(h.root.read_with(cx, |r, _| r.keys_menu.is_none()));
    assert!(focused(cx), "the remote desktop has the keyboard again");

    // The same entries in the actions menu of the session. Its list
    // scrolls: the menu fits in the smallest window.
    h.root.update(cx, |r, cx| {
        r.open_session_menu(session, gpui::point(px(300.0), px(20.0)), cx)
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("menu-keys-win").is_none());
    click_inside(cx, "menu-keys");
    let menu = cx.debug_bounds("session-menu").expect("menu");
    assert!(menu.top() >= px(0.0) && menu.bottom() <= px(480.0), "{menu:?}");
    click_inside(cx, "menu-keys-win");
    let expected = vec![
        RdpInput::ReleaseAll,
        rdp_key(0x5B, true, true),
        rdp_key(0x5B, true, false),
        RdpInput::ReleaseAll,
    ];
    assert_eq!(received(expected.len(), cx), expected);
    assert!(h.root.read_with(cx, |r, _| r.session_menu.is_none()));
    assert!(focused(cx));

    // A session that is not the active tab does not offer the keys.
    let (other, _) = open_mock_session(&h, cx, Protocol::Rdp);
    assert_eq!(h.active_tab(cx), Some(other));
    assert_eq!(h.root.read_with(cx, |r, cx| r.keys_target(cx)), Some(other));
    h.shutdown();
}

#[gpui::test]
fn keys_refused_by_a_busy_session_are_released_later(cx: &mut TestAppContext) {
    use protocol_api::{ENGINE_COMMAND_CAPACITY, EngineCommand, RdpInput};

    let (h, cx) = Harness::new(cx, "keys-busy");
    let (session, stats) = open_mock_session(&h, cx, Protocol::Rdp);
    click_inside(cx, "send-keys");
    std::thread::sleep(Duration::from_millis(50));
    stats.rdp_inputs.lock().expect("inputs").clear();

    // Both Tokio workers are blocked: nothing empties the session's queue.
    let (started_tx, started) = std::sync::mpsc::channel();
    let mut gates = Vec::new();
    for _ in 0..2 {
        let (gate, wait) = std::sync::mpsc::channel::<()>();
        let started_tx = started_tx.clone();
        gates.push(gate);
        h.runtime.spawn(async move {
            let _ = started_tx.send(());
            let _ = wait.recv();
        });
    }
    for _ in 0..2 {
        started
            .recv_timeout(Duration::from_secs(5))
            .expect("worker blocked");
    }
    // Room for `ReleaseAll`, Ctrl and Alt only.
    for _ in 0..ENGINE_COMMAND_CAPACITY - 3 {
        h.services
            .sessions()
            .send(session, EngineCommand::Rdp(RdpInput::MouseMove { x: 1, y: 1 }))
            .expect("room");
    }
    click_inside(cx, "keys-ctrl-alt-del");
    let notices = h.state.read_with(cx, |s, _| s.notices.clone());
    assert!(
        notices
            .iter()
            .any(|n| n.level == NoticeLevel::Error && n.text.contains("Could not send Ctrl+Alt+Del")),
        "{notices:?}"
    );
    assert!(h.root.read_with(cx, |r, _| r.keys_menu.is_none()));

    // Still full at the first retry; released once the queue has room.
    cx.executor().advance_clock(Duration::from_millis(150));
    cx.run_until_parked();
    drop(gates);
    wait_until(cx, "keys released", |cx| {
        cx.executor().advance_clock(Duration::from_millis(100));
        stats.rdp_inputs.lock().expect("inputs").last() == Some(&RdpInput::ReleaseAll)
    });
    let keys: Vec<RdpInput> = stats
        .rdp_inputs
        .lock()
        .expect("inputs")
        .iter()
        .filter(|i| !matches!(i, RdpInput::MouseMove { .. }))
        .cloned()
        .collect();
    assert_eq!(
        keys[..4],
        [
            RdpInput::ReleaseAll,
            rdp_key(0x1D, false, true),
            rdp_key(0x38, false, true),
            RdpInput::ReleaseAll,
        ]
    );
    assert!(keys[4..].iter().all(|i| *i == RdpInput::ReleaseAll));
    h.shutdown();
}

#[gpui::test]
fn a_remote_drag_ends_when_released_over_a_notice(cx: &mut TestAppContext) {
    use protocol_api::{MouseButton as Button, RdpInput, SessionSurface};

    let (h, cx) = Harness::new(cx, "rdp-drag");
    cx.simulate_resize(size(px(1000.0), px(700.0)));
    let (session, stats) = open_mock_session(&h, cx, Protocol::Rdp);
    let Some(SessionSurface::Frame { frame, .. }) = h.services.sessions().surface(session) else {
        panic!("no frame");
    };
    frame.lock().expect("frame").resize(800, 600).expect("size");
    h.state.update(cx, |s, cx| {
        s.notify_user(NoticeLevel::Error, "Something happened.", cx);
    });
    let view = h.state.read_with(cx, |s, _| s.existing_view(session));
    let Some(crate::state::SessionView::Rdp(view)) = view else {
        panic!("no view");
    };
    view.update(cx, |_, cx| cx.notify());
    cx.run_until_parked();

    let buttons = |stats: &session_manager::testing::MockStats| -> Vec<(Button, bool)> {
        let inputs = stats.rdp_inputs.lock().expect("inputs");
        let button = |i: &RdpInput| match i {
            RdpInput::MouseButton { button, down, .. } => Some((*button, *down)),
            _ => None,
        };
        inputs.iter().filter_map(button).collect()
    };
    let none = gpui::Modifiers::default();
    let desktop = gpui::point(px(600.0), px(300.0));
    let notice = gpui::point(px(800.0), px(670.0));
    // Over the notice alone, nothing reaches the remote desktop.
    cx.simulate_click(notice, none);
    cx.simulate_mouse_down(desktop, gpui::MouseButton::Left, none);
    cx.simulate_mouse_move(notice, gpui::MouseButton::Left, none);
    cx.simulate_mouse_up(notice, gpui::MouseButton::Left, none);
    wait_until(cx, "button released", |_| buttons(&stats).len() == 2);
    assert_eq!(buttons(&stats), [(Button::Left, true), (Button::Left, false)]);
    h.shutdown();
}

#[gpui::test]
fn a_remote_desktop_in_full_screen_fills_the_window(cx: &mut TestAppContext) {
    use protocol_api::RdpInput;

    let (h, cx) = Harness::new(cx, "rdp-full-screen");
    let root = h.root.clone();
    cx.simulate_resize(size(px(720.0), px(480.0)));
    cx.update(|window, _| window.activate_window());
    let (ssh, _) = open_mock_session(&h, cx, Protocol::Ssh);
    let (rdp, stats) = open_mock_session(&h, cx, Protocol::Rdp);
    let sidebar_open = root.read_with(cx, |r, _| r.sidebar_open);
    let scale = cx.update(|window, _| window.scale_factor());
    let whole = ((720.0 * scale) as u32, (480.0 * scale) as u32);
    // A desktop as large as the window, so that every point maps to it.
    let Some(protocol_api::SessionSurface::Frame { frame, .. }) = h.services.sessions().surface(rdp) else {
        panic!("no frame");
    };
    frame
        .lock()
        .expect("frame")
        .resize(whole.0, whole.1)
        .expect("size");
    let last_size = |cx: &mut VisualTestContext| {
        wait_until(cx, "a resize", |_| {
            !stats.resizes.lock().expect("resizes").is_empty()
        });
        let size = *stats.resizes.lock().expect("resizes").last().expect("size");
        (size.width, size.height)
    };
    let wait_size = |cx: &mut VisualTestContext, done: &dyn Fn((u32, u32)) -> bool| {
        wait_until(cx, "remote size", |_| {
            stats
                .resizes
                .lock()
                .expect("resizes")
                .last()
                .is_some_and(|s| done((s.width, s.height)))
        });
    };
    let windowed = last_size(cx);
    assert!(windowed.0 < whole.0 && windowed.1 < whole.1, "{windowed:?}");
    let full_screen =
        |cx: &mut VisualTestContext| cx.update(|window, cx| root.read(cx).full_screen_session(window, cx));
    assert_eq!(full_screen(cx), None);

    // Full screen while the desktop does not hold the keyboard (as after a
    // click on ⛶): no tabs, no sidebar, the remote resolution follows the
    // whole window, and the keyboard goes back to the desktop.
    cx.update(|window, _| window.blur());
    cx.run_until_parked();
    cx.simulate_keystrokes("ctrl-alt-enter");
    assert_eq!(full_screen(cx), Some(rdp));
    wait_size(cx, &|s| s == whole);
    assert!(cx.debug_bounds("full-screen-bar").is_none());
    assert_eq!(
        root.read_with(cx, |r, _| r.sidebar_open),
        sidebar_open,
        "layout kept"
    );
    // Ctrl+Alt+B does not bring the sidebar over the desktop.
    cx.simulate_keystrokes("ctrl-alt-b");
    assert_eq!(root.read_with(cx, |r, _| r.sidebar_open), sidebar_open);

    // Keys and clicks go to the remote desktop while the bar is hidden.
    let none = gpui::Modifiers::default();
    stats.rdp_inputs.lock().expect("inputs").clear();
    cx.simulate_keystrokes("a");
    cx.simulate_click(gpui::point(px(360.0), px(10.0)), none);
    wait_until(cx, "inputs", |_| {
        let inputs = stats.rdp_inputs.lock().expect("inputs");
        inputs.contains(&RdpInput::Unicode {
            code: u16::from(b'a'),
            down: true,
        }) && inputs
            .iter()
            .any(|i| matches!(i, RdpInput::MouseButton { down: false, .. }))
    });

    // The bar appears at the top edge, stays over itself and hides below.
    let bar = |cx: &mut VisualTestContext| root.read_with(cx, |r, _| r.full_screen_bar);
    let move_to = |cx: &mut VisualTestContext, y: f32| {
        cx.simulate_mouse_move(gpui::point(px(360.0), px(y)), None, none);
        cx.run_until_parked();
    };
    move_to(cx, 200.0);
    assert!(!bar(cx));
    move_to(cx, 1.0);
    assert!(bar(cx));
    let drawn = cx.debug_bounds("full-screen-bar").expect("bar");
    assert_eq!(drawn.top(), px(0.0));
    assert_eq!(drawn.size.width, px(720.0));
    move_to(cx, 45.0);
    assert!(bar(cx), "no flicker just below the bar");
    move_to(cx, 200.0);
    assert!(!bar(cx));
    // A drag on the desktop does not open it.
    cx.simulate_mouse_move(gpui::point(px(360.0), px(1.0)), gpui::MouseButton::Left, none);
    cx.run_until_parked();
    assert!(!bar(cx));
    // The bar does not change the remote size, which is sent once.
    let sizes = stats.resizes.lock().expect("resizes").clone();
    assert!(sizes.windows(2).all(|w| w[0] != w[1]), "{sizes:?}");
    assert_eq!(sizes.iter().filter(|s| (s.width, s.height) == whole).count(), 1);

    // A click on the bar keeps the keyboard with the desktop; its button
    // leaves full screen and gives back the previous layout.
    move_to(cx, 1.0);
    let Some(crate::state::SessionView::Rdp(view)) = h.state.read_with(cx, |s, _| s.existing_view(rdp))
    else {
        panic!("rdp view not rendered");
    };
    let label = cx.debug_bounds("full-screen-bar").expect("bar");
    cx.simulate_click(gpui::point(label.left() + px(40.0), label.center().y), none);
    assert!(cx.update(|window, cx| view.focus_handle(cx).is_focused(window)));
    click_inside(cx, "full-screen-exit");
    assert_eq!(full_screen(cx), None);
    assert!(!cx.update(|window, _| window.is_fullscreen()));
    assert!(!bar(cx));
    assert_eq!(root.read_with(cx, |r, _| r.sidebar_open), sidebar_open);
    wait_size(cx, &|s| s == windowed);

    // Other tabs keep the tab bar in full screen.
    root.update(cx, |r, cx| r.activate(ssh, cx));
    cx.run_until_parked();
    cx.simulate_keystrokes("ctrl-alt-enter");
    assert!(cx.update(|window, _| window.is_fullscreen()));
    assert_eq!(full_screen(cx), None);
    // Back on the desktop: it fills the window again, and the bar's
    // Disconnect button ends the connection (the tab stays).
    root.update(cx, |r, cx| r.activate(rdp, cx));
    cx.run_until_parked();
    assert_eq!(full_screen(cx), Some(rdp));
    wait_size(cx, &|s| s == whole);
    move_to(cx, 0.0);
    click_inside(cx, "full-screen-disconnect");
    wait_status(&h, cx, rdp, &SessionStatus::Disconnected);
    assert_eq!(h.active_tab(cx), Some(rdp));
    assert!(h.sessions_alive(&[ssh]));
    h.shutdown();
}
