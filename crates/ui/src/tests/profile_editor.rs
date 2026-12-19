//! The connection form (profile editor): overlay, keys, SSH agent and
//! FTP options, and its layout in a short window.

use super::*;

#[gpui::test]
fn local_profile_details_are_editable_and_stay_with_the_original(cx: &mut TestAppContext) {
    use domain::{ProfileColor, ProfileDetails};

    let (h, cx) = Harness::new(cx, "profile-details");
    cx.simulate_resize(size(px(1200.0), px(1000.0)));
    let profile = h.add_profile(cx, "One", "one.example.test", &["lab"], None);
    let open = |cx: &mut VisualTestContext| {
        h.root.update(cx, |r, cx| r.edit_profile(profile.clone(), cx));
        cx.run_until_parked();
        h.root
            .read_with(cx, |r, _| r.editor.clone())
            .expect("editor open")
    };
    let editor = open(cx);
    click_inside(cx, "profile-favorite");
    click_inside(cx, "profile-color-blue");
    editor.update(cx, |e, cx| {
        e.notes.update(cx, |i, cx| {
            i.set_text("x".repeat(domain::MAX_PROFILE_NOTES_CHARS + 1), cx)
        });
        e.save(cx);
        assert!(e.error.is_some());
        e.notes.update(cx, |i, cx| i.set_text("Local reminder", cx));
        e.save(cx);
    });
    let expected = ProfileDetails {
        favorite: true,
        color: Some(ProfileColor::Blue),
        notes: "Local reminder".into(),
    };
    wait_until(cx, "local details saved", |cx| {
        h.state
            .read_with(cx, |s, _| s.catalog.details.get(&profile.id) == Some(&expected))
    });
    h.root
        .update(cx, |r, cx| r.duplicate_profile(profile.clone(), cx));
    wait_until(cx, "duplicate saved", |cx| {
        h.state.read_with(cx, |s, _| s.catalog.profiles.len() == 2)
    });
    h.state.read_with(cx, |s, _| {
        assert_eq!(s.catalog.details.len(), 1);
        assert!(s.catalog.profiles.iter().all(|p| p.tags == ["lab"]));
        let json =
            application::import_export::export(&s.catalog.profiles, &s.catalog.groups).expect("export");
        assert!(!json.contains("Local reminder"));
    });
    let editor = open(cx);
    assert_eq!(
        editor.read_with(cx, |e, cx| e.notes.read(cx).text().to_owned()),
        expected.notes
    );
    click_inside(cx, "profile-favorite");
    click_inside(cx, "profile-color-none");
    editor.update(cx, |e, cx| {
        e.notes.update(cx, |i, cx| i.clear(cx));
        e.save(cx);
    });
    wait_until(cx, "all details cleared", |cx| {
        h.state.read_with(cx, |s, _| s.catalog.details.is_empty())
    });
    h.shutdown();
}

#[gpui::test]
fn connection_form_opens_in_front_and_notices_float(cx: &mut TestAppContext) {
    let (h, cx) = Harness::new(cx, "form-overlay");
    let profile = h.create_ssh_profile(cx, "saved-test-secret");
    h.root.update(cx, |root, cx| root.connect(profile.clone(), cx));
    let session = h.wait_refused_session(cx);

    // The form opens over the session: the tab stays active.
    h.root
        .update(cx, |root, cx| root.new_profile(Protocol::Rdp, None, cx));
    cx.run_until_parked();
    assert!(h.root.read_with(cx, |r, _| r.editor.is_some()));
    let active = h
        .state
        .read_with(cx, |s, _| s.workspace.window(h.window_id).and_then(|w| w.active));
    assert_eq!(active, Some(session));
    h.root.update(cx, |root, cx| {
        root.editor = None;
        cx.notify();
    });

    // Information notices disappear by themselves; errors stay.
    let texts = |cx: &mut VisualTestContext| -> Vec<String> {
        h.state
            .read_with(cx, |s, _| s.notices.iter().map(|n| n.text.clone()).collect())
    };
    h.state.update(cx, |s, cx| {
        s.notify_user(crate::state::NoticeLevel::Info, "test info", cx);
        s.notify_user(crate::state::NoticeLevel::Error, "test error", cx);
    });
    cx.run_until_parked();
    assert!(texts(cx).contains(&"test info".to_owned()));
    cx.executor().advance_clock(Duration::from_secs(7));
    cx.run_until_parked();
    let after = texts(cx);
    assert!(!after.contains(&"test info".to_owned()));
    assert!(after.contains(&"test error".to_owned()));
    h.shutdown();
}

