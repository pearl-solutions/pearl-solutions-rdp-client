//! Prompts and cards: the update card, the About dialog and the FTPS
//! certificate prompt.

use super::*;

#[gpui::test]
fn update_card_follows_the_install_and_asks_before_closing_sessions(cx: &mut TestAppContext) {
    use crate::state::UpdatePhase;
    use application::AppEvent;

    let (h, cx) = Harness::new(cx, "update-card");
    let (state, root, window_id) = (h.state.clone(), h.root.clone(), h.window_id);
    let event = |cx: &mut VisualTestContext, event: AppEvent| {
        state.update(cx, |s, cx| s.on_app_event(event, cx));
        cx.run_until_parked();
    };
    let phase = |cx: &mut VisualTestContext| state.read_with(cx, |s, _| s.update.clone().map(|u| u.phase));

    event(
        cx,
        AppEvent::UpdateAvailable {
            version: "9.0.0".into(),
            page_url: "https://github.com/pearl-solutions/pearl-solutions-rdp-client/releases/tag/v9.0.0"
                .into(),
            installable: true,
            notes: vec![
                ("9.0.0".into(), "Features\n- ui: something new".into()),
                ("8.0.0".into(), "line\n".repeat(200)),
            ],
        },
    );
    assert_eq!(phase(cx), Some(UpdatePhase::Offered));
    // "What's new" lists the notes in a bounded section inside the card,
    // above its buttons.
    let card = cx.debug_bounds("update-card").expect("update card");
    let notes = cx.debug_bounds("update-whats-new").expect("notes shown");
    assert!(notes.size.height <= px(160.0), "{notes:?}");
    assert!(
        notes.top() >= card.top() && notes.bottom() <= card.bottom(),
        "{notes:?} {card:?}"
    );
    let install = cx.debug_bounds("update-install").expect("install button");
    assert!(notes.bottom() <= install.top(), "{notes:?} {install:?}");

    // "Install and restart": progress, then a failure keeps the offer with
    // the reason, and "Later" is refused while installing.
    state.update(cx, |s, cx| s.install_update(window_id, cx));
    event(
        cx,
        AppEvent::UpdateProgress {
            done: 512,
            total: Some(1024),
        },
    );
    assert_eq!(
        phase(cx),
        Some(UpdatePhase::Installing {
            done: 512,
            total: Some(1024)
        })
    );
    state.update(cx, |s, cx| s.dismiss_update(cx));
    assert!(phase(cx).is_some());
    event(
        cx,
        AppEvent::UpdateFailed {
            message: "the downloaded archive does not match its SHA-256 checksum".into(),
        },
    );
    let offer = state.read_with(cx, |s, _| s.update.clone()).expect("offer kept");
    assert_eq!(offer.phase, UpdatePhase::Offered);
    assert!(offer.error.is_some_and(|e| e.contains("SHA-256")));

    // With a session open, the installed update asks before restarting
    // (restarting closes sessions); nothing quits on its own.
    let profile = h.create_ssh_profile(cx, "saved-test-secret");
    root.update(cx, |r, cx| r.connect(profile, cx));
    let _session = h.wait_refused_session(cx);
    state.update(cx, |s, cx| s.install_update(window_id, cx));
    event(
        cx,
        AppEvent::UpdateInstalled {
            version: "9.0.0".into(),
        },
    );
    assert_eq!(phase(cx), Some(UpdatePhase::Installed));
    assert!(root.read_with(cx, |r, _| matches!(r.dialog, Some(Dialog::RestartForUpdate))));
    assert_eq!(state.read_with(cx, |s, _| s.sessions.len()), 1);

    // "Later" closes the dialog and the card; the session stays.
    root.update(cx, |r, cx| {
        r.dialog = None;
        cx.notify();
    });
    state.update(cx, |s, cx| s.dismiss_update(cx));
    assert_eq!(phase(cx), None);
    assert_eq!(state.read_with(cx, |s, _| s.sessions.len()), 1);
    h.shutdown();
}

