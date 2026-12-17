//! Quick access: the keyboard launcher (Ctrl+K, arrows, Enter), the recent
//! connections, and the system file dialog of the archive export.

use super::*;
use crate::root::FocusSearch;

/// Profiles the arrow keys move through, by name.
fn launcher_names(root: &Entity<RootView>, cx: &mut VisualTestContext) -> Vec<String> {
    root.read_with(cx, |r, cx| {
        r.launcher_profiles(cx).into_iter().map(|p| p.name).collect()
    })
}

#[gpui::test]
fn the_keyboard_launcher_finds_and_opens_a_connection(cx: &mut TestAppContext) {
    let (h, cx) = Harness::new(cx, "launcher");
    let root = h.root.clone();
    let alpha = h.add_closed_profile(cx, "Alpha srv", "saved-test-secret");
    let beta = h.add_closed_profile(cx, "Beta srv", "saved-test-secret");
    let gamma = h.add_closed_profile(cx, "Gamma box", "saved-test-secret");

    // Ctrl+K shows a hidden sidebar and puts the cursor in the search.
    root.update(cx, |r, cx| r.toggle_sidebar(cx));
    let root_focus = root.read_with(cx, |r, cx| r.focus_handle(cx));
    cx.update(|window, _| window.focus(&root_focus));
    cx.simulate_keystrokes("ctrl-k");
    assert!(root.read_with(cx, |r, _| r.sidebar_open));
    let search = root.read_with(cx, |r, cx| r.search.focus_handle(cx));
    assert!(cx.update(|window, _| search.is_focused(window)));

    // The arrows move through the matches and wrap around.
    cx.simulate_input("srv");
    assert_eq!(launcher_names(&root, cx), ["Alpha srv", "Beta srv"]);
    assert_eq!(root.read_with(cx, |r, cx| r.launcher_index(cx)), None);
    cx.simulate_keystrokes("down down");
    assert_eq!(root.read_with(cx, |r, cx| r.launcher_index(cx)), Some(1));
    cx.simulate_keystrokes("down");
    assert_eq!(root.read_with(cx, |r, cx| r.launcher_index(cx)), Some(0));
    cx.simulate_keystrokes("up");
    assert_eq!(root.read_with(cx, |r, cx| r.launcher_index(cx)), Some(1));
    // Typing again forgets the pick.
    cx.simulate_input(" ");
    assert_eq!(root.read_with(cx, |r, cx| r.launcher_index(cx)), None);
    cx.simulate_keystrokes("backspace down down");

    // Enter opens the picked connection and empties the search.
    cx.simulate_keystrokes("enter");
    h.wait_refused_session(cx);
    let open = |h: &Harness, cx: &mut VisualTestContext, id| {
        h.state.read_with(cx, |s, _| s.profile_session(id).is_some())
    };
    assert!(open(&h, cx, beta.id));
    assert!(!open(&h, cx, alpha.id));
    assert_eq!(
        root.read_with(cx, |r, cx| r.search.read(cx).text().to_owned()),
        ""
    );

    // Without an arrow, Enter opens the first match.
    focus_search(&root, cx);
    cx.simulate_input("gamma");
    cx.simulate_keystrokes("enter");
    let state = h.state.clone();
    wait_until(cx, "gamma opened", |cx| {
        state.read_with(cx, |s, _| s.profile_session(gamma.id).is_some())
    });
    assert!(!open(&h, cx, alpha.id));

    // Enter in an empty search opens nothing.
    focus_search(&root, cx);
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert!(!open(&h, cx, alpha.id));

    // A pick lasts while the field has the focus.
    focus_search(&root, cx);
    cx.simulate_keystrokes("down");
    assert_eq!(root.read_with(cx, |r, cx| r.launcher_index(cx)), Some(0));
    cx.update(|window, _| window.focus(&root_focus));
    cx.run_until_parked();
    assert!(root.read_with(cx, |r, _| r.launcher.is_none()));

    // Ctrl+K leaves an open dialog alone.
    root.update(cx, |r, cx| r.open_transfer(true, cx));
    cx.dispatch_action(FocusSearch);
    assert!(!cx.update(|window, _| search.is_focused(window)));
    // A field focused behind it (a dialog that opened by itself while the
    // user typed) does not start a connection on Enter.
    focus_search(&root, cx);
    cx.simulate_input("alpha");
    cx.simulate_keystrokes("down enter");
    cx.run_until_parked();
    assert!(!open(&h, cx, alpha.id));
    assert!(root.read_with(cx, |r, _| matches!(r.dialog, Some(Dialog::Transfer(_)))));
    h.shutdown();
}