#[gpui::test]
fn connection_form_keys_save_and_close(cx: &mut TestAppContext) {
    let (h, cx) = Harness::new(cx, "form-keys");
    let (state, root) = (h.state.clone(), h.root.clone());

    // Esc closes the form without saving.
    root.update(cx, |root, cx| root.new_profile(Protocol::Ssh, None, cx));
    cx.run_until_parked();
    assert!(root.read_with(cx, |r, _| r.editor.is_some()));
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(root.read_with(cx, |r, _| r.editor.is_none()));
    assert!(state.read_with(cx, |s, _| s.catalog.profiles.is_empty()));

    // Enter in a field saves (the name field has the focus when it opens).
    root.update(cx, |root, cx| root.new_profile(Protocol::Ssh, None, cx));
    cx.run_until_parked();
    let editor = root.read_with(cx, |r, _| r.editor.clone()).expect("editor open");
    editor.update(cx, |editor, cx| {
        editor.host.update(cx, |i, cx| i.set_text("127.0.0.1", cx));
        editor.username.update(cx, |i, cx| i.set_text("tester", cx));
    });
    cx.simulate_keystrokes("K e y s enter");
    wait_until(cx, "profile saved with Enter", |cx| {
        state.read_with(cx, |s, _| s.catalog.profiles.len() == 1)
    });
    assert_eq!(
        state.read_with(cx, |s, _| s.catalog.profiles[0].name.clone()),
        "Keys"
    );
    assert!(root.read_with(cx, |r, _| r.editor.is_none()));
    h.shutdown();
}

#[gpui::test]
fn tab_moves_between_the_fields_of_the_connection_form(cx: &mut TestAppContext) {
    let (h, cx) = Harness::new(cx, "form-tab");
    let root = h.root.clone();
    root.update(cx, |root, cx| root.new_profile(Protocol::Ssh, None, cx));
    cx.run_until_parked();
    let editor = root.read_with(cx, |r, _| r.editor.clone()).expect("editor open");

    // The name field has the focus; Tab goes to the host, Shift+Tab back.
    cx.simulate_keystrokes("a tab b shift-tab c");
    cx.run_until_parked();
    let (name, host) = editor.read_with(cx, |e, cx| {
        (
            e.name.read(cx).text().to_owned(),
            e.host.read(cx).text().to_owned(),
        )
    });
    assert_eq!((name.as_str(), host.as_str()), ("ac", "b"));

    // Shift+Tab on the first field wraps to the form's last field, never to
    // the sidebar search behind the form.
    cx.simulate_keystrokes("shift-tab");
    cx.run_until_parked();
    let inside = cx.update(|window, cx| {
        let handle = editor.read(cx).focus_handle.clone();
        handle.contains_focused(window, cx)
    });
    assert!(inside, "the focus stays inside the connection form");
    h.shutdown();
}