#[gpui::test]
fn about_shows_the_build_and_copies_it_without_the_path(cx: &mut TestAppContext) {
    let (h, cx) = Harness::new(cx, "about");
    let path = format!("/home/someone/{}/app", "long-folder-name/".repeat(20));
    h.state.update(cx, |state, _| {
        state.build = BuildInfo {
            version: "1.2.3",
            commit: "0123456789ab",
            commit_date: "2026-01-02",
            modified: true,
            built_at: "2026-01-03 04:05 UTC",
            profile: "release",
            target: "x86_64-unknown-linux-gnu",
            rustc: "1.90.0",
            freerdp: Some("3.1.0".to_owned()),
            executable: Some(PathBuf::from(path)),
        };
    });
    // The smallest window: the buttons stay inside whatever the path.
    cx.simulate_resize(size(px(720.0), px(480.0)));
    cx.run_until_parked();
    let click = |cx: &mut VisualTestContext, selector: &'static str| {
        let bounds = cx.debug_bounds(selector).expect(selector);
        assert!(
            bounds.top() >= px(0.0) && bounds.bottom() <= px(480.0),
            "{selector} outside the window: {bounds:?}"
        );
        cx.simulate_click(bounds.center(), gpui::Modifiers::default());
        cx.run_until_parked();
    };

    click(cx, "about-button");
    assert!(h.root.read_with(cx, |r, _| matches!(
        r.dialog,
        Some(Dialog::About { copied: false })
    )));
    // Not clicked: it would ask GitHub.
    let updates = cx.debug_bounds("about-updates").expect("check for updates");
    assert!(updates.bottom() <= px(480.0), "{updates:?}");
    for selector in ["about-language-system", "about-language-de"] {
        let chip = cx.debug_bounds(selector).expect(selector);
        assert!(chip.bottom() <= updates.top(), "{selector}: {chip:?}");
    }
    click(cx, "about-copy");
    assert!(h.root.read_with(cx, |r, _| matches!(
        r.dialog,
        Some(Dialog::About { copied: true })
    )));
    let copied = cx
        .read_from_clipboard()
        .and_then(|item| item.text())
        .expect("text copied");
    assert!(copied.contains("Version: 1.2.3"), "{copied}");
    assert!(copied.contains("Commit: 0123456789ab"), "{copied}");
    assert!(!copied.contains("someone"), "{copied}");
    click(cx, "about-close");
    assert!(h.root.read_with(cx, |r, _| r.dialog.is_none()));

    // The button is reachable behind a dialog: it must not replace it.
    h.root.update(cx, |root, cx| {
        root.dialog = Some(Dialog::Quit);
        cx.notify();
    });
    cx.run_until_parked();
    click(cx, "about-button");
    assert!(
        h.root
            .read_with(cx, |r, _| matches!(r.dialog, Some(Dialog::Quit)))
    );
    h.shutdown();
}

#[gpui::test]
fn ftps_certificate_prompt_shows_the_problem_and_lists_the_trusted_host(cx: &mut TestAppContext) {
    use application::{TrustDecision, TrustReason, TrustSubject};
    use protocol_api::{TlsCertificate, TlsCertificateProblem, TrustOutcome};

    let (h, cx) = Harness::new(cx, "ftps-trust");
    cx.simulate_resize(size(px(1000.0), px(700.0)));
    let verifier = h.services.trust_verifier();
    let certificate = |fingerprint: &str| TlsCertificate {
        host: "ftp.example.test".into(),
        port: 21,
        protocol: Protocol::Ftp,
        common_name: "ftp.example.test".into(),
        subject: "CN=ftp.example.test".into(),
        issuer: "CN=Example Test CA".into(),
        fingerprint: fingerprint.into(),
        problem: TlsCertificateProblem::UnknownIssuer,
        name_mismatch: false,
    };
    let state = h.state.clone();
    let ask = |fingerprint: &str, decision: TrustDecision, cx: &mut VisualTestContext| {
        let task = h
            .runtime
            .spawn(verifier.verify_tls_certificate(SessionId::new(), certificate(fingerprint)));
        wait_until(cx, "certificate prompt", |cx| {
            state.read_with(cx, |s, _| !s.prompts.is_empty())
        });
        // The prompt is drawn while it waits for the answer.
        cx.run_until_parked();
        let prompt = state.read_with(cx, |s, _| s.prompts[0].clone());
        assert!(matches!(prompt.subject, TrustSubject::TlsCertificate(_)));
        let content = crate::root::prompt_content(&prompt);
        state.update(cx, |s, cx| s.answer_prompt(decision, cx));
        let outcome = h.runtime.block_on(task).expect("join");
        (prompt.reason, content, outcome)
    };

    let (reason, (title, lines, changed), outcome) = ask("SHA256:aa", TrustDecision::AcceptAndRemember, cx);
    assert!(matches!(reason, TrustReason::Unknown { .. }));
    assert_eq!(title, "Untrusted FTPS certificate");
    assert!(!changed);
    assert!(lines.iter().any(|l| l == "Fingerprint: SHA256:aa"));
    assert!(lines.iter().any(|l| l.contains("unknown or untrusted authority")));
    assert_eq!(outcome, TrustOutcome::Trusted);

    let (reason, (title, lines, changed), outcome) = ask("SHA256:bb", TrustDecision::Reject, cx);
    assert!(matches!(reason, TrustReason::Changed { .. }));
    assert_eq!(title, "FTPS certificate changed");
    assert!(changed);
    assert!(lines.iter().any(|l| l == "Previously trusted: SHA256:aa"));
    assert_eq!(outcome, TrustOutcome::Changed);

    // The remembered certificate is listed with the other known hosts.
    h.root.update(cx, |root, cx| root.open_known_hosts(cx));
    let root = h.root.clone();
    wait_until(cx, "known hosts loaded", |cx| {
        root.read_with(cx, |r, _| matches!(&r.dialog, Some(Dialog::KnownHosts(Some(_)))))
    });
    let hosts = root.read_with(cx, |r, _| match &r.dialog {
        Some(Dialog::KnownHosts(Some(hosts))) => hosts.clone(),
        _ => Vec::new(),
    });
    assert_eq!(hosts.len(), 1);
    assert_eq!(
        (
            hosts[0].protocol,
            hosts[0].key_type.as_str(),
            hosts[0].fingerprint.as_str()
        ),
        (Protocol::Ftp, "x509", "SHA256:aa")
    );
    h.shutdown();
}