#[gpui::test]
fn recent_connections_come_first_in_the_list_and_the_launcher(cx: &mut TestAppContext) {
    let (h, cx) = Harness::new(cx, "recent");
    let root = h.root.clone();
    let profiles: Vec<ConnectionProfile> = (0..6)
        .map(|i| h.add_profile(cx, &format!("Host {i}"), &format!("h{i}.example.test"), &[], None))
        .collect();
    cx.run_until_parked();
    assert!(cx.debug_bounds("recent-connections").is_none());

    // Two were used: the newest comes first, above the full list.
    let now = time::OffsetDateTime::now_utc();
    h.state.update(cx, |s, cx| {
        for (index, at) in [(4, now), (1, now - time::Duration::hours(1))] {
            let id = profiles[index].id;
            if let Some(p) = s.catalog.profiles.iter_mut().find(|p| p.id == id) {
                p.last_connected_at = Some(at);
            }
        }
        cx.notify();
    });
    cx.run_until_parked();
    let recent: &'static str = Box::leak(format!("recent-{}", profiles[4].id).into_boxed_str());
    let listed: &'static str = Box::leak(format!("profile-{}", profiles[4].id).into_boxed_str());
    let recent_row = cx.debug_bounds(recent).expect("recent row drawn");
    let listed_row = cx.debug_bounds(listed).expect("listed row drawn");
    assert!(recent_row.origin.y < listed_row.origin.y);
    let names = launcher_names(&root, cx);
    assert_eq!(names[..3], ["Host 4", "Host 1", "Host 0"]);
    assert_eq!(names.len(), 8);

    // The first arrow press picks the most recent connection.
    focus_search(&root, cx);
    cx.simulate_keystrokes("down");
    assert_eq!(root.read_with(cx, |r, cx| r.launcher_index(cx)), Some(0));

    // Searching hides the recent list.
    cx.simulate_input("host 1");
    cx.run_until_parked();
    assert!(cx.debug_bounds("recent-connections").is_none());
    assert_eq!(launcher_names(&root, cx), ["Host 1"]);
    h.shutdown();
}

#[cfg(unix)]
#[gpui::test]
fn a_connection_that_succeeds_becomes_recent_without_a_reload(cx: &mut TestAppContext) {
    use domain::{LocalShell, LocalTerminalOptions};

    let (h, cx) = Harness::new(cx, "recent-connected");
    let mut draft = ProfileDraft::new(Protocol::Local);
    draft.name = "Shell".to_owned();
    draft.options = ConnectionOptions::Local(LocalTerminalOptions {
        shell: LocalShell::Program {
            program: "/bin/sh".into(),
            args: vec!["-c".into(), "sleep 300".into()],
        },
        ..LocalTerminalOptions::default()
    });
    let profile = h
        .runtime
        .block_on(h.services.save_profile(None, draft, SecretUpdate::Keep))
        .expect("save profile");
    h.reload(cx);
    h.root.update(cx, |r, cx| r.connect(profile.clone(), cx));
    let state = h.state.clone();
    wait_until(cx, "recorded as used", |cx| {
        state.read_with(cx, |s, _| {
            s.catalog
                .profiles
                .iter()
                .any(|p| p.id == profile.id && p.last_connected_at.is_some())
        })
    });
    h.shutdown();
}

#[gpui::test]
fn the_export_path_can_be_picked_in_the_system_dialog(cx: &mut TestAppContext) {
    let (h, cx) = Harness::new(cx, "browse");
    let root = h.root.clone();
    root.update(cx, |r, cx| r.open_transfer(true, cx));
    cx.run_until_parked();
    click_inside(cx, "transfer-browse");
    assert!(cx.did_prompt_for_new_path());
    let downloads = h.dir.join("downloads");
    let expected = downloads.join("picked.psrc");
    cx.simulate_new_path_selection(|dir| {
        assert_eq!(dir, downloads.as_path(), "opens next to the default path");
        Some(dir.join("picked.psrc"))
    });
    cx.run_until_parked();
    let path = root.read_with(cx, |r, cx| match &r.dialog {
        Some(Dialog::Transfer(dialog)) => dialog.path.read(cx).text().to_owned(),
        _ => panic!("transfer dialog expected"),
    });
    assert_eq!(path, expected.display().to_string());
    h.shutdown();
}