#[gpui::test]
fn ssh_agent_profile_shows_no_secret_field_and_saves_none(cx: &mut TestAppContext) {
    let (h, cx) = Harness::new(cx, "agent-editor");
    cx.simulate_resize(size(px(1200.0), px(1000.0)));
    h.root
        .update(cx, |root, cx| root.new_profile(Protocol::Ssh, None, cx));
    cx.run_until_parked();
    let editor = h
        .root
        .read_with(cx, |r, _| r.editor.clone())
        .expect("editor open");
    editor.update(cx, |editor, cx| {
        editor.name.update(cx, |i, cx| i.set_text("Agent", cx));
        editor.host.update(cx, |i, cx| i.set_text("127.0.0.1", cx));
        editor.username.update(cx, |i, cx| i.set_text("tester", cx));
        // Typed before choosing the agent: must not be saved.
        editor.secret.update(cx, |i, cx| i.set_text("typed-before", cx));
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("profile-editor-agent-note").is_none());
    click_inside(cx, "auth-agent");
    assert!(
        cx.debug_bounds("profile-editor-agent-note").is_some(),
        "the agent note replaces the secret field"
    );
    editor.update(cx, |editor, cx| editor.save(cx));
    let (state, root) = (&h.state, &h.root);
    wait_until(cx, "profile saved", |cx| {
        state.read_with(cx, |s, _| s.catalog.profiles.len() == 1)
            && root.read_with(cx, |r, _| r.editor.is_none())
    });
    let profile = h.state.read_with(cx, |s, _| s.catalog.profiles[0].clone());
    assert!(matches!(
        &profile.options,
        ConnectionOptions::Ssh(ssh) if ssh.auth == SshAuthMethod::Agent
    ));
    assert!(!profile.has_saved_secret);
    assert_eq!(
        h.credentials
            .get(CredentialKey::password(profile.id))
            .expect("get"),
        None
    );

    // Reopened, the profile still shows the agent choice.
    h.root.update(cx, |root, cx| root.edit_profile(profile, cx));
    cx.run_until_parked();
    assert!(cx.debug_bounds("profile-editor-agent-note").is_some());
    h.shutdown();
}

#[gpui::test]
fn ftp_profile_uses_ftps_by_default_and_warns_about_plain_ftp(cx: &mut TestAppContext) {
    use domain::{FtpOptions, FtpSecurity};

    let (h, cx) = Harness::new(cx, "ftp-editor");
    cx.simulate_resize(size(px(1200.0), px(1000.0)));
    h.root
        .update(cx, |root, cx| root.new_profile(Protocol::Ssh, None, cx));
    cx.run_until_parked();
    let editor = h
        .root
        .read_with(cx, |r, _| r.editor.clone())
        .expect("editor open");
    click_inside(cx, "proto-ftp");
    let (port, security) = editor.read_with(cx, |e, cx| (e.port.read(cx).text().to_owned(), e.ftp_security));
    assert_eq!(port, "21");
    assert_eq!(security, FtpSecurity::ExplicitTls, "FTPS by default");
    assert!(cx.debug_bounds("ftp-tls").is_some());
    assert!(cx.debug_bounds("profile-editor-plain-ftp-warning").is_none());

    click_inside(cx, "ftp-plain");
    assert!(
        cx.debug_bounds("profile-editor-plain-ftp-warning").is_some(),
        "plain FTP shows its warning"
    );
    // GPUI keeps the debug bounds of earlier frames, so only the choice can
    // be checked when going back to FTPS.
    click_inside(cx, "ftp-tls");
    assert_eq!(
        editor.read_with(cx, |e, _| e.ftp_security),
        FtpSecurity::ExplicitTls
    );
    click_inside(cx, "ftp-plain");
    assert_eq!(editor.read_with(cx, |e, _| e.ftp_security), FtpSecurity::Plain);

    editor.update(cx, |editor, cx| {
        editor.name.update(cx, |i, cx| i.set_text("Files", cx));
        editor.host.update(cx, |i, cx| i.set_text("127.0.0.1", cx));
        editor.username.update(cx, |i, cx| i.set_text("anonymous", cx));
        editor.start_dir.update(cx, |i, cx| i.set_text("/pub", cx));
        editor
            .secret
            .update(cx, |i, cx| i.set_text("saved-test-secret", cx));
    });
    editor.update(cx, |editor, cx| editor.save(cx));
    let (state, root) = (&h.state, &h.root);
    wait_until(cx, "profile saved", |cx| {
        state.read_with(cx, |s, _| s.catalog.profiles.len() == 1)
            && root.read_with(cx, |r, _| r.editor.is_none())
    });
    let profile = h.state.read_with(cx, |s, _| s.catalog.profiles[0].clone());
    assert_eq!(profile.port, 21);
    assert_eq!(
        profile.options,
        ConnectionOptions::Ftp(FtpOptions {
            security: FtpSecurity::Plain,
            connect_timeout_secs: FtpOptions::default().connect_timeout_secs,
            start_dir: Some("/pub".into()),
        })
    );
    assert!(profile.has_saved_secret);
    assert!(
        h.credentials
            .get(CredentialKey::password(profile.id))
            .expect("get")
            .is_some(),
        "the FTP password is saved like other passwords"
    );

    // Reopened, a plain FTP profile is still shown as plain (with the
    // warning) and keeps its start folder.
    h.root.update(cx, |root, cx| root.edit_profile(profile, cx));
    cx.run_until_parked();
    let editor = h
        .root
        .read_with(cx, |r, _| r.editor.clone())
        .expect("editor open");
    let (security, start_dir) = editor.read_with(cx, |e, cx| {
        (e.ftp_security, e.start_dir.read(cx).text().to_owned())
    });
    assert_eq!(security, FtpSecurity::Plain);
    assert_eq!(start_dir, "/pub");
    h.shutdown();
}

#[gpui::test]
fn ftp_start_folder_must_be_absolute(cx: &mut TestAppContext) {
    let (h, cx) = Harness::new(cx, "ftp-start-dir");
    h.root
        .update(cx, |root, cx| root.new_profile(Protocol::Ftp, None, cx));
    cx.run_until_parked();
    let editor = h
        .root
        .read_with(cx, |r, _| r.editor.clone())
        .expect("editor open");
    editor.update(cx, |editor, cx| {
        editor.name.update(cx, |i, cx| i.set_text("Files", cx));
        editor.host.update(cx, |i, cx| i.set_text("127.0.0.1", cx));
        editor.username.update(cx, |i, cx| i.set_text("anonymous", cx));
        editor.start_dir.update(cx, |i, cx| i.set_text("pub", cx));
        editor.save(cx);
    });
    cx.run_until_parked();
    let error = editor.read_with(cx, |e, _| e.error.clone()).expect("refused");
    assert!(error.contains("absolute"), "{error}");
    assert!(h.state.read_with(cx, |s, _| s.catalog.profiles.is_empty()));
    h.shutdown();
}

#[gpui::test]
fn connection_form_keeps_its_buttons_inside_in_a_short_window(cx: &mut TestAppContext) {
    let (h, cx) = Harness::new(cx, "form-height");
    h.root
        .update(cx, |root, cx| root.new_profile(Protocol::Rdp, None, cx));
    // The RDP form is taller than these windows and its option notes wrap:
    // the form must hold all its content (it scrolls) instead of letting
    // the buttons spill over its border, whatever the window width.
    for window in [size(px(1000.0), px(600.0)), size(px(1800.0), px(700.0))] {
        cx.simulate_resize(window);
        cx.run_until_parked();
        let form = cx.debug_bounds("profile-editor-form").expect("form drawn");
        let actions = cx.debug_bounds("profile-editor-actions").expect("buttons drawn");
        assert!(
            form.size.height > window.height,
            "the form keeps its full height: {form:?}"
        );
        assert!(
            actions.bottom() <= form.bottom(),
            "{window:?}: buttons {actions:?} outside the form {form:?}"
        );
    }
    h.shutdown();
}

#[gpui::test]
fn rdp_gateway_with_its_own_credentials_saves_its_password_in_the_keychain(cx: &mut TestAppContext) {
    use domain::RdpGateway;

    let (h, cx) = Harness::new(cx, "gateway-editor");
    cx.simulate_resize(size(px(1200.0), px(2400.0)));
    h.root
        .update(cx, |root, cx| root.new_profile(Protocol::Rdp, None, cx));
    cx.run_until_parked();
    let editor = h
        .root
        .read_with(cx, |r, _| r.editor.clone())
        .expect("editor open");
    // Off for a new profile; once on, the session's credentials are used.
    assert!(!editor.read_with(cx, |e, _| e.gateway_enabled));
    click_inside(cx, "rdp-gateway");
    let (enabled, same, port) = editor.read_with(cx, |e, cx| {
        (
            e.gateway_enabled,
            e.gateway_same_credentials,
            e.gateway_port.read(cx).text().to_owned(),
        )
    });
    assert!(enabled && same);
    assert_eq!(port, "443");
    click_inside(cx, "rdp-gateway-same");
    assert!(!editor.read_with(cx, |e, _| e.gateway_same_credentials));

    editor.update(cx, |editor, cx| {
        editor.name.update(cx, |i, cx| i.set_text("Desktop", cx));
        editor.host.update(cx, |i, cx| i.set_text("192.0.2.10", cx));
        editor.username.update(cx, |i, cx| i.set_text("tester", cx));
        editor
            .gateway_host
            .update(cx, |i, cx| i.set_text("gw.example.test", cx));
        editor
            .gateway_username
            .update(cx, |i, cx| i.set_text("gw-user", cx));
    });
    // Never prompted for at connection time: required when first set.
    editor.update(cx, |editor, cx| editor.save(cx));
    cx.run_until_parked();
    assert!(editor.read_with(cx, |e, _| {
        e.error.as_deref().is_some_and(|m| m.contains("gateway password"))
    }));
    assert!(h.state.read_with(cx, |s, _| s.catalog.profiles.is_empty()));
    editor.update(cx, |editor, cx| {
        editor
            .gateway_secret
            .update(cx, |i, cx| i.set_text("gateway-test-secret", cx));
    });
    editor.update(cx, |editor, cx| editor.save(cx));
    let (state, root) = (&h.state, &h.root);
    wait_until(cx, "profile saved", |cx| {
        state.read_with(cx, |s, _| s.catalog.profiles.len() == 1)
            && root.read_with(cx, |r, _| r.editor.is_none())
    });
    let profile = h.state.read_with(cx, |s, _| s.catalog.profiles[0].clone());
    let ConnectionOptions::Rdp(rdp) = &profile.options else {
        panic!("rdp options expected");
    };
    assert_eq!(
        rdp.gateway,
        Some(RdpGateway {
            host: "gw.example.test".into(),
            port: 443,
            use_session_credentials: false,
            username: "gw-user".into(),
        })
    );
    assert!(!profile.has_saved_secret, "no session password was typed");
    assert_eq!(
        h.credentials
            .get(CredentialKey::gateway_password(profile.id))
            .expect("get")
            .map(|s| s.expose().to_owned())
            .as_deref(),
        Some("gateway-test-secret")
    );

    // Reopened: the gateway settings are shown; going back to the session's
    // credentials forgets the gateway password.
    h.root
        .update(cx, |root, cx| root.edit_profile(profile.clone(), cx));
    cx.run_until_parked();
    let editor = h
        .root
        .read_with(cx, |r, _| r.editor.clone())
        .expect("editor open");
    let (enabled, same, host, user) = editor.read_with(cx, |e, cx| {
        (
            e.gateway_enabled,
            e.gateway_same_credentials,
            e.gateway_host.read(cx).text().to_owned(),
            e.gateway_username.read(cx).text().to_owned(),
        )
    });
    assert!(enabled && !same);
    assert_eq!((host.as_str(), user.as_str()), ("gw.example.test", "gw-user"));
    click_inside(cx, "rdp-gateway-same");
    editor.update(cx, |editor, cx| editor.save(cx));
    wait_until(cx, "profile saved again", |cx| {
        root.read_with(cx, |r, _| r.editor.is_none())
    });
    assert_eq!(
        h.credentials
            .get(CredentialKey::gateway_password(profile.id))
            .expect("get"),
        None
    );
    h.shutdown();
}
