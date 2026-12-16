//! The connection list: groups, a click to connect, the encrypted
//! archive, search, and the connection menu.

use super::*;

/// Opens the group dialog (create or rename), types `name` and submits it.
fn submit_group_name(root: &Entity<RootView>, cx: &mut VisualTestContext, name: &str) {
    let input = root.read_with(cx, |r, _| match &r.dialog {
        Some(Dialog::GroupName { name, .. }) => name.clone(),
        _ => panic!("group dialog not open"),
    });
    input.update(cx, |i, cx| i.set_text(name.to_owned(), cx));
    root.update(cx, |root, cx| root.submit_group_dialog(cx));
}

#[gpui::test]
fn groups_organize_connections_without_losing_them(cx: &mut TestAppContext) {
    let (h, cx) = Harness::new(cx, "groups");
    let (state, root) = (h.state.clone(), h.root.clone());
    let profile = h.create_ssh_profile(cx, "");

    // Create a group.
    root.update(cx, |root, cx| root.open_group_dialog(None, cx));
    submit_group_name(&root, cx, "Servers");
    wait_until(cx, "group created", |cx| {
        state.read_with(cx, |s, _| s.catalog.groups.len() == 1)
    });
    assert!(root.read_with(cx, |r, _| r.dialog.is_none()));
    let group = state.read_with(cx, |s, _| s.catalog.groups[0].clone());
    assert_eq!(group.name, "Servers");

    // A second group with the same name (any case) is refused in place.
    root.update(cx, |root, cx| root.open_group_dialog(None, cx));
    submit_group_name(&root, cx, "servers");
    cx.run_until_parked();
    assert!(root.read_with(cx, |r, _| matches!(
        &r.dialog,
        Some(Dialog::GroupName { error: Some(_), .. })
    )));
    root.update(cx, |root, _| root.dialog = None);

    // Move the connection into the group (what a drop does).
    root.update(cx, |root, cx| root.move_profile(profile.id, Some(group.id), cx));
    wait_until(cx, "profile moved", |cx| {
        state.read_with(cx, |s, _| s.catalog.profiles[0].group_id == Some(group.id))
    });
    // No connection left outside a group: no empty "Ungrouped" section.
    let sections = root.read_with(cx, |r, cx| r.visible_sections(cx));
    assert_eq!(
        sections.iter().map(|s| s.group).collect::<Vec<_>>(),
        vec![Some(group.id)]
    );

    // Collapse and expand; the sidebar renders in both states.
    state.update(cx, |s, cx| s.toggle_group(Some(group.id), cx));
    cx.run_until_parked();
    assert!(state.read_with(cx, |s, _| s.is_group_collapsed(Some(group.id))));
    state.update(cx, |s, cx| s.toggle_group(Some(group.id), cx));
    cx.run_until_parked();
    assert!(!state.read_with(cx, |s, _| s.is_group_collapsed(Some(group.id))));

    // Rename.
    root.update(cx, |root, cx| root.open_group_dialog(Some(group.clone()), cx));
    submit_group_name(&root, cx, "Production");
    wait_until(cx, "group renamed", |cx| {
        state.read_with(cx, |s, _| {
            s.catalog.groups.first().is_some_and(|g| g.name == "Production")
        })
    });
    assert_eq!(state.read_with(cx, |s, _| s.catalog.groups[0].id), group.id);

    // Delete: the connection is kept and becomes ungrouped.
    root.update(cx, |root, cx| root.delete_group(group.id, cx));
    wait_until(cx, "group deleted", |cx| {
        state.read_with(cx, |s, _| s.catalog.groups.is_empty())
    });
    let profiles = state.read_with(cx, |s, _| s.catalog.profiles.clone());
    assert_eq!(profiles.len(), 1);
    assert_eq!(profiles[0].group_id, None);
    h.shutdown();
}

