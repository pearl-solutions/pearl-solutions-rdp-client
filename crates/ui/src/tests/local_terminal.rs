//! Local terminals (ADR 0025): the quick button and shortcut, the tab
//! lifecycle, and the profile editor. The sessions run `/bin/sh` (Unix);
//! ConPTY and WSL cannot run here.

use domain::{LocalShell, LocalTerminalOptions};

use super::*;
use crate::root::NewLocalTerminal;

fn sh(script: &str) -> LocalShell {
    LocalShell::Program {
        program: "/bin/sh".into(),
        args: vec!["-c".into(), script.into()],
    }
}

/// Waits for a new connected session and returns it.
fn wait_connected(h: &Harness, cx: &mut VisualTestContext, known: &[SessionId]) -> SessionId {
    let state = &h.state;
    wait_until(cx, "local terminal connected", |cx| {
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

#[cfg(unix)]
#[gpui::test]
fn the_quick_button_opens_a_local_terminal_that_outlives_its_tab(cx: &mut TestAppContext) {
    let (h, cx) = Harness::new(cx, "local-quick");
    h.services.set_quick_terminal_shell(sh("echo ready; sleep 300"));
    cx.run_until_parked();

    click_inside(cx, "new-local-terminal");
    let first = wait_connected(&h, cx, &[]);
    assert_eq!(h.active_tab(cx), Some(first));
    let protocol = h
        .state
        .read_with(cx, |s, _| s.session(first).map(|i| i.snapshot.protocol));
    assert_eq!(protocol, Some(Protocol::Local));
    // Nothing was saved, so there is nothing to put in a workspace.
    assert!(h.state.read_with(cx, |s, _| s.catalog.profiles.is_empty()));
    assert!(h.root.read_with(cx, |r, cx| r.tab_profiles(cx)).is_empty());
    cx.run_until_parked();
    let Some(crate::state::SessionView::Terminal(_)) = h.state.read_with(cx, |s, _| s.existing_view(first))
    else {
        panic!("terminal view not rendered");
    };

    // The shortcut opens another one; the first keeps running.
    cx.dispatch_action(NewLocalTerminal);
    let second = wait_connected(&h, cx, &[first]);
    assert_eq!(h.active_tab(cx), Some(second));
    assert!(h.sessions_alive(&[first, second]));

    // Hiding a tab (background) keeps its session; showing it again works.
    h.root.update(cx, |r, cx| r.detach(first, cx));
    cx.run_until_parked();
    assert_eq!(
        h.state.read_with(cx, |s, _| s.workspace.detached().to_vec()),
        vec![first]
    );
    let status = h.services.sessions().snapshot(first).map(|s| s.status);
    assert_eq!(status, Some(SessionStatus::Connected));
    h.root.update(cx, |r, cx| r.activate(first, cx));
    cx.run_until_parked();
    assert_eq!(h.active_tab(cx), Some(first));

    // An explicit close ends the session (and its program).
    let state = h.state.clone();
    state.update(cx, |s, cx| s.close_session(first, cx));
    wait_until(cx, "session removed", |cx| {
        state.read_with(cx, |s, _| s.session(first).is_none())
    });
    assert!(h.services.sessions().snapshot(first).is_none());
    assert!(h.sessions_alive(&[second]));
    h.shutdown();
}

#[gpui::test]
fn the_quick_action_waits_for_an_open_form(cx: &mut TestAppContext) {
    let (h, cx) = Harness::new(cx, "local-form");
    h.root
        .update(cx, |root, cx| root.new_profile(Protocol::Ssh, None, cx));
    cx.run_until_parked();
    cx.dispatch_action(NewLocalTerminal);
    cx.run_until_parked();
    assert!(h.services.sessions().is_empty(), "the form is not discarded");
    h.shutdown();
}

#[gpui::test]
fn a_local_terminal_profile_is_saved_without_host_or_secret(cx: &mut TestAppContext) {
    let (h, cx) = Harness::new(cx, "local-editor");
    cx.simulate_resize(size(px(1200.0), px(1000.0)));
    h.root
        .update(cx, |root, cx| root.new_profile(Protocol::Ssh, None, cx));
    cx.run_until_parked();
    let editor = h
        .root
        .read_with(cx, |r, _| r.editor.clone())
        .expect("editor open");
    // Something typed before switching must not end up in the profile.
    editor.update(cx, |e, cx| {
        e.host.update(cx, |i, cx| i.set_text("host.example.test", cx));
        e.username.update(cx, |i, cx| i.set_text("alice", cx));
        e.secret.update(cx, |i, cx| i.set_text("typed-test-secret", cx));
    });
    click_inside(cx, "proto-local");
    let editor_ref = &editor;
    wait_until(cx, "shells detected", |cx| {
        editor_ref.read_with(cx, |e, _| e.shells.is_some())
    });
    assert!(
        cx.debug_bounds("shell-0").is_some(),
        "the default shell is offered"
    );
    click_inside(cx, "shell-custom");
    editor.update(cx, |e, cx| {
        e.name.update(cx, |i, cx| i.set_text("Fish", cx));
        e.program.update(cx, |i, cx| i.set_text("/opt/test/bin/fish", cx));
        e.args.update(cx, |i, cx| i.set_text("-l  --private", cx));
        e.working_dir.update(cx, |i, cx| i.set_text("/tmp", cx));
        e.save(cx);
    });
    let (state, root) = (&h.state, &h.root);
    wait_until(cx, "profile saved", |cx| {
        state.read_with(cx, |s, _| s.catalog.profiles.len() == 1)
            && root.read_with(cx, |r, _| r.editor.is_none())
    });
    let profile = h.state.read_with(cx, |s, _| s.catalog.profiles[0].clone());
    assert_eq!(
        (profile.host.as_str(), profile.port, profile.username.as_str()),
        ("", 0, "")
    );
    assert!(!profile.has_saved_secret);
    assert!(
        h.credentials
            .get(CredentialKey::password(profile.id))
            .expect("get")
            .is_none()
    );
    assert_eq!(
        profile.options,
        ConnectionOptions::Local(LocalTerminalOptions {
            shell: LocalShell::Program {
                program: "/opt/test/bin/fish".into(),
                args: vec!["-l".into(), "--private".into()],
            },
            working_dir: Some("/tmp".into()),
            scrollback_lines: LocalTerminalOptions::default().scrollback_lines,
        })
    );

    // Reopened, the custom command is shown again.
    h.root.update(cx, |root, cx| root.edit_profile(profile, cx));
    cx.run_until_parked();
    let editor = h
        .root
        .read_with(cx, |r, _| r.editor.clone())
        .expect("editor open");
    let (custom, program, args) = editor.read_with(cx, |e, cx| {
        (
            e.local_custom,
            e.program.read(cx).text().to_owned(),
            e.args.read(cx).text().to_owned(),
        )
    });
    assert!(custom);
    assert_eq!(
        (program.as_str(), args.as_str()),
        ("/opt/test/bin/fish", "-l --private")
    );
    h.shutdown();
}
