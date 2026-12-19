//! Window layout and tabs: session menu, sidebar, shortcuts, remembered
//! layout, tab reordering and saved workspaces.

use super::*;

#[gpui::test]
fn session_menu_and_status_render_without_header_bar(cx: &mut TestAppContext) {
    let (h, cx) = Harness::new(cx, "session-menu");
    let profile = h.create_ssh_profile(cx, "saved-test-secret");
    h.root.update(cx, |root, cx| root.connect(profile.clone(), cx));
    let session = h.wait_refused_session(cx);

    // The sidebar reports the session of the profile.
    let status = h.state.read_with(cx, |s, _| {
        s.profile_session(profile.id)
            .map(|info| info.snapshot.status.clone())
    });
    assert!(matches!(status, Some(SessionStatus::Failed(_))));

    // The actions menu opens and renders, then closes without touching the
    // session.
    h.root.update(cx, |root, cx| {
        root.open_session_menu(session, gpui::point(gpui::px(100.0), gpui::px(40.0)), cx)
    });
    cx.run_until_parked();
    assert!(h.root.read_with(cx, |r, _| r.session_menu.is_some()));
    h.root.update(cx, |root, cx| {
        root.session_menu = None;
        cx.notify();
    });
    cx.run_until_parked();
    assert!(h.services.sessions().snapshot(session).is_some());

    // Hiding the sidebar gives the window to the session; it stays open.
    h.root.update(cx, |root, cx| root.toggle_sidebar(cx));
    cx.run_until_parked();
    assert!(!h.root.read_with(cx, |r, _| r.sidebar_open));
    assert!(h.services.sessions().snapshot(session).is_some());
    h.root.update(cx, |root, cx| root.toggle_sidebar(cx));
    cx.run_until_parked();
    assert!(h.root.read_with(cx, |r, _| r.sidebar_open));
    h.shutdown();
}

fn is_full_screen(cx: &mut VisualTestContext) -> bool {
    cx.update(|window, _| window.is_fullscreen())
}

