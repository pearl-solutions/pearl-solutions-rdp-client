//! Group launch and batch editing through the real sidebar and dialogs.

use super::*;

#[gpui::test]
fn connect_group_previews_remote_profiles_and_prompts_in_order(cx: &mut TestAppContext) {
    let (h, cx) = Harness::new(cx, "connect-group");
    cx.simulate_resize(size(px(1040.), px(700.)));
    let group = GroupId::new();
    h.add_group(cx, group, "Lab");
    let a = h.add_profile(cx, "Alpha", "a.example.invalid", &[], Some(group));
    let b = h.add_profile(cx, "Beta", "b.example.invalid", &[], Some(group));
    let c = h.add_profile(cx, "Gamma", "c.example.invalid", &[], Some(group));
    h.add_profile(cx, "Other", "other.example.invalid", &[], None);
    let mut local = ProfileDraft::new(Protocol::Local);
    local.name = "Shell".into();
    local.group_id = Some(group);
    h.runtime
        .block_on(h.services.save_profile(None, local, SecretUpdate::Keep))
        .expect("local");
    h.reload(cx);
    click_inside(cx, "group-connect-0");
    assert!(cx.debug_bounds("selection-row-2").is_some());
    assert!(cx.debug_bounds("selection-row-3").is_none());
    click_inside(cx, "selection-cancel");
    assert!(h.services.sessions().is_empty());
    click_inside(cx, "group-connect-0");
    click_inside(cx, "selection-row-1");
    click_inside(cx, "selection-submit");
    for id in [a.id, c.id] {
        wait_until(cx, "next selected profile", |cx| {
            h.root.read_with(
                cx,
                |r, _| matches!(&r.dialog, Some(Dialog::Credentials { profile, .. }) if profile.id == id),
            )
        });
        h.root.update(cx, |r, cx| r.close_credentials(cx));
    }
    assert!(
        h.root
            .read_with(cx, |r, _| r.dialog.is_none() && r.connect_queue.is_empty())
    );
    assert!(h.services.sessions().is_empty());

    focus_search(&h.root, cx);
    cx.simulate_input("beta");
    cx.run_until_parked();
    click_inside(cx, "group-connect-0");
    assert!(h.root.read_with(
        cx,
        |r, _| matches!(&r.dialog, Some(Dialog::Selection(s)) if s.ids() == [b.id])
    ));
    click_inside(cx, "selection-submit");
    wait_until(cx, "filtered selection", |cx| {
        h.root.read_with(
            cx,
            |r, _| matches!(&r.dialog, Some(Dialog::Credentials { profile, .. }) if profile.id == b.id),
        )
    });
    h.root.update(cx, |r, cx| r.close_credentials(cx));
    h.shutdown();
}

#[gpui::test]
fn group_over_capacity_waits_for_confirmation_before_opening_anything(cx: &mut TestAppContext) {
    let mut config = AppConfig::default();
    config.limits.max_sessions = 1;
    let (h, cx) = Harness::with_config(cx, "group-limit", None, &config);
    cx.simulate_resize(size(px(1040.), px(700.)));
    let group = GroupId::new();
    h.add_group(cx, group, "Lab");
    let a = h.add_profile(cx, "Alpha", "a.example.invalid", &[], Some(group));
    h.add_profile(cx, "Beta", "b.example.invalid", &[], Some(group));
    for action in ["workspace-limit-cancel", "workspace-partial"] {
        click_inside(cx, "group-connect-0");
        click_inside(cx, "selection-submit");
        assert!(h.root.read_with(cx, |r, _| matches!(
            r.dialog,
            Some(Dialog::WorkspaceCapacity { .. })
        ) && r.connect_queue.is_empty()));
        assert!(h.services.sessions().is_empty());
        click_inside(cx, action);
    }
    wait_until(cx, "only the first prompt", |cx| {
        h.root.read_with(
            cx,
            |r, _| matches!(&r.dialog, Some(Dialog::Credentials { profile, .. }) if profile.id == a.id),
        )
    });
    h.root.update(cx, |r, cx| r.close_credentials(cx));
    assert!(
        h.root
            .read_with(cx, |r, _| r.dialog.is_none() && r.connect_queue.is_empty())
    );
    h.shutdown();
}