#[gpui::test]
fn a_click_on_a_connection_connects_it(cx: &mut TestAppContext) {
    let (h, cx) = Harness::new(cx, "click-connects");
    let profile = h.create_ssh_profile(cx, "saved-test-secret");
    cx.run_until_parked();
    let selector: &'static str = Box::leak(format!("profile-{}", profile.id).into_boxed_str());
    let bounds = cx.debug_bounds(selector).expect("connection row drawn");
    cx.simulate_click(bounds.center(), gpui::Modifiers::default());
    h.wait_refused_session(cx);
    assert!(
        h.state
            .read_with(cx, |s, _| s.profile_session(profile.id).is_some())
    );
    // The click connects; it does not open the form.
    assert!(h.root.read_with(cx, |r, _| r.editor.is_none()));
    h.shutdown();
}

/// Sets the text of an input of the open export/import dialog.
fn set_transfer_field(
    root: &Entity<RootView>,
    cx: &mut VisualTestContext,
    field: fn(&crate::root::TransferDialog) -> &Entity<crate::text_input::TextInput>,
    text: &str,
) {
    root.update(cx, |r, cx| {
        let Some(Dialog::Transfer(dialog)) = &r.dialog else {
            panic!("transfer dialog expected");
        };
        field(dialog).update(cx, |i, cx| i.set_text(text.to_owned(), cx));
    });
    cx.run_until_parked();
}

#[gpui::test]
fn connections_round_trip_through_an_encrypted_archive(cx: &mut TestAppContext) {
    let (h, cx) = Harness::new(cx, "archive");
    let profile = h.create_ssh_profile(cx, "saved-test-secret");
    let click = |cx: &mut VisualTestContext, selector: &'static str| {
        let bounds = cx.debug_bounds(selector).expect(selector);
        cx.simulate_click(bounds.center(), gpui::Modifiers::default());
        cx.run_until_parked();
    };
    std::fs::create_dir_all(&h.dir).expect("test dir");
    let archive = h.dir.join("connections.psrc").display().to_string();

    // Export, from the button at the bottom of the sidebar. A short or
    // mistyped password keeps the dialog open.
    click(cx, "export-button");
    set_transfer_field(&h.root, cx, |d| &d.path, &archive);
    set_transfer_field(&h.root, cx, |d| &d.password, "short");
    click(cx, "transfer-run");
    let error = |cx: &mut VisualTestContext| {
        h.root.read_with(cx, |r, _| match &r.dialog {
            Some(Dialog::Transfer(d)) => d.error.clone(),
            _ => None,
        })
    };
    assert!(error(cx).is_some_and(|e| e.contains("at least")));
    set_transfer_field(&h.root, cx, |d| &d.password, "archive-password");
    set_transfer_field(&h.root, cx, |d| &d.confirm, "archive-passw0rd");
    click(cx, "transfer-run");
    assert!(error(cx).is_some_and(|e| e.contains("differ")));
    set_transfer_field(&h.root, cx, |d| &d.confirm, "archive-password");
    click(cx, "transfer-secrets");
    click(cx, "transfer-run");
    assert!(h.root.read_with(cx, |r, _| r.dialog.is_none()));
    let notices = |cx: &mut VisualTestContext| -> Vec<String> {
        h.state
            .read_with(cx, |s, _| s.notices.iter().map(|n| n.text.clone()).collect())
    };
    wait_until(cx, "archive written", |cx| {
        notices(cx)
            .iter()
            .any(|n| n.contains("1 connection(s) exported with 1 saved password(s)"))
    });

    // Import into the same catalog: the copy gets a new identifier and the
    // password is saved for it.
    click(cx, "import-button");
    set_transfer_field(&h.root, cx, |d| &d.path, &archive);
    set_transfer_field(&h.root, cx, |d| &d.password, "archive-password");
    click(cx, "transfer-run");
    wait_until(cx, "archive imported", |cx| {
        h.state.read_with(cx, |s, _| s.catalog.profiles.len() == 2)
    });
    let copy = h.state.read_with(cx, |s, _| {
        s.catalog
            .profiles
            .iter()
            .find(|p| p.id != profile.id)
            .cloned()
            .expect("imported copy")
    });
    assert!(copy.has_saved_secret);
    let secret = h
        .credentials
        .get(CredentialKey::password(copy.id))
        .expect("get")
        .expect("saved");
    assert_eq!(secret.expose(), "saved-test-secret");
    h.shutdown();
}

