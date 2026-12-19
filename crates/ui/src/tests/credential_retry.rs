//! Credentials asked again after a refusal, against an in-process SSH
//! server that records every attempt: a refused secret is never sent twice
//! and nothing is sent without the user submitting the dialog.

use application::{CredentialNeed, TrustDecision};
use domain::{SshAuthMethod, SshOptions};
use russh::keys::ssh_key::LineEnding;
use russh::keys::{Algorithm, PrivateKey};
use russh::server::{Auth, Msg, Session};
use russh::{Channel, ChannelId};

use super::*;
use crate::state::ReconnectAction;
use crate::text_input::TextInput;

/// Passwords received by the test server, in order.
type Attempts = Arc<std::sync::Mutex<Vec<String>>>;

/// Accepts the user `tester` with the password `pw`.
struct SshServer(Attempts);

impl russh::server::Handler for SshServer {
    type Error = russh::Error;

    async fn auth_password(&mut self, user: &str, password: &str) -> Result<Auth, Self::Error> {
        if let Ok(mut attempts) = self.0.lock() {
            attempts.push(password.to_owned());
        }
        Ok(if user == "tester" && password == "pw" {
            Auth::Accept
        } else {
            Auth::reject()
        })
    }

    async fn channel_open_session(
        &mut self,
        _channel: Channel<Msg>,
        reply: russh::server::ChannelOpenHandle,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        reply.accept().await;
        Ok(())
    }

    async fn pty_request(
        &mut self,
        channel: ChannelId,
        _term: &str,
        _cols: u32,
        _rows: u32,
        _width: u32,
        _height: u32,
        _modes: &[(russh::Pty, u32)],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        session.channel_success(channel)?;
        Ok(())
    }

    async fn shell_request(&mut self, channel: ChannelId, session: &mut Session) -> Result<(), Self::Error> {
        session.channel_success(channel)?;
        Ok(())
    }
}

async fn start_server() -> (u16, Attempts) {
    let attempts = Attempts::default();
    let recorded = Arc::clone(&attempts);
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let config = Arc::new(russh::server::Config {
        keys: vec![PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519).expect("key")],
        auth_rejection_time: Duration::from_millis(10),
        auth_rejection_time_initial: Some(Duration::ZERO),
        ..Default::default()
    });
    tokio::spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            let config = Arc::clone(&config);
            let handler = SshServer(Arc::clone(&recorded));
            tokio::spawn(async move {
                if let Ok(session) = russh::server::run_stream(config, socket, handler).await {
                    let _ = session.await;
                }
            });
        }
    });
    (port, attempts)
}

fn sent(attempts: &Attempts) -> Vec<String> {
    attempts.lock().expect("attempts").clone()
}

fn typed(secret: &str) -> application::ConnectCredentials {
    application::ConnectCredentials {
        username: None,
        secret: Some(SecretString::from(secret)),
        remember: false,
    }
}

/// The open dialog asking again for credentials.
struct Asked {
    session: SessionId,
    need: CredentialNeed,
    username: String,
    secret: Entity<TextInput>,
    remember: bool,
    error: Option<String>,
}

impl Harness {
    fn add_ssh_profile(
        &self,
        cx: &mut VisualTestContext,
        port: u16,
        auth: SshAuthMethod,
        secret: SecretUpdate,
    ) -> ConnectionProfile {
        let mut draft = ProfileDraft::new(Protocol::Ssh);
        draft.name = "Server".to_owned();
        draft.host = "127.0.0.1".to_owned();
        draft.port = port;
        draft.username = "tester".to_owned();
        draft.options = ConnectionOptions::Ssh(SshOptions {
            auth,
            connect_timeout_secs: 10,
            keepalive_interval_secs: 0,
            ..SshOptions::default()
        });
        let profile = self
            .runtime
            .block_on(self.services.save_profile(None, draft, secret))
            .expect("save profile");
        self.reload(cx);
        profile
    }

