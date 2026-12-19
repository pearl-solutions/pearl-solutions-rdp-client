//! All-window session overview and explicit recovery of a lost connection.

use super::*;
use domain::{ProfileId, SessionKind, SessionSnapshot};
use protocol_api::EngineCommand;
use session_manager::SessionEvent;

fn remote_end(h: &Harness, session: SessionId) {
    // The echo mock reports a remote close for this input.
    h.services
        .sessions()
        .send(session, EngineCommand::TerminalInput(b"exit".to_vec()))
        .unwrap();
}

fn open_dashboard(h: &Harness, cx: &mut VisualTestContext) {
    cx.run_until_parked();
    click_inside(cx, "dashboard-button");
    assert!(
        h.root
            .read_with(cx, |r, _| matches!(r.dialog, Some(Dialog::Dashboard { .. })))
    );
    assert!(cx.debug_bounds("session-dashboard").is_some());
}

#[gpui::test]
fn dashboard_updates_while_open_and_loss_notice_reconnects_only_on_click(cx: &mut TestAppContext) {
    let (h, cx) = Harness::new(cx, "dashboard-loss");
    cx.simulate_resize(size(px(720.0), px(480.0)));
    let id = file_explorer::open_session(&h, cx, ProfileId::new(), Protocol::Ssh, None);
    h.root.update(cx, |root, cx| root.detach(id, cx));
    open_dashboard(&h, cx);
    click_inside(cx, "dashboard-attention");
    assert!(cx.debug_bounds("dashboard-empty").is_some());
    remote_end(&h, id);
    wait_until(cx, "actionable loss notice", |cx| {
        h.state
            .read_with(cx, |s, _| s.notices.iter().any(|n| n.lost_session == Some(id)))
    });
    assert!(cx.debug_bounds("dashboard-retry").is_some());
    assert!(h.root.read_with(cx, |r, _| matches!(
        r.dialog,
        Some(Dialog::Dashboard { attention_only: true })
    )));
    assert_eq!(h.active_tab(cx), None);
    click_inside(cx, "dashboard-view");
    assert_eq!(h.active_tab(cx), Some(id));
    assert_eq!(
        h.services.sessions().snapshot(id).unwrap().status,
        SessionStatus::Disconnected
    );
    click_inside(cx, "notice-retry");
    wait_status(&h, cx, id, &SessionStatus::Connected);
    h.state.read_with(cx, |s, _| {
        assert!(s.notices.is_empty());
        assert_eq!(s.sessions.len(), 1);
        assert!(!s.session(id).unwrap().needs_attention());
    });
    h.state.update(cx, |s, cx| s.close_session(id, cx));
    wait_until(cx, "connected session closed", |cx| {
        h.state.read_with(cx, |s, _| s.session(id).is_none())
    });
    assert!(h.state.read_with(cx, |s, _| s.notices.is_empty()));
    h.shutdown();
}

#[gpui::test]
fn explicit_disconnect_and_local_exit_stay_quiet_and_view_moves_only_the_tab(cx: &mut TestAppContext) {
    let (h, cx) = Harness::new(cx, "dashboard-move");
    let id = file_explorer::open_session(&h, cx, ProfileId::new(), Protocol::Ssh, None);
    let other = h.state.update(cx, |s, cx| {
        let other = s.workspace.add_window();
        assert!(s.workspace.move_tab(id, other));
        cx.notify();
        other
    });
    open_dashboard(&h, cx);
    assert_eq!(
        h.state.read_with(cx, |s, _| s.workspace.window_of(id)),
        Some(other)
    );
    click_inside(cx, "dashboard-view");
    assert_eq!(h.active_tab(cx), Some(id));
    assert_eq!(
        h.services.sessions().snapshot(id).unwrap().status,
        SessionStatus::Connected
    );
    h.services.sessions().disconnect(id).unwrap();
    wait_status(&h, cx, id, &SessionStatus::Disconnected);
    let local = file_explorer::open_session(&h, cx, ProfileId::new(), Protocol::Local, None);
    remote_end(&h, local);
    wait_status(&h, cx, local, &SessionStatus::Disconnected);
    open_dashboard(&h, cx);
    click_inside(cx, "dashboard-attention");
    assert!(cx.debug_bounds("dashboard-empty").is_some());
    assert!(h.state.read_with(cx, |s, _| s.notices.is_empty()));
    click_inside(cx, "dashboard-all");
    click_inside(cx, "dashboard-close");
    assert!(h.sessions_alive(&[local, id]));
    h.shutdown();
}

#[gpui::test]
fn connection_errors_remain_actionable_until_explicit_close(cx: &mut TestAppContext) {
    let (h, cx) = Harness::new(cx, "dashboard-failure");
    let profile = h.add_closed_profile(cx, "Closed", "test-only");
    h.root.update(cx, |r, cx| r.connect(profile, cx));
    let session = h.wait_refused_session(cx);
    open_dashboard(&h, cx);
    click_inside(cx, "dashboard-attention");
    assert!(cx.debug_bounds("dashboard-retry").is_some());
    h.state.update(cx, |s, cx| {
        assert!(s.session(session).unwrap().needs_attention());
        assert!(s.notices.iter().all(|n| n.lost_session.is_none()));
        s.close_session(session, cx);
    });
    wait_until(cx, "failed session removed", |cx| {
        h.state.read_with(cx, |s, _| s.session(session).is_none())
    });
    assert!(cx.debug_bounds("dashboard-empty").is_some());
    assert!(
        h.state
            .read_with(cx, |s, _| s.notices.iter().all(|n| n.lost_session.is_none()))
    );
    h.shutdown();
}

#[gpui::test]
fn loss_notices_are_bounded_and_dismissal_keeps_attention_until_recovery(cx: &mut TestAppContext) {
    let (h, cx) = Harness::new(cx, "dashboard-notices");
    h.state.update(cx, |s, cx| {
        for _ in 0..8 {
            let id = SessionId::new();
            s.on_session_event(
                SessionEvent::Opened(SessionSnapshot {
                    id,
                    profile_id: ProfileId::new(),
                    title: "Test session".into(),
                    protocol: Protocol::Rdp,
                    kind: SessionKind::Desktop,
                    status: SessionStatus::Connected,
                    started_at: None,
                    last_activity: None,
                }),
                cx,
            );
            s.on_session_event(
                SessionEvent::StatusChanged {
                    id,
                    status: SessionStatus::Disconnected,
                },
                cx,
            );
            s.on_session_event(SessionEvent::ConnectionLost { id }, cx);
            s.on_session_event(SessionEvent::ConnectionLost { id }, cx);
        }
        assert_eq!(s.notices.len(), 6);
        assert!(s.sessions.iter().all(|i| i.needs_attention()));
        assert!(s.notices.iter().all(|n| n.text == "RDP connection ended"));
        let dismissed = s.notices[0].lost_session.unwrap();
        s.dismiss_notice(s.notices[0].id, cx);
        s.on_session_event(SessionEvent::ConnectionLost { id: dismissed }, cx);
        assert_eq!(s.notices.len(), 5);
        assert!(s.session(dismissed).unwrap().needs_attention());
        let removed = s.notices[0].lost_session.unwrap();
        s.on_session_event(SessionEvent::Removed { id: removed }, cx);
        assert_eq!(s.notices.len(), 4);
        assert!(s.notices.iter().all(|n| n.lost_session != Some(removed)));
    });
    h.shutdown();
}