/// Sets the text of the connection search field.
fn set_search(root: &Entity<RootView>, cx: &mut VisualTestContext, text: &str) {
    root.update(cx, |r, cx| {
        r.search.update(cx, |i, cx| i.set_text(text.to_owned(), cx))
    });
    cx.run_until_parked();
}

#[gpui::test]
fn search_filters_connections_without_changing_collapsed_groups(cx: &mut TestAppContext) {
    let (h, cx) = Harness::new(cx, "search");
    let (state, root) = (h.state.clone(), h.root.clone());
    let servers = GroupId::new();
    let desktops = GroupId::new();
    h.add_group(cx, servers, "Servers");
    h.add_group(cx, desktops, "Desktops");
    let web = h.add_profile(cx, "Web front", "web.example.test", &[], Some(servers));
    let db = h.add_profile(cx, "Database", "db.example.test", &["Postgres"], Some(servers));
    let office = h.add_profile(cx, "Office PC", "10.0.0.5", &[], Some(desktops));
    let jump = h.add_profile(cx, "Jump host", "jump.example.test", &["postgres-admin"], None);

    // "Servers" is collapsed before searching.
    state.update(cx, |s, cx| s.toggle_group(Some(servers), cx));
    cx.run_until_parked();
    let sections = root.read_with(cx, |r, cx| r.visible_sections(cx));
    assert_eq!(sections.len(), 3);
    let servers_section = sections
        .iter()
        .find(|s| s.group == Some(servers))
        .expect("servers");
    assert!(!servers_section.expanded);

    // A tag matches, whatever the case: matching groups are shown expanded,
    // the others are hidden.
    set_search(&root, cx, "  POSTGRES ");
    let sections = root.read_with(cx, |r, cx| r.visible_sections(cx));
    assert_eq!(sections.len(), 2, "{sections:?}");
    assert_eq!(sections[0].group, Some(servers));
    assert!(sections[0].expanded);
    assert_eq!(sections[0].profiles, vec![db.id]);
    assert_eq!(sections[1].group, None);
    assert_eq!(sections[1].profiles, vec![jump.id]);
    // The saved collapsed state is untouched.
    assert!(state.read_with(cx, |s, _| s.is_group_collapsed(Some(servers))));

    // Host and name matches.
    set_search(&root, cx, "10.0.0");
    let sections = root.read_with(cx, |r, cx| r.visible_sections(cx));
    assert_eq!(sections.len(), 1);
    assert_eq!(sections[0].group, Some(desktops));
    assert_eq!(sections[0].profiles, vec![office.id]);
    set_search(&root, cx, "web");
    let sections = root.read_with(cx, |r, cx| r.visible_sections(cx));
    assert_eq!(sections.len(), 1);
    assert_eq!(sections[0].profiles, vec![web.id]);

    // No match: nothing is listed (the sidebar shows a message).
    set_search(&root, cx, "no-such-connection");
    assert!(root.read_with(cx, |r, cx| r.visible_sections(cx)).is_empty());

    // Escape in the search field clears it; groups get their saved state.
    focus_search(&root, cx);
    cx.simulate_keystrokes("escape");
    assert_eq!(
        root.read_with(cx, |r, cx| r.search.read(cx).text().to_owned()),
        ""
    );
    let sections = root.read_with(cx, |r, cx| r.visible_sections(cx));
    assert_eq!(sections.len(), 3);
    assert!(
        !sections
            .iter()
            .find(|s| s.group == Some(servers))
            .expect("servers")
            .expanded
    );

    // Typing in the focused field filters too; the clear button empties it.
    focus_search(&root, cx);
    cx.simulate_input("front");
    let sections = root.read_with(cx, |r, cx| r.visible_sections(cx));
    assert_eq!(sections.len(), 1);
    assert_eq!(sections[0].profiles, vec![web.id]);
    root.update(cx, |r, cx| r.clear_search(cx));
    cx.run_until_parked();
    assert_eq!(root.read_with(cx, |r, cx| r.visible_sections(cx)).len(), 3);
    h.shutdown();
}