    /// Trusts the key of the test server when asked. Returns the prompt.
    fn trust_server(&self, cx: &mut VisualTestContext) -> application::TrustPrompt {
        let state = &self.state;
        wait_until(cx, "host key prompt", |cx| {
            state.read_with(cx, |s, _| !s.prompts.is_empty())
        });
        let prompt = state.read_with(cx, |s, _| s.prompts[0].clone());
        state.update(cx, |s, cx| {
            s.answer_prompt(TrustDecision::AcceptAndRemember, cx);
        });
        prompt
    }

    fn asked(&self, cx: &mut VisualTestContext) -> Option<Asked> {
        self.root.read_with(cx, |r, cx| match &r.dialog {
            Some(Dialog::Credentials {
                need,
                username,
                secret,
                remember,
                retry: Some(retry),
                ..
            }) => Some(Asked {
                session: retry.session,
                need: *need,
                username: username.read(cx).text().to_owned(),
                secret: secret.clone(),
                remember: *remember,
                error: retry.error.clone(),
            }),
            _ => None,
        })
    }

    fn wait_asked(&self, cx: &mut VisualTestContext) -> Asked {
        wait_until(cx, "credentials asked again", |cx| self.asked(cx).is_some());
        self.asked(cx).expect("asked")
    }

    /// Waits until the session failed and it is known whether other
    /// credentials can help.
    fn wait_failed(&self, cx: &mut VisualTestContext, session: SessionId) -> ReconnectAction {
        let state = &self.state;
        wait_until(cx, "failure examined", |cx| {
            state.read_with(cx, |s, _| {
                s.session(session)
                    .is_some_and(|i| matches!(i.snapshot.status, SessionStatus::Failed(_)))
                    && s.reconnect_action(session).is_some()
            })
        });
        state
            .read_with(cx, |s, _| s.reconnect_action(session))
            .expect("action")
    }

    /// Lets every observer run again, as any later event does.
    fn poke(&self, cx: &mut VisualTestContext) {
        self.state.update(cx, |_, cx| cx.notify());
        cx.run_until_parked();
    }
}

fn click(cx: &mut VisualTestContext, selector: &'static str) {
    let bounds = cx.debug_bounds(selector).expect(selector);
    cx.simulate_click(bounds.center(), gpui::Modifiers::default());
    cx.run_until_parked();
}

fn is_focused(cx: &mut VisualTestContext, input: &Entity<TextInput>) -> bool {
    let handle = input.read_with(cx, |i, cx| i.focus_handle(cx));
    cx.update(|window, _| handle.is_focused(window))
}

