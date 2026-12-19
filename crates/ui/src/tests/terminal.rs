//! Terminal alerts in connected mock sessions.

use super::*;
use crate::state::SessionView;
use domain::ProfileId;
use gpui::ClipboardItem;
use session_manager::SessionEvent;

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