#[gpui::test]
fn shortcuts_switch_tabs_and_never_steal_session_keys(cx: &mut TestAppContext) {
    let (h, cx) = Harness::new(cx, "shortcuts");
    let (state, root) = (h.state.clone(), h.root.clone());
    let profile = h.create_ssh_profile(cx, "saved-test-secret");
    root.update(cx, |r, cx| r.connect(profile.clone(), cx));
    let first = h.wait_refused_session(cx);
    root.update(cx, |r, cx| r.connect(profile.clone(), cx));
    wait_until(cx, "second session failure", |cx| {
        state.read_with(cx, |s, _| {
            s.sessions.len() == 2
                && s.sessions
                    .iter()
                    .all(|i| matches!(i.snapshot.status, SessionStatus::Failed(_)))
        })
    });
    let second = state.read_with(cx, |s, _| s.sessions[1].snapshot.id);
    let sessions = [first, second];
    cx.run_until_parked();
    assert_eq!(h.active_tab(cx), Some(second));

    // The terminal of the active session has the keyboard.
    let Some(crate::state::SessionView::Terminal(terminal)) =
        state.read_with(cx, |s, _| s.existing_view(second))
    else {
        panic!("terminal view not rendered");
    };
    assert!(cx.update(|window, cx| terminal.focus_handle(cx).is_focused(window)));

    // Ctrl+Tab and F11 stay with the session (remote applications use them).
    cx.simulate_keystrokes("ctrl-tab");
    assert_eq!(h.active_tab(cx), Some(second));
    cx.simulate_keystrokes("ctrl-shift-tab");
    assert_eq!(h.active_tab(cx), Some(second));
    cx.simulate_keystrokes("f11");
    assert!(!is_full_screen(cx));

    // The Ctrl+Alt alternatives work from inside the session.
    cx.simulate_keystrokes("ctrl-alt-pageup");
    assert_eq!(h.active_tab(cx), Some(first));
    cx.simulate_keystrokes("ctrl-alt-pagedown");
    assert_eq!(h.active_tab(cx), Some(second));
    cx.simulate_keystrokes("ctrl-alt-pagedown");
    assert_eq!(h.active_tab(cx), Some(first), "wraps around");
    cx.simulate_keystrokes("ctrl-alt-b");
    assert!(!root.read_with(cx, |r, _| r.sidebar_open));
    assert!(h.sessions_alive(&sessions));
    cx.simulate_keystrokes("ctrl-alt-b");
    assert!(root.read_with(cx, |r, _| r.sidebar_open));
    cx.simulate_keystrokes("ctrl-alt-enter");
    assert!(is_full_screen(cx));
    assert!(h.sessions_alive(&sessions));
    cx.simulate_keystrokes("ctrl-alt-enter");
    assert!(!is_full_screen(cx));

    // Outside a session (here in the search field) Ctrl+Tab and F11 work.
    focus_search(&root, cx);
    cx.simulate_keystrokes("ctrl-tab");
    assert_eq!(h.active_tab(cx), Some(second));
    focus_search(&root, cx);
    cx.simulate_keystrokes("ctrl-shift-tab");
    assert_eq!(h.active_tab(cx), Some(first));
    focus_search(&root, cx);
    cx.simulate_keystrokes("f11");
    assert!(is_full_screen(cx));
    cx.dispatch_action(ToggleFullScreen);
    cx.run_until_parked();
    assert!(!is_full_screen(cx));
    cx.dispatch_action(ToggleSidebar);
    cx.run_until_parked();
    assert!(!root.read_with(cx, |r, _| r.sidebar_open));
    // With the sidebar (and its focused field) hidden, the shortcuts still
    // reach the window.
    cx.simulate_keystrokes("ctrl-alt-b");
    assert!(root.read_with(cx, |r, _| r.sidebar_open));

    // Tab shortcuts do nothing while a dialog is open.
    root.update(cx, |r, cx| {
        r.dialog = Some(Dialog::CloseSession(first));
        cx.notify();
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("ctrl-alt-pagedown");
    assert_eq!(h.active_tab(cx), Some(first));
    root.update(cx, |r, cx| {
        r.dialog = None;
        cx.notify();
    });

    // Full screen from the session menu path keeps every session.
    cx.update(|window, cx| root.update(cx, |r, cx| r.toggle_full_screen(window, cx)));
    assert!(is_full_screen(cx));
    cx.update(|window, cx| root.update(cx, |r, cx| r.toggle_full_screen(window, cx)));
    assert!(h.sessions_alive(&sessions));
    assert_eq!(state.read_with(cx, |s, _| s.sessions.len()), 2);
    h.shutdown();
}

#[gpui::test]
fn layout_is_restored_and_saved_after_changes(cx: &mut TestAppContext) {
    let name = "layout";
    let dir = harness_dir(name);
    std::fs::create_dir_all(&dir).expect("dir");
    let path = UiPrefs::path_in(&dir);
    let _ = std::fs::remove_file(&path);
    let kept = GroupId::new();
    let gone = GroupId::new();
    let prefs = UiPrefs {
        sidebar_open: false,
        collapsed_groups: vec![kept, gone],
        ungrouped_collapsed: true,
        window: None,
        ..UiPrefs::default()
    };
    let (h, cx) = Harness::with_layout(
        cx,
        name,
        Some(LayoutPrefs {
            prefs,
            path: Some(path.clone()),
        }),
    );
    let (state, root) = (h.state.clone(), h.root.clone());

    // Restored at start-up.
    assert!(!root.read_with(cx, |r, _| r.sidebar_open));
    assert!(state.read_with(cx, |s, _| s.is_group_collapsed(Some(kept))
        && s.is_group_collapsed(Some(gone))
        && s.is_group_collapsed(None)));

    // Groups that no longer exist are forgotten once the catalog loads.
    h.add_group(cx, kept, "Kept");
    assert_eq!(
        state.read_with(cx, |s, _| s.layout_prefs().collapsed_groups.clone()),
        vec![kept]
    );
    assert!(!state.read_with(cx, |s, _| s.is_group_collapsed(Some(gone))));

    // Changes update the remembered layout.
    cx.dispatch_action(ToggleSidebar);
    cx.run_until_parked();
    assert!(root.read_with(cx, |r, _| r.sidebar_open));
    state.update(cx, |s, cx| {
        s.toggle_group(Some(kept), cx);
        s.toggle_group(None, cx);
    });
    cx.simulate_resize(size(px(1000.0), px(700.0)));
    cx.run_until_parked();
    let expected = state.read_with(cx, |s, _| s.layout_prefs().clone());
    assert!(expected.sidebar_open);
    assert!(expected.collapsed_groups.is_empty());
    assert!(!expected.ungrouped_collapsed);
    let window = expected.window.expect("window placement");
    assert_eq!((window.width, window.height), (1000.0, 700.0));
    assert_eq!(window.mode, WindowMode::Windowed);

    // The file is written after a short delay, off the UI thread.
    assert!(!path.exists());
    cx.executor().advance_clock(Duration::from_secs(1));
    wait_until(cx, "layout saved", |_| {
        path.exists() && UiPrefs::load(&path) == expected
    });

    // A window that is not the main one does not change the placement.
    let other = WindowId(u64::MAX);
    let placement = WindowPlacement {
        x: 0.0,
        y: 0.0,
        width: 900.0,
        height: 600.0,
        mode: WindowMode::Windowed,
    };
    state.update(cx, |s, cx| s.remember_window(other, placement, cx));
    assert_eq!(state.read_with(cx, |s, _| s.layout_prefs().window), Some(window));
    h.shutdown();
}

#[gpui::test]
fn tabs_are_reordered_by_dragging_without_touching_sessions(cx: &mut TestAppContext) {
    let (h, cx) = Harness::new(cx, "tab-drag");
    let (state, root) = (h.state.clone(), h.root.clone());
    let profiles: Vec<ConnectionProfile> = ["a", "b", "c"]
        .iter()
        .map(|name| h.add_closed_profile(cx, name, "saved-test-secret"))
        .collect();
    for profile in &profiles {
        root.update(cx, |r, cx| r.connect(profile.clone(), cx));
        let count = state.read_with(cx, |s, _| s.sessions.len()) + 1;
        wait_until(cx, "session opened", |cx| {
            state.read_with(cx, |s, _| s.sessions.len() == count)
        });
    }
    cx.run_until_parked();
    let ids: Vec<_> = profiles.iter().map(|p| p.id).collect();
    assert_eq!(h.tab_profiles(cx), ids);
    let sessions: Vec<SessionId> =
        state.read_with(cx, |s, _| s.sessions.iter().map(|i| i.snapshot.id).collect());
    let active = h.active_tab(cx);

    // "a" dropped on "c" (rightwards) lands after it; "c" dropped on "b"
    // (leftwards) lands before it.
    root.update(cx, |r, cx| r.place_tab(sessions[0], 2, cx));
    cx.run_until_parked();
    assert_eq!(h.tab_profiles(cx), vec![ids[1], ids[2], ids[0]]);
    root.update(cx, |r, cx| r.place_tab(sessions[2], 0, cx));
    cx.run_until_parked();
    assert_eq!(h.tab_profiles(cx), vec![ids[2], ids[1], ids[0]]);
    // Dropped after the last tab.
    root.update(cx, |r, cx| r.place_tab(sessions[2], usize::MAX, cx));
    cx.run_until_parked();
    assert_eq!(h.tab_profiles(cx), vec![ids[1], ids[0], ids[2]]);

    assert_eq!(
        h.active_tab(cx),
        active,
        "reordering never changes the active tab"
    );
    assert!(h.sessions_alive(&sessions));
    assert_eq!(state.read_with(cx, |s, _| s.sessions.len()), 3);
    h.shutdown();
}

#[gpui::test]
fn mixed_workspace_preserves_saved_order_after_prompt_cancellation(cx: &mut TestAppContext) {
    let (h, cx) = Harness::new(cx, "mixed-workspace");
    let a = h.add_closed_profile(cx, "a", "saved-test-secret");
    let b = h.add_closed_profile(cx, "b", "saved-test-secret");
    let prompt = h.add_closed_profile(cx, "prompt", "");
    let c = h.add_closed_profile(cx, "c", "saved-test-secret");
    h.root.update(cx, |r, cx| r.connect(b.clone(), cx));
    let existing = h.wait_refused_session(cx);
    let workspace = SavedWorkspace::new("Lab", [a.id, b.id, prompt.id, c.id]);
    h.root.update(cx, |r, cx| r.open_saved_workspace(&workspace, cx));
    wait_until(cx, "prompt after existing tab", |cx| {
        h.root
            .read_with(cx, |r, _| matches!(r.dialog, Some(Dialog::Credentials { .. })))
    });
    assert_eq!(h.tab_profiles(cx), vec![a.id, b.id]);
    assert_eq!(h.active_tab(cx), Some(existing));
    h.root.update(cx, |r, cx| r.close_credentials(cx));
    wait_until(cx, "last tab after cancellation", |cx| {
        h.tab_profiles(cx) == [a.id, b.id, c.id]
    });
    assert_eq!(h.services.sessions().len(), 3);
    assert!(h.sessions_alive(&[existing]));

    // Closing a session while another step waits for credentials cannot
    // turn the pending view move into a new connection.
    let again = SavedWorkspace::new("Again", [prompt.id, c.id, b.id, a.id]);
    h.root.update(cx, |r, cx| r.open_saved_workspace(&again, cx));
    wait_until(cx, "first prompt", |cx| {
        h.root
            .read_with(cx, |r, _| matches!(r.dialog, Some(Dialog::Credentials { .. })))
    });
    h.state.update(cx, |s, cx| s.close_session(existing, cx));
    wait_until(cx, "existing tab closed", |cx| h.tab_profiles(cx) == [a.id, c.id]);
    h.root.update(cx, |r, cx| r.close_credentials(cx));
    cx.run_until_parked();
    assert_eq!(h.tab_profiles(cx), [c.id, a.id]);
    assert_eq!(h.services.sessions().len(), 2);
    h.shutdown();
}

#[gpui::test]
fn workspace_limit_is_global_and_requires_consent_before_any_move(cx: &mut TestAppContext) {
    let mut config = AppConfig::default();
    config.limits.max_sessions = 3;
    let (h, cx) = Harness::with_config(cx, "workspace-capacity", None, &config);
    let a = h.add_closed_profile(cx, "a", "saved-test-secret");
    let b = h.add_closed_profile(cx, "b", "saved-test-secret");
    let c = h.add_closed_profile(cx, "c", "");
    let other = h.add_closed_profile(cx, "other", "saved-test-secret");
    h.root.update(cx, |r, cx| r.connect(b.clone(), cx));
    let existing = h.wait_refused_session(cx);
    h.root.update(cx, |r, cx| r.connect(other.clone(), cx));
    wait_until(cx, "both sessions", |cx| h.tab_profiles(cx) == [b.id, other.id]);
    let background = h.active_tab(cx).expect("other tab");
    let window = h.state.update(cx, |s, cx| {
        let window = s.workspace.add_window();
        assert!(s.workspace.move_tab(existing, window));
        assert!(s.workspace.detach(background));
        cx.notify();
        window
    });
    let workspace = SavedWorkspace::new("Lab", [a.id, b.id, c.id]);
    let open = |cx: &mut VisualTestContext| {
        h.root.update(cx, |r, cx| r.open_saved_workspace(&workspace, cx));
        cx.run_until_parked();
        assert!(h.root.read_with(cx, |r, _| matches!(
            r.dialog,
            Some(Dialog::WorkspaceCapacity { .. })
        )));
    };
    let click = |cx: &mut VisualTestContext, selector: &'static str| {
        let bounds = cx.debug_bounds(selector).expect(selector);
        cx.simulate_click(bounds.center(), gpui::Modifiers::default());
        cx.run_until_parked();
    };
    open(cx);
    click(cx, "workspace-limit-cancel");
    assert!(
        h.root
            .read_with(cx, |r, _| r.dialog.is_none() && r.connect_queue.is_empty())
    );
    assert!(h.tab_profiles(cx).is_empty());
    assert_eq!(
        h.state.read_with(cx, |s, _| s.workspace.window_of(existing)),
        Some(window)
    );
    assert_eq!(h.services.sessions().len(), 2);

    open(cx);
    click(cx, "workspace-partial");
    wait_until(cx, "only the first new session fits", |cx| {
        h.tab_profiles(cx) == [a.id, b.id]
    });
    assert!(
        h.root
            .read_with(cx, |r, _| r.dialog.is_none() && r.connect_queue.is_empty())
    );
    assert_eq!(h.active_tab(cx), Some(existing));
    assert_eq!(h.services.sessions().len(), 3);
    assert!(
        h.state
            .read_with(cx, |s, _| s.workspace.detached() == [background])
    );

    // At the limit, no positive action is offered if nothing can be shown.
    let full = SavedWorkspace::new("Full", [c.id]);
    h.root.update(cx, |r, cx| r.open_saved_workspace(&full, cx));
    cx.run_until_parked();
    assert!(h.root.read_with(cx, |r, _| matches!(
        &r.dialog, Some(Dialog::WorkspaceCapacity { plan, .. }) if !plan.can_open()
    )));
    click(cx, "workspace-limit-cancel");
    assert_eq!(h.tab_profiles(cx), [a.id, b.id]);
    assert!(h.sessions_alive(&[existing, background]));
    h.shutdown();
}

#[gpui::test]
fn saved_workspace_reconnects_its_connections_in_order(cx: &mut TestAppContext) {
    let (h, cx) = Harness::new(cx, "workspaces");
    let (state, root) = (h.state.clone(), h.root.clone());
    let a = h.add_closed_profile(cx, "a", "saved-test-secret");
    let b = h.add_closed_profile(cx, "b", "");
    let c = h.add_closed_profile(cx, "c", "saved-test-secret");

    // Nothing to save while the window has no tab.
    root.update(cx, |r, cx| r.open_workspace_dialog(None, cx));
    assert!(root.read_with(cx, |r, _| r.dialog.is_none()));

    let workspace = SavedWorkspace::new("Lab", [c.id, b.id, a.id]);
    h.runtime
        .block_on(h.services.save_workspace(workspace.clone()))
        .expect("save workspace");
    h.reload(cx);
    cx.run_until_parked();

    // Opening connects "c" (saved password), then stops at the credential
    // prompt of "b"; "a" waits in the queue.
    root.update(cx, |r, cx| r.open_saved_workspace(&workspace, cx));
    wait_until(cx, "credentials dialog for b", |cx| {
        root.read_with(
            cx,
            |r, _| matches!(&r.dialog, Some(Dialog::Credentials { profile, .. }) if profile.id == b.id),
        )
    });
    assert_eq!(state.read_with(cx, |s, _| s.sessions.len()), 1);
    assert_eq!(root.read_with(cx, |r, _| r.connect_queue.len()), 1);

    let secret = root.read_with(cx, |r, _| match &r.dialog {
        Some(Dialog::Credentials { secret, .. }) => secret.clone(),
        _ => unreachable!(),
    });
    secret.update(cx, |i, cx| i.set_text("typed", cx));
    root.update(cx, |r, cx| r.submit_credentials(cx));
    wait_until(cx, "three sessions", |cx| {
        state.read_with(cx, |s, _| s.sessions.len() == 3)
    });
    cx.run_until_parked();
    assert_eq!(h.tab_profiles(cx), vec![c.id, b.id, a.id]);
    assert!(root.read_with(cx, |r, _| r.connect_queue.is_empty()));

    // Opening it again reuses the open sessions (no duplicate).
    root.update(cx, |r, cx| r.open_saved_workspace(&workspace, cx));
    cx.run_until_parked();
    assert_eq!(state.read_with(cx, |s, _| s.sessions.len()), 3);
    assert!(root.read_with(cx, |r, _| r.dialog.is_none()));

    // Save the tabs as a new workspace through the dialog.
    root.update(cx, |r, cx| r.open_workspace_dialog(None, cx));
    let input = root.read_with(cx, |r, _| match &r.dialog {
        Some(Dialog::WorkspaceName { name, .. }) => name.clone(),
        _ => panic!("workspace dialog not open"),
    });
    // Duplicate names are refused.
    input.update(cx, |i, cx| i.set_text("lab", cx));
    root.update(cx, |r, cx| r.submit_workspace_dialog(cx));
    assert!(root.read_with(cx, |r, _| matches!(
        &r.dialog,
        Some(Dialog::WorkspaceName { error: Some(_), .. })
    )));
    input.update(cx, |i, cx| i.set_text("Morning", cx));
    root.update(cx, |r, cx| r.submit_workspace_dialog(cx));
    wait_until(cx, "workspace saved", |cx| {
        state.read_with(cx, |s, _| s.catalog.workspaces.len() == 2)
    });
    let saved = state.read_with(cx, |s, _| {
        s.catalog
            .workspaces
            .iter()
            .find(|w| w.name == "Morning")
            .cloned()
            .expect("saved")
    });
    assert_eq!(saved.profiles, vec![c.id, b.id, a.id]);

    // A cancelled credential prompt lets the next connection start.
    let sessions: Vec<SessionId> =
        state.read_with(cx, |s, _| s.sessions.iter().map(|i| i.snapshot.id).collect());
    for id in sessions {
        state.update(cx, |s, cx| s.close_session(id, cx));
    }
    wait_until(cx, "sessions closed", |cx| {
        state.read_with(cx, |s, _| s.sessions.is_empty())
    });
    root.update(cx, |r, cx| r.open_saved_workspace(&workspace, cx));
    wait_until(cx, "credentials dialog again", |cx| {
        root.read_with(cx, |r, _| matches!(r.dialog, Some(Dialog::Credentials { .. })))
    });
    root.update(cx, |r, cx| {
        r.dialog = None;
        r.connect_step_done(cx);
    });
    wait_until(cx, "remaining connection started", |cx| {
        state.read_with(cx, |s, _| s.sessions.len() == 2)
    });
    assert_eq!(h.tab_profiles(cx), vec![c.id, a.id]);

    // Deleting a workspace keeps its connections and sessions.
    root.update(cx, |r, cx| r.delete_workspace(saved.id, cx));
    wait_until(cx, "workspace deleted", |cx| {
        state.read_with(cx, |s, _| s.catalog.workspaces.len() == 1)
    });
    assert_eq!(
        state.read_with(cx, |s, _| (s.catalog.profiles.len(), s.sessions.len())),
        (3, 2)
    );
    h.shutdown();
}