#[gpui::test]
fn refused_password_is_asked_again_and_never_resent(cx: &mut TestAppContext) {
    let (h, cx) = Harness::new(cx, "refused-password");
    let (port, attempts) = h.runtime.block_on(start_server());
    let old = SecretUpdate::Set(SecretString::from("old"));
    let profile = h.add_ssh_profile(cx, port, SshAuthMethod::Password, old);
    h.root.update(cx, |r, cx| r.connect(profile.clone(), cx));
    h.trust_server(cx);

    // The dialog opens over the failed session, ready for a new password.
    let asked = h.wait_asked(cx);
    let session = asked.session;
    assert_eq!(h.active_tab(cx), Some(session));
    assert_eq!(asked.need, CredentialNeed::UsernameAndPassword);
    assert_eq!(asked.username, "tester");
    assert_eq!(asked.secret.read_with(cx, |i, _| i.text().to_owned()), "");
    assert!(asked.remember, "a refused saved password is replaced by default");
    cx.run_until_parked();
    assert!(is_focused(cx, &asked.secret));

    // Cancel: what was typed is dropped, the session stays failed, and the
    // dialog does not come back by itself.
    cx.simulate_input("abandoned");
    click(cx, "cred-cancel");
    assert!(h.asked(cx).is_none());
    assert_eq!(asked.secret.read_with(cx, |i, _| i.text().to_owned()), "");
    h.poke(cx);
    assert!(h.asked(cx).is_none());
    assert!(matches!(
        h.state.read_with(cx, |s, _| s.reconnect_action(session)),
        Some(ReconnectAction::AskCredentials(_))
    ));

    // The dashboard, session menu and banner ask again instead of sending
    // the refused password.
    h.root.update(cx, |r, cx| r.open_dashboard(cx));
    cx.run_until_parked();
    click(cx, "dashboard-retry");
    assert_eq!(h.wait_asked(cx).session, session);
    click(cx, "cred-cancel");
    h.root.update(cx, |r, cx| r.reconnect_session(session, cx));
    assert_eq!(h.wait_asked(cx).session, session);
    click(cx, "cred-cancel");
    click(cx, "banner-reconnect");
    h.wait_asked(cx);

    // Enter with an empty password sends nothing.
    cx.run_until_parked();
    cx.simulate_keystrokes("enter");
    let asked = h.wait_asked(cx);
    assert!(asked.error.is_some());
    assert_eq!(sent(&attempts), ["old"]);

    // Refused again: the dialog opens again, once, for the new failure.
    cx.simulate_input("wrong");
    cx.simulate_keystrokes("enter");
    assert_eq!(asked.secret.read_with(cx, |i, _| i.text().to_owned()), "");
    wait_until(cx, "second refusal", |_| sent(&attempts).len() == 2);
    let secret = &asked.secret;
    wait_until(cx, "dialog of the second refusal", |cx| {
        h.asked(cx).is_some_and(|a| a.secret != *secret)
    });

    // Accepted: same session, same tab, and the new password is saved.
    cx.run_until_parked();
    cx.simulate_input("pw");
    cx.simulate_keystrokes("enter");
    let state = &h.state;
    wait_until(cx, "connected", |cx| {
        state.read_with(cx, |s, _| {
            s.session(session)
                .is_some_and(|i| i.snapshot.status == SessionStatus::Connected)
        })
    });
    assert!(h.root.read_with(cx, |r, _| r.dialog.is_none()));
    assert_eq!(state.read_with(cx, |s, _| s.sessions.len()), 1);
    assert_eq!(h.active_tab(cx), Some(session));
    let credentials = &h.credentials;
    wait_until(cx, "password saved", |_| {
        credentials
            .get(CredentialKey::password(profile.id))
            .expect("get")
            .is_some_and(|s| s.expose() == "pw")
    });
    assert_eq!(sent(&attempts), ["old", "wrong", "pw"]);
    h.shutdown();
}

#[gpui::test]
fn credentials_are_not_asked_over_something_else(cx: &mut TestAppContext) {
    let (h, cx) = Harness::new(cx, "refused-blocked");
    let (port, attempts) = h.runtime.block_on(start_server());
    let profile = h.add_ssh_profile(cx, port, SshAuthMethod::Password, SecretUpdate::Keep);
    h.root.update(cx, |r, cx| r.connect(profile.clone(), cx));
    let (state, root) = (h.state.clone(), h.root.clone());
    wait_until(cx, "first credentials dialog", |cx| {
        root.read_with(cx, |r, _| matches!(r.dialog, Some(Dialog::Credentials { .. })))
    });
    root.update(cx, |r, cx| {
        if let Some(Dialog::Credentials { secret, .. }) = &r.dialog {
            secret.update(cx, |i, cx| i.set_text("wrong 0", cx));
        }
        r.submit_credentials(cx);
    });
    let mut prompt = h.trust_server(cx);
    prompt.session = SessionId::new();
    let asked = h.wait_asked(cx);
    let session = asked.session;
    assert!(!asked.remember, "nothing is saved for this connection");
    root.update(cx, |r, cx| r.close_credentials(cx));

    // A failure while something else is in progress only updates the banner,
    // also once that is over.
    let blockers = ["dialog", "form", "trust prompt", "queue", "background"];
    for (n, blocker) in blockers.into_iter().enumerate() {
        match blocker {
            "dialog" => root.update(cx, |r, _| r.dialog = Some(Dialog::Quit)),
            "form" => root.update(cx, |r, cx| r.new_profile(Protocol::Ssh, None, cx)),
            "trust prompt" => state.update(cx, |s, _| s.prompts.push_back(prompt.clone())),
            "queue" => root.update(cx, |r, _| r.queue_busy = true),
            _ => root.update(cx, |r, cx| r.detach(session, cx)),
        }
        h.services
            .reconnect_with(session, typed(&format!("wrong {}", n + 1)))
            .expect("reconnect");
        wait_until(cx, "refusal", |_| sent(&attempts).len() == n + 2);
        assert!(matches!(
            h.wait_failed(cx, session),
            ReconnectAction::AskCredentials(_)
        ));
        h.poke(cx);
        assert!(h.asked(cx).is_none(), "asked over: {blocker}");
        root.update(cx, |r, cx| {
            assert_eq!(r.dialog.is_some(), blocker == "dialog", "{blocker}");
            r.dialog = None;
            r.editor = None;
            r.queue_busy = false;
            r.activate(session, cx);
        });
        state.update(cx, |s, _| s.prompts.clear());
        h.poke(cx);
        assert!(h.asked(cx).is_none(), "asked late after: {blocker}");
    }

    // Nothing in the way any more.
    h.services
        .reconnect_with(session, typed("wrong again"))
        .expect("reconnect");
    let asked = h.wait_asked(cx);

    // Closing the session closes its dialog.
    asked.secret.update(cx, |i, cx| i.set_text("typed", cx));
    state.update(cx, |s, cx| s.close_session(session, cx));
    wait_until(cx, "dialog closed with the session", |cx| h.asked(cx).is_none());
    assert_eq!(asked.secret.read_with(cx, |i, _| i.text().to_owned()), "");
    assert_eq!(sent(&attempts).len(), blockers.len() + 2);
    h.shutdown();
}