#[gpui::test]
fn gateway_certificate_prompt_names_the_gateway_and_remembers_its_endpoint(cx: &mut TestAppContext) {
    use application::{TrustDecision, TrustSubject};
    use protocol_api::{RdpCertificate, TrustOutcome};

    let (h, cx) = Harness::new(cx, "gateway-trust");
    cx.simulate_resize(size(px(1000.0), px(700.0)));
    let verifier = h.services.trust_verifier();
    let task = h.runtime.spawn(verifier.verify_rdp_certificate(
        SessionId::new(),
        RdpCertificate {
            host: "gw.example.test".into(),
            port: 443,
            gateway: true,
            common_name: "gw.example.test".into(),
            subject: "CN=gw.example.test".into(),
            issuer: "CN=Example Test CA".into(),
            fingerprint: "aa:bb".into(),
            name_mismatch: false,
        },
    ));
    let state = h.state.clone();
    wait_until(cx, "certificate prompt", |cx| {
        state.read_with(cx, |s, _| !s.prompts.is_empty())
    });
    cx.run_until_parked();
    let prompt = state.read_with(cx, |s, _| s.prompts[0].clone());
    assert!(matches!(&prompt.subject, TrustSubject::RdpCertificate(c) if c.gateway));
    let (title, lines, changed) = crate::root::prompt_content(&prompt);
    assert_eq!(title, "Untrusted RD Gateway certificate");
    assert!(!changed);
    assert!(lines.iter().any(|l| l == "RD Gateway: gw.example.test:443"));
    assert!(lines.iter().any(|l| l.contains("not of the remote computer")));
    state.update(cx, |s, cx| s.answer_prompt(TrustDecision::AcceptAndRemember, cx));
    assert_eq!(h.runtime.block_on(task).expect("join"), TrustOutcome::Trusted);

    // Remembered under the gateway's host and port.
    h.root.update(cx, |root, cx| root.open_known_hosts(cx));
    let root = h.root.clone();
    wait_until(cx, "known hosts loaded", |cx| {
        root.read_with(cx, |r, _| matches!(&r.dialog, Some(Dialog::KnownHosts(Some(_)))))
    });
    let hosts = root.read_with(cx, |r, _| match &r.dialog {
        Some(Dialog::KnownHosts(Some(hosts))) => hosts.clone(),
        _ => Vec::new(),
    });
    assert_eq!(hosts.len(), 1);
    assert_eq!(
        (hosts[0].protocol, hosts[0].host.as_str(), hosts[0].port),
        (Protocol::Rdp, "gw.example.test", 443)
    );
    h.shutdown();
}

fn release_escape(cx: &mut VisualTestContext) {
    cx.simulate_event(gpui::KeyUpEvent {
        keystroke: gpui::Keystroke::parse("escape").expect("keystroke"),
    });
}

fn press_escape(cx: &mut VisualTestContext) {
    cx.simulate_keystrokes("escape");
    release_escape(cx);
}