#[gpui::test]
fn connection_menu_duplicates_moves_and_deletes_explicitly(cx: &mut TestAppContext) {
    let (h, cx) = Harness::new(cx, "profile-menu");
    let (state, root) = (h.state.clone(), h.root.clone());
    let profile = h.create_ssh_profile(cx, "saved-test-secret");
    assert!(profile.has_saved_secret);
    let group = GroupId::new();
    h.add_group(cx, group, "Lab");
    root.update(cx, |r, cx| r.move_profile(profile.id, Some(group), cx));
    wait_until(cx, "profile moved", |cx| {
        state.read_with(cx, |s, _| s.catalog.profiles[0].group_id == Some(group))
    });
    let profile = state.read_with(cx, |s, _| s.catalog.profiles[0].clone());

    // An open (failed) session of the profile.
    root.update(cx, |r, cx| r.connect(profile.clone(), cx));
    let session = h.wait_refused_session(cx);

    // The menu opens and renders, with the group list expanded.
    root.update(cx, |r, cx| {
        r.open_session_menu(session, gpui::point(px(80.0), px(120.0)), cx);
        r.open_profile_menu(profile.id, gpui::point(px(80.0), px(200.0)), cx);
    });
    cx.run_until_parked();
    assert!(root.read_with(cx, |r, _| r.profile_menu.is_some() && r.session_menu.is_none()));
    root.update(cx, |r, cx| {
        if let Some(menu) = &mut r.profile_menu {
            menu.show_groups = true;
        }
        cx.notify();
    });
    cx.run_until_parked();
    root.update(cx, |r, cx| {
        r.profile_menu = None;
        cx.notify();
    });

    // Duplicate: same settings and group, new name, no saved password.
    root.update(cx, |r, cx| r.duplicate_profile(profile.clone(), cx));
    wait_until(cx, "copy created", |cx| {
        state.read_with(cx, |s, _| s.catalog.profiles.len() == 2)
    });
    let copy = state
        .read_with(cx, |s, _| {
            s.catalog.profiles.iter().find(|p| p.id != profile.id).cloned()
        })
        .expect("copy");
    assert_eq!(copy.name, "Local test (copy)");
    assert_eq!(
        (
            &copy.host,
            copy.port,
            &copy.username,
            copy.group_id,
            &copy.tags,
            &copy.options
        ),
        (
            &profile.host,
            profile.port,
            &profile.username,
            Some(group),
            &profile.tags,
            &profile.options
        )
    );
    assert!(!copy.has_saved_secret);
    let notices = state.read_with(cx, |s, _| s.notices.clone());
    assert!(
        notices
            .iter()
            .any(|n| n.level == NoticeLevel::Info && n.text.contains("not copied")),
        "{notices:?}"
    );
    assert!(
        h.credentials
            .get(CredentialKey::password(copy.id))
            .expect("get")
            .is_none()
    );

    // Move the copy out of the group.
    root.update(cx, |r, cx| r.move_profile(copy.id, None, cx));
    wait_until(cx, "copy ungrouped", |cx| {
        state.read_with(cx, |s, _| {
            s.catalog
                .profiles
                .iter()
                .any(|p| p.id == copy.id && p.group_id.is_none())
        })
    });

    // Delete asks first and reports the session that keeps running.
    root.update(cx, |r, cx| r.confirm_delete_profile(&profile, cx));
    cx.run_until_parked();
    assert!(root.read_with(cx, |r, _| matches!(
        r.dialog,
        Some(Dialog::DeleteProfile { id, sessions: 1, .. }) if id == profile.id
    )));
    assert_eq!(state.read_with(cx, |s, _| s.catalog.profiles.len()), 2);
    assert!(
        h.credentials
            .get(CredentialKey::password(profile.id))
            .expect("get")
            .is_some()
    );
    root.update(cx, |r, cx| r.delete_profile(profile.id, cx));
    wait_until(cx, "profile deleted", |cx| {
        state.read_with(cx, |s, _| s.catalog.profiles.len() == 1)
    });
    assert!(root.read_with(cx, |r, _| r.dialog.is_none()));
    // The saved password is gone; the session is still open.
    assert!(
        h.credentials
            .get(CredentialKey::password(profile.id))
            .expect("get")
            .is_none()
    );
    assert!(h.sessions_alive(&[session]));
    assert!(state.read_with(cx, |s, _| s.session(session).is_some()));
    h.shutdown();
}