#[gpui::test]
fn only_the_window_showing_the_session_asks(cx: &mut TestAppContext) {
    let (h, cx) = Harness::new(cx, "refused-windows");
    let (port, _attempts) = h.runtime.block_on(start_server());
    let old = SecretUpdate::Set(SecretString::from("old"));
    let profile = h.add_ssh_profile(cx, port, SshAuthMethod::Password, old);
    h.root.update(cx, |r, cx| r.connect(profile.clone(), cx));
    h.trust_server(cx);
    let session = h.wait_asked(cx).session;
    h.root.update(cx, |r, cx| r.close_credentials(cx));

    let other_id = h.state.update(cx, |s, _| s.workspace.add_window());
    let state = h.state.clone();
    let other = cx.new(|cx| RootView::new(other_id, state, cx));
    h.state.update(cx, |s, cx| {
        assert!(s.workspace.move_tab(session, other_id));
        cx.notify();
    });
    h.services
        .reconnect_with(session, typed("wrong"))
        .expect("reconnect");
    wait_until(cx, "asked in the other window", |cx| {
        other.read_with(cx, |r, _| matches!(r.dialog, Some(Dialog::Credentials { .. })))
    });
    assert!(h.root.read_with(cx, |r, _| r.dialog.is_none()));

    // The connection was deleted meanwhile: it can still be reconnected,
    // but there is nothing to save the password for.
    other.update(cx, |r, cx| r.close_credentials(cx));
    h.runtime
        .block_on(h.services.delete_profile(profile.id))
        .expect("delete");
    h.reload(cx);
    other.update(cx, |r, cx| r.reconnect_session(session, cx));
    assert!(other.read_with(cx, |r, _| matches!(
        r.dialog,
        Some(Dialog::Credentials { remember: false, .. })
    )));
    h.shutdown();
}