#[gpui::test]
fn escape_cancels_the_dialog_in_front(cx: &mut TestAppContext) {
    use protocol_api::{TlsCertificate, TlsCertificateProblem, TrustOutcome};

    let (h, cx) = Harness::new(cx, "escape");
    cx.simulate_resize(size(px(1200.0), px(800.0)));
    let no_dialog = |cx: &mut VisualTestContext| h.root.read_with(cx, |r, _| r.dialog.is_none());

    // The terminal behind the dialog has the keyboard.
    let id = file_explorer::open_session(&h, cx, domain::ProfileId::new(), Protocol::Ssh, None);
    h.root.update(cx, |r, cx| r.request_close(id, cx));
    cx.run_until_parked();
    assert!(!no_dialog(cx));
    cx.simulate_keystrokes("shift-escape");
    assert!(!no_dialog(cx), "only Escape alone");
    press_escape(cx);
    assert!(no_dialog(cx));
    assert!(h.sessions_alive(&[id]), "Escape cancels, it does not close");
    // Without a dialog, Escape is left to the session.
    assert!(!h.root.update(cx, |r, cx| r.cancel_dialog(cx)));

    // From a field of the dialog.
    let profile = h.add_closed_profile(cx, "Closed", "");
    h.root.update(cx, |r, cx| r.connect(profile, cx));
    wait_until(cx, "credentials dialog", |cx| !no_dialog(cx));
    cx.simulate_input("typed");
    press_escape(cx);
    assert!(no_dialog(cx));
    assert_eq!(h.state.read_with(cx, |s, _| s.sessions.len()), 1);

    // The dialog closes before the search behind it is cleared.
    focus_search(&h.root, cx);
    cx.simulate_input("clo");
    h.root.update(cx, |r, cx| {
        r.dialog = Some(Dialog::About { copied: false });
        cx.notify();
    });
    cx.run_until_parked();
    let search =
        |cx: &mut VisualTestContext| h.root.read_with(cx, |r, cx| r.search.read(cx).text().to_string());
    cx.simulate_keystrokes("escape escape");
    release_escape(cx);
    assert!(no_dialog(cx));
    assert_eq!(search(cx), "clo", "not cleared by a held key");
    press_escape(cx);
    assert_eq!(search(cx), "");

    // A trust prompt is refused, never accepted, and hides the dialog.
    h.root.update(cx, |r, _| r.dialog = Some(Dialog::Quit));
    // Several wait: one press refuses one, however long the key is held.
    let verify = |name: &str| {
        h.runtime
            .spawn(h.services.trust_verifier().verify_tls_certificate(
                SessionId::new(),
                TlsCertificate {
                    host: name.into(),
                    port: 21,
                    protocol: Protocol::Ftp,
                    common_name: name.into(),
                    subject: format!("CN={name}"),
                    issuer: "CN=Example Test CA".into(),
                    fingerprint: "SHA256:aa".into(),
                    problem: TlsCertificateProblem::UnknownIssuer,
                    name_mismatch: false,
                },
            ))
    };
    let prompts = |cx: &mut VisualTestContext| h.state.read_with(cx, |s, _| s.prompts.len());
    let first = verify("one.example.test");
    wait_until(cx, "certificate prompt", |cx| prompts(cx) == 1);
    let second = verify("two.example.test");
    wait_until(cx, "second prompt", |cx| prompts(cx) == 2);
    cx.simulate_keystrokes("escape escape escape");
    assert_ne!(h.runtime.block_on(first).expect("join"), TrustOutcome::Trusted);
    assert_eq!(prompts(cx), 1, "the second one was not answered");
    release_escape(cx);
    press_escape(cx);
    assert_ne!(h.runtime.block_on(second).expect("join"), TrustOutcome::Trusted);
    assert!(!no_dialog(cx), "one Escape closes one dialog");
    press_escape(cx);
    assert!(no_dialog(cx));

    // The release went to another window: the next press works again.
    h.root.update(cx, |r, _| r.dialog = Some(Dialog::Quit));
    cx.simulate_keystrokes("escape");
    std::thread::sleep(Duration::from_millis(2100));
    h.root.update(cx, |r, _| r.dialog = Some(Dialog::Quit));
    cx.simulate_keystrokes("escape");
    assert!(no_dialog(cx));
    h.shutdown();
}

#[gpui::test]
fn unreadable_connections_are_reported_once(cx: &mut TestAppContext) {
    let (h, cx) = Harness::new(cx, "unreadable");
    let notices = h.state.update(cx, |s, cx| {
        s.report_unreadable_profiles(0, cx);
        assert!(s.notices.is_empty());
        s.report_unreadable_profiles(2, cx);
        s.catalog.unreadable_profiles = 2;
        s.report_unreadable_profiles(2, cx);
        s.notices.iter().map(|n| n.text.clone()).collect::<Vec<_>>()
    });
    assert_eq!(notices.len(), 1);
    assert!(
        notices[0].starts_with("2 saved connections cannot be read"),
        "{notices:?}"
    );
    h.shutdown();
}