#[gpui::test]
fn batch_edit_applies_only_to_selected_rows_and_pins_them_above_groups(cx: &mut TestAppContext) {
    let (h, cx) = Harness::new(cx, "batch-edit");
    cx.simulate_resize(size(px(1040.), px(700.)));
    let group = GroupId::new();
    h.add_group(cx, group, "Lab");
    let a = h.add_profile(cx, "Alpha", "a.example.invalid", &["old"], None);
    let b = h.add_profile(cx, "Beta", "b.example.invalid", &["unchanged"], None);
    let c = h.add_profile(cx, "Gamma", "c.example.invalid", &[], None);

    click_inside(cx, "batch-select");
    click_inside(cx, "selection-submit");
    assert!(cx.debug_bounds("batch-apply").is_none());
    click_inside(cx, "select-all");
    click_inside(cx, "selection-row-1");
    click_inside(cx, "selection-submit");
    click_inside(cx, "batch-back");
    click_inside(cx, "selection-submit");
    click_inside(cx, "batch-apply");
    assert!(cx.debug_bounds("hd").is_none());
    click_inside(cx, "batch-group-0");
    click_inside(cx, "pin");
    click_inside(cx, "blue");
    click_inside(cx, "replace-tags");
    h.root.update(cx, |r, cx| {
        let Some(Dialog::BatchEdit(edit)) = &r.dialog else {
            panic!("edit")
        };
        edit.tags.update(cx, |tags, cx| tags.set_text("fast, test ", cx));
    });
    click_inside(cx, "batch-apply");
    wait_until(cx, "batch reloaded", |cx| {
        h.state.read_with(cx, |s, _| s.catalog.details.len() == 2)
    });
    h.state.read_with(cx, |s, _| {
        let catalog = &s.catalog;
        for id in [a.id, c.id] {
            let p = catalog.profiles.iter().find(|p| p.id == id).expect("profile");
            assert_eq!(p.group_id, Some(group));
            assert_eq!(p.tags, ["fast", "test"]);
            let details = &catalog.details[&id];
            assert!(details.favorite);
            assert_eq!(details.color, Some(domain::ProfileColor::Blue));
        }
        assert!(catalog.profiles.contains(&b));
    });
    assert!(cx.debug_bounds("favorite-tags").is_some());
    // A favorite is listed once, under FAVORITES, not again in its group.
    let ids = h.root.read_with(cx, |r, cx| {
        r.launcher_profiles(cx)
            .into_iter()
            .map(|p| p.id)
            .collect::<Vec<_>>()
    });
    assert_eq!(ids, [a.id, c.id, b.id]);
    h.state.update(cx, |s, cx| s.toggle_group(Some(group), cx));
    let ids = h.root.read_with(cx, |r, cx| {
        r.launcher_profiles(cx)
            .into_iter()
            .map(|p| p.id)
            .collect::<Vec<_>>()
    });
    assert_eq!(ids, [a.id, c.id, b.id]);
    focus_search(&h.root, cx);
    cx.simulate_input("fast");
    cx.run_until_parked();
    click_inside(cx, "batch-select");
    assert!(cx.debug_bounds("selection-row-1").is_some());
    click_inside(cx, "select-all");
    assert!(h.root.read_with(
        cx,
        |r, _| matches!(&r.dialog, Some(Dialog::Selection(s)) if s.ids() == [a.id,c.id])
    ));
    click_inside(cx, "selection-submit");
    click_inside(cx, "unpin");
    click_inside(cx, "batch-cancel");
    assert_eq!(
        h.runtime.block_on(h.services.load()).expect("load").details.len(),
        2
    );
    h.shutdown();
}

#[gpui::test]
fn rdp_only_edit_exposes_resolution_and_preserves_unchecked_tags(cx: &mut TestAppContext) {
    let (h, cx) = Harness::new(cx, "batch-rdp");
    cx.simulate_resize(size(px(720.), px(480.)));
    for index in 0..8 {
        h.add_group(cx, GroupId::new(), &format!("Group name {index}"));
    }
    for name in ["Alpha", "Beta"] {
        let mut draft = ProfileDraft::new(Protocol::Rdp);
        draft.name = name.into();
        draft.host = "rdp.example.invalid".into();
        draft.tags = vec!["kept".into()];
        h.runtime
            .block_on(h.services.save_profile(None, draft, SecretUpdate::Keep))
            .expect("save");
    }
    h.reload(cx);
    click_inside(cx, "batch-select");
    click_inside(cx, "select-all");
    click_inside(cx, "select-none");
    click_inside(cx, "select-all");
    click_inside(cx, "selection-submit");
    for id in ["hd", "replace-tags", "replace-tags"] {
        let options = cx.debug_bounds("batch-options").expect("visible options");
        let control = cx.debug_bounds(id).expect("option");
        assert!(
            control.bottom() <= options.bottom(),
            "{id} clipped at {control:?} in {options:?}"
        );
        click_inside(cx, id);
    }
    click_inside(cx, "batch-apply");
    assert!(h.root.read_with(cx, |r, _| r.dialog.is_none()));
    wait_until(cx, "RDP settings applied", |cx| {
        h.state.read_with(cx, |s, _| {
            s.catalog.profiles.iter().all(|p| {
                matches!(&p.options, ConnectionOptions::Rdp(rdp) if (rdp.width, rdp.height) == (1280,720))
                    && p.tags == ["kept"]
            })
        })
    });
    assert!(h.services.sessions().is_empty());
    h.shutdown();
}