#[gpui::test]
fn ssh_key_passphrase_is_asked_again_but_not_for_a_refused_key(cx: &mut TestAppContext) {
    let (h, cx) = Harness::new(cx, "refused-key");
    let (port, attempts) = h.runtime.block_on(start_server());
    std::fs::create_dir_all(&h.dir).expect("directory");
    let key_path = h.dir.join("key");
    let key = PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519)
        .and_then(|key| key.encrypt(&mut rand::rng(), "phrase"))
        .expect("key");
    std::fs::write(
        &key_path,
        key.to_openssh(LineEnding::LF).expect("encode").as_bytes(),
    )
    .expect("write");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&key_path, std::fs::Permissions::from_mode(0o600)).expect("chmod");
    }
    let wrong = SecretUpdate::Set(SecretString::from("not the phrase"));
    let profile = h.add_ssh_profile(cx, port, SshAuthMethod::PublicKey { key_path }, wrong);
    h.root.update(cx, |r, cx| r.connect(profile.clone(), cx));
    h.trust_server(cx);

    let asked = h.wait_asked(cx);
    assert_eq!(asked.need, CredentialNeed::KeyPassphrase);
    assert!(asked.remember);
    cx.run_until_parked();
    cx.simulate_input("phrase");
    cx.simulate_keystrokes("enter");

    // The key is decrypted, but the server refuses it: a passphrase cannot
    // help, so the session offers an ordinary reconnection.
    let state = &h.state;
    wait_until(cx, "key refused", |cx| {
        state.read_with(cx, |s, _| {
            s.session(asked.session).is_some_and(|i| {
                matches!(&i.snapshot.status, SessionStatus::Failed(f) if f.kind == FailureKind::Authentication)
            })
        })
    });
    assert_eq!(h.wait_failed(cx, asked.session), ReconnectAction::Reconnect);
    h.poke(cx);
    assert!(h.root.read_with(cx, |r, _| r.dialog.is_none()));
    // The passphrase is only saved once connected.
    let saved = h
        .credentials
        .get(CredentialKey::key_passphrase(profile.id))
        .expect("get");
    assert_eq!(saved, Some(SecretString::from("not the phrase")));
    assert!(sent(&attempts).is_empty());
    h.shutdown();
}

fn wait_connected(h: &Harness, cx: &mut VisualTestContext, session: SessionId) {
    let state = &h.state;
    wait_until(cx, "connected", |cx| {
        state.read_with(cx, |s, _| {
            s.session(session)
                .is_some_and(|i| i.snapshot.status == SessionStatus::Connected)
        })
    });
}

#[gpui::test]
fn an_unreadable_saved_password_can_be_tried_again(cx: &mut TestAppContext) {
    let (h, cx) = Harness::new(cx, "unreadable-password");
    let (port, attempts) = h.runtime.block_on(start_server());
    let set = SecretUpdate::Set(SecretString::from("pw"));
    let profile = h.add_ssh_profile(cx, port, SshAuthMethod::Password, set);
    let key = CredentialKey::password(profile.id);
    h.credentials.delete(key).expect("delete");

    // The password is asked first; submitted empty, the session fails before
    // any network traffic.
    h.root.update(cx, |r, cx| r.connect(profile.clone(), cx));
    let root = h.root.clone();
    wait_until(cx, "first credentials dialog", |cx| {
        root.read_with(cx, |r, _| matches!(r.dialog, Some(Dialog::Credentials { .. })))
    });
    root.update(cx, |r, cx| r.submit_credentials(cx));
    let asked = h.wait_asked(cx);
    cx.run_until_parked();

    // An empty field reads the keychain again; it still has nothing.
    cx.simulate_keystrokes("enter");
    wait_until(cx, "asked after the second failure", |cx| {
        h.asked(cx).is_some_and(|a| a.secret != asked.secret)
    });
    cx.run_until_parked();

    // The saved password belongs to the user name of the connection.
    h.credentials.set(key, &SecretString::from("pw")).expect("set");
    let set_user = |cx: &mut VisualTestContext, name: &'static str| {
        let username = h.root.read_with(cx, |r, _| match &r.dialog {
            Some(Dialog::Credentials { username, .. }) => username.clone(),
            _ => panic!("no dialog"),
        });
        username.update(cx, |i, cx| i.set_text(name, cx));
    };
    set_user(cx, "someone");
    cx.simulate_keystrokes("enter");
    assert!(h.wait_asked(cx).error.is_some());
    assert!(sent(&attempts).is_empty());

    set_user(cx, "tester");
    cx.run_until_parked();
    cx.simulate_keystrokes("enter");
    h.trust_server(cx);
    wait_connected(&h, cx, asked.session);
    assert_eq!(sent(&attempts), ["pw"]);
    h.shutdown();
}

#[gpui::test]
fn a_session_that_failed_before_its_tab_opened_still_asks(cx: &mut TestAppContext) {
    let (h, cx) = Harness::new(cx, "early-failure");
    let profile = h.add_ssh_profile(cx, 22, SshAuthMethod::Password, SecretUpdate::Keep);
    // No password at all: fails before any network traffic.
    let session = h
        .runtime
        .block_on(
            h.services
                .connect(profile.id, application::ConnectCredentials::default()),
        )
        .expect("connect");
    assert!(matches!(
        h.wait_failed(cx, session),
        ReconnectAction::AskCredentials(_)
    ));
    h.poke(cx);
    assert!(h.asked(cx).is_none(), "no window shows the session");

    let window = h.window_id;
    h.state.update(cx, |s, cx| {
        s.workspace.open_tab(window, session);
        s.recheck_credentials(session, cx);
    });
    assert_eq!(h.wait_asked(cx).session, session);
    h.shutdown();
}

#[gpui::test]
fn the_dialog_leaves_the_rest_of_the_window_alone(cx: &mut TestAppContext) {
    let (h, cx) = Harness::new(cx, "refused-around");
    let (port, attempts) = h.runtime.block_on(start_server());
    let old = || SecretUpdate::Set(SecretString::from("old"));
    let first = h.add_ssh_profile(cx, port, SshAuthMethod::Password, old());
    let second = h.add_ssh_profile(cx, port, SshAuthMethod::Password, old());
    let root = h.root.clone();
    root.update(cx, |r, cx| r.connect(first.clone(), cx));
    let mut prompt = h.trust_server(cx);
    prompt.session = SessionId::new();
    let asked = h.wait_asked(cx);
    cx.run_until_parked();
    assert!(is_focused(cx, &asked.secret));

    // A trust prompt covers the dialog, then gives the field back.
    h.state.update(cx, |s, cx| {
        s.prompts.push_back(prompt.clone());
        cx.notify();
    });
    cx.run_until_parked();
    assert!(!is_focused(cx, &asked.secret));
    h.state.update(cx, |s, cx| {
        s.prompts.clear();
        cx.notify();
    });
    cx.run_until_parked();
    assert!(is_focused(cx, &asked.secret));

    // Clicks do not reach what is behind.
    click(cx, "about-button");
    assert!(h.asked(cx).is_some_and(|a| a.secret == asked.secret));

    // A workspace opened meanwhile waits for the end of the dialog.
    let workspace = SavedWorkspace::new("Lab", [second.id]);
    root.update(cx, |r, cx| r.open_saved_workspace(&workspace, cx));
    cx.run_until_parked();
    assert_eq!(root.read_with(cx, |r, _| r.connect_queue.len()), 1);
    assert_eq!(h.state.read_with(cx, |s, _| s.sessions.len()), 1);

    // It starts once the dialog is closed.
    root.update(cx, |r, cx| r.close_credentials(cx));
    let state = h.state.clone();
    wait_until(cx, "second session", |cx| {
        state.read_with(cx, |s, _| s.sessions.len() == 2)
    });
    wait_until(cx, "second refusal", |_| sent(&attempts).len() == 2);
    h.shutdown();
}

#[gpui::test]
fn a_dialog_opening_by_itself_does_not_catch_what_is_typed(cx: &mut TestAppContext) {
    let (h, cx) = Harness::new(cx, "refused-typing");
    let (port, _attempts) = h.runtime.block_on(start_server());
    let old = SecretUpdate::Set(SecretString::from("old"));
    let profile = h.add_ssh_profile(cx, port, SshAuthMethod::Password, old);
    h.root.update(cx, |r, cx| r.connect(profile.clone(), cx));
    h.trust_server(cx);
    let session = h.wait_asked(cx).session;
    h.root.update(cx, |r, cx| r.close_credentials(cx));
    cx.run_until_parked();

    let search = h.root.read_with(cx, |r, _| r.search.clone());
    let focus_search = |cx: &mut VisualTestContext| {
        let handle = search.read_with(cx, |i, cx| i.focus_handle(cx));
        cx.update(|window, _| window.focus(&handle));
        cx.run_until_parked();
    };
    focus_search(cx);
    h.services
        .reconnect_with(session, typed("wrong"))
        .expect("reconnect");
    let asked = h.wait_asked(cx);
    cx.run_until_parked();
    assert!(is_focused(cx, &search));
    cx.simulate_input("web");
    assert_eq!(asked.secret.read_with(cx, |i, _| i.text().to_owned()), "");
    h.root.update(cx, |r, cx| r.close_credentials(cx));
    cx.run_until_parked();

    // Asked for by the user: the field is ready.
    focus_search(cx);
    h.root.update(cx, |r, cx| r.reconnect_session(session, cx));
    let asked = h.wait_asked(cx);
    cx.run_until_parked();
    assert!(is_focused(cx, &asked.secret));
    h.shutdown();
}

/// No SSH agent can be reached (the tests never use the user's agent).
struct NoAgent;

impl ssh_engine::AgentConnector for NoAgent {
    fn connect(
        &self,
    ) -> protocol_api::BoxFuture<'static, Result<ssh_engine::AgentConnection, domain::SessionFailure>> {
        Box::pin(async {
            Err(domain::SessionFailure::new(
                FailureKind::Credentials,
                "no SSH agent is available: SSH_AUTH_SOCK is not set",
            ))
        })
    }
}

#[gpui::test]
fn ssh_agent_profile_connects_without_asking_and_is_never_asked_again(cx: &mut TestAppContext) {
    let (h, cx) = Harness::new(cx, "agent-connect");
    h.services.set_ssh_agent(Arc::new(NoAgent));
    let (port, attempts) = h.runtime.block_on(start_server());
    let profile = h.add_ssh_profile(cx, port, SshAuthMethod::Agent, SecretUpdate::Keep);
    h.root.update(cx, |r, cx| r.connect(profile.clone(), cx));
    h.trust_server(cx);
    let state = &h.state;
    wait_until(cx, "session created", |cx| {
        state.read_with(cx, |s, _| !s.sessions.is_empty())
    });
    let session = h.state.read_with(cx, |s, _| s.sessions[0].snapshot.id);
    // Nothing to type: the failure offers a plain reconnect.
    assert!(matches!(h.wait_failed(cx, session), ReconnectAction::Reconnect));
    h.poke(cx);
    assert!(h.asked(cx).is_none());
    let status = h
        .state
        .read_with(cx, |s, _| s.sessions[0].snapshot.status.clone());
    assert!(matches!(status, SessionStatus::Failed(f) if f.kind == FailureKind::Credentials));
    assert!(attempts.lock().expect("lock").is_empty());
    h.shutdown();
}

#[gpui::test]
fn switching_to_the_ssh_agent_forgets_the_saved_password(cx: &mut TestAppContext) {
    let (h, cx) = Harness::new(cx, "agent-forget");
    cx.simulate_resize(size(px(1200.0), px(1000.0)));
    let saved = SecretUpdate::Set(SecretString::from("old"));
    let profile = h.add_ssh_profile(cx, 22, SshAuthMethod::Password, saved);
    assert!(profile.has_saved_secret);
    h.root
        .update(cx, |root, cx| root.edit_profile(profile.clone(), cx));
    cx.run_until_parked();
    click(cx, "auth-agent");
    let editor = h
        .root
        .read_with(cx, |r, _| r.editor.clone())
        .expect("editor open");
    editor.update(cx, |editor, cx| editor.save(cx));
    let (state, root) = (&h.state, &h.root);
    wait_until(cx, "profile saved", |cx| {
        root.read_with(cx, |r, _| r.editor.is_none())
            && state.read_with(cx, |s, _| {
                s.catalog
                    .profiles
                    .iter()
                    .any(|p| p.id == profile.id && !p.has_saved_secret)
            })
    });
    assert_eq!(
        h.credentials
            .get(CredentialKey::password(profile.id))
            .expect("get"),
        None
    );
    h.shutdown();
}
