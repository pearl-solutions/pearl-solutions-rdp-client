//! Connecting with saved, typed, refused, and agent credentials, host
//! key trust, and locked or unavailable keychains.

use super::*;

#[tokio::test]
async fn connect_without_password_fails_with_credentials_error() {
    let (services, mut events, _creds, _dir) = services();
    let profile = services
        .save_profile(None, ssh_draft(22), SecretUpdate::Keep)
        .await
        .expect("save");
    let id = services
        .connect(profile.id, ConnectCredentials::default())
        .await
        .expect("session created");
    let status = next_status(&mut events, id, |s| matches!(s, SessionStatus::Failed(_))).await;
    assert!(matches!(status, SessionStatus::Failed(f) if f.kind == FailureKind::Credentials));
}

#[tokio::test]
async fn ssh_connect_with_trust_prompt_then_known_host() {
    let port = ssh_server::start().await;
    let (services, mut events, _creds, _dir) = services();
    let profile = services
        .save_profile(None, ssh_draft(port), SecretUpdate::Set(SecretString::from("pw")))
        .await
        .expect("save");

    // First connection: unknown host key -> prompt -> remember.
    let id = services
        .connect(profile.id, ConnectCredentials::default())
        .await
        .expect("connect");
    let prompt = tokio::time::timeout(WAIT, events.app.recv())
        .await
        .expect("prompt in time")
        .expect("event");
    let AppEvent::TrustPrompt(prompt) = prompt else {
        panic!("expected a trust prompt");
    };
    assert_eq!(prompt.session, id);
    assert_eq!(
        prompt.reason,
        TrustReason::Unknown {
            other_keys_known: false
        }
    );
    assert!(matches!(prompt.subject, TrustSubject::SshHostKey(ref k) if k.port == port));
    services.resolve_prompt(prompt.id, TrustDecision::AcceptAndRemember);
    next_status(&mut events, id, |s| *s == SessionStatus::Connected).await;
    assert_eq!(services.known_hosts().await.expect("hosts").len(), 1);
    // last_connected_at is recorded.
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(
        services.load().await.expect("load").profiles[0]
            .last_connected_at
            .is_some()
    );

    // Second connection: known key, no prompt.
    let second = services
        .connect(profile.id, ConnectCredentials::default())
        .await
        .expect("connect");
    next_status(&mut events, second, |s| *s == SessionStatus::Connected).await;
    assert!(events.app.try_recv().is_err());

    // SFTP is refused by this server and reported as an error, not a crash.
    assert!(services.files_list(second, None).await.is_err());
    assert!(matches!(
        services
            .files_create_dir(second, "/tmp".into(), "new".into())
            .await,
        Err(AppError::Sftp(_))
    ));
    assert!(matches!(
        services
            .files_remove(second, "/tmp".into(), "old".into(), false)
            .await,
        Err(AppError::Sftp(_))
    ));

    // Closing one session leaves the other connected.
    services.sessions().close(id).expect("close");
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(
        services.sessions().snapshot(second).map(|s| s.status),
        Some(SessionStatus::Connected)
    );
    assert!(services.shutdown(WAIT).await);
}

#[tokio::test]
async fn typed_password_can_be_remembered() {
    let port = ssh_server::start().await;
    let (services, mut events, creds, _dir) = services();
    let profile = services
        .save_profile(None, ssh_draft(port), SecretUpdate::Keep)
        .await
        .expect("save");
    let id = services
        .connect(
            profile.id,
            ConnectCredentials {
                username: None,
                secret: Some(SecretString::from("pw")),
                remember: true,
            },
        )
        .await
        .expect("connect");
    if let Some(AppEvent::TrustPrompt(prompt)) = tokio::time::timeout(WAIT, events.app.recv())
        .await
        .expect("prompt")
    {
        services.resolve_prompt(prompt.id, TrustDecision::AcceptOnce);
    }
    next_status(&mut events, id, |s| *s == SessionStatus::Connected).await;
    assert!(
        creds
            .get(CredentialKey::password(profile.id))
            .expect("get")
            .is_some()
    );
    assert!(services.load().await.expect("load").profiles[0].has_saved_secret);
    // Accept-once did not store the host key.
    assert!(services.known_hosts().await.expect("hosts").is_empty());
}

#[tokio::test]
async fn refused_password_is_replaced_and_saved_only_once_accepted() {
    let (port, attempts) = ssh_server::start_recording().await;
    let (services, mut events, creds, _dir) = services();
    let profile = services
        .save_profile(
            None,
            ssh_draft(port),
            SecretUpdate::Set(SecretString::from("old")),
        )
        .await
        .expect("save");
    let id = services
        .connect(profile.id, ConnectCredentials::default())
        .await
        .expect("connect");
    trust_server(&services, &mut events).await;
    let failure = next_failure(&mut events, id).await;
    assert_eq!(failure.kind, FailureKind::Authentication);

    let retry = services.credential_retry(id).await.expect("retry");
    assert_eq!(retry.need, CredentialNeed::UsernameAndPassword);
    assert_eq!(retry.username, "tester");
    assert_eq!(retry.profile.id, profile.id);
    assert_eq!(retry.failure, failure);
    assert!(!retry.can_use_saved, "a refused secret is not tried again");

    // Wrong again: the saved secret is not touched.
    services
        .reconnect_with(id, typed(Some("tester"), "wrong", true))
        .expect("reconnect");
    next_failure(&mut events, id).await;
    assert_eq!(saved_password(&creds, profile.id).as_deref(), Some("old"));

    // Accepted: the new secret replaces the saved one.
    services
        .reconnect_with(id, typed(Some("tester"), "pw", true))
        .expect("reconnect");
    next_status(&mut events, id, |s| *s == SessionStatus::Connected).await;
    assert_eq!(next_app_event(&mut events).await, AppEvent::SecretSaved);
    assert_eq!(saved_password(&creds, profile.id).as_deref(), Some("pw"));
    assert!(services.credential_retry(id).await.is_none());

    // The same session was used, and each secret was sent exactly once.
    assert_eq!(services.sessions().len(), 1);
    let sent = attempts.lock().expect("attempts").clone();
    let expected = ["old", "wrong", "pw"].map(|p| ("tester".to_owned(), p.to_owned()));
    assert_eq!(sent, expected);
    assert!(services.shutdown(WAIT).await);
}

#[tokio::test]
async fn a_secret_is_not_saved_unless_asked_or_for_another_user() {
    let (port, _attempts) = ssh_server::start_recording().await;
    let (services, mut events, creds, _dir) = services();
    let mut draft = ssh_draft(port);
    draft.username = "nobody".into();
    let profile = services
        .save_profile(None, draft, SecretUpdate::Keep)
        .await
        .expect("save");
    let id = services
        .connect(profile.id, typed(None, "pw", false))
        .await
        .expect("connect");
    trust_server(&services, &mut events).await;
    assert_eq!(
        next_failure(&mut events, id).await.kind,
        FailureKind::Authentication
    );

    // An invalid user name is refused before anything is sent.
    assert!(matches!(
        services.reconnect_with(id, typed(Some("a\nb"), "pw", false)),
        Err(AppError::Validation(_))
    ));

    // The corrected user name works for this session, but the connection
    // keeps its own: its saved secret would be used for the wrong account.
    services
        .reconnect_with(id, typed(Some("tester"), "pw", true))
        .expect("reconnect");
    next_status(&mut events, id, |s| *s == SessionStatus::Connected).await;
    assert!(matches!(
        next_app_event(&mut events).await,
        AppEvent::SecretNotSaved { .. }
    ));
    assert_eq!(saved_password(&creds, profile.id), None);
    let stored = services.load().await.expect("load").profiles.remove(0);
    assert_eq!(
        (stored.username.as_str(), stored.has_saved_secret),
        ("nobody", false)
    );

    // Reconnecting keeps both typed values; nothing is saved without asking.
    services.sessions().disconnect(id).expect("disconnect");
    next_status(&mut events, id, |s| *s == SessionStatus::Disconnected).await;
    services.sessions().reconnect(id).expect("reconnect");
    next_status(&mut events, id, |s| *s == SessionStatus::Connected).await;
    services.sessions().disconnect(id).expect("disconnect");
    next_status(&mut events, id, |s| *s == SessionStatus::Disconnected).await;
    services
        .reconnect_with(id, typed(None, "pw", false))
        .expect("reconnect");
    next_status(&mut events, id, |s| *s == SessionStatus::Connected).await;
    assert!(services.shutdown(WAIT).await);
    assert!(events.app.try_recv().is_err());
    assert_eq!(saved_password(&creds, profile.id), None);
}

#[tokio::test]
async fn an_accepted_secret_never_replaces_the_one_of_an_edited_connection() {
    let (services, _events, creds, dir) = services();
    let ssh = |name: &str| {
        let mut draft = ssh_draft(22);
        if let ConnectionOptions::Ssh(ssh) = &mut draft.options {
            ssh.auth = SshAuthMethod::PublicKey {
                key_path: dir.path().join(name),
            };
        }
        draft
    };
    let rdp = |domain: &str| {
        let mut draft = ssh_draft(3389);
        draft.options = ConnectionOptions::Rdp(RdpOptions {
            domain: Some(domain.to_owned()),
            ..RdpOptions::default()
        });
        draft
    };
    // The first draft is the connection the session was opened with.
    for (opened, edited) in [(ssh("a"), ssh("b")), (rdp("CORP"), rdp("LAB"))] {
        let profile = services
            .save_profile(None, opened.clone(), SecretUpdate::Keep)
            .await
            .expect("save");
        let key = secret_key(&profile);
        let accepted = |secret: &str| AcceptedSecret {
            profile: profile.clone(),
            username: profile.username.clone(),
            secret: SecretString::from(secret),
        };
        services
            .save_profile(
                Some(profile.id),
                edited,
                SecretUpdate::Set(SecretString::from("new")),
            )
            .await
            .expect("edit");
        let saved = services.store_accepted_secret(accepted("old")).await;
        assert!(!saved.expect("not an error"));
        let stored = creds.get(key).expect("get").expect("secret");
        assert_eq!(stored.expose(), "new");

        // Other settings do not matter.
        let mut renamed = opened;
        renamed.name = "Renamed".to_owned();
        services
            .save_profile(Some(profile.id), renamed, SecretUpdate::Keep)
            .await
            .expect("edit");
        let saved = services.store_accepted_secret(accepted("typed")).await;
        assert!(saved.expect("saved"));
        let stored = creds.get(key).expect("get").expect("secret");
        assert_eq!(stored.expose(), "typed");
    }
}

#[tokio::test]
async fn new_credentials_are_ignored_when_the_session_cannot_reconnect() {
    let (port, attempts) = ssh_server::start_recording().await;
    let (services, mut events, creds, _dir) = services();
    let profile = services
        .save_profile(None, ssh_draft(port), SecretUpdate::Keep)
        .await
        .expect("save");
    assert!(matches!(
        services.reconnect_with(SessionId::new(), typed(None, "other", true)),
        Err(AppError::NotFound)
    ));
    let id = services
        .connect(profile.id, typed(None, "pw", false))
        .await
        .expect("connect");
    trust_server(&services, &mut events).await;
    next_status(&mut events, id, |s| *s == SessionStatus::Connected).await;

    assert!(matches!(
        services.reconnect_with(id, typed(Some("someone"), "other", true)),
        Err(AppError::Session(ManagerError::InvalidState(_)))
    ));
    services.sessions().disconnect(id).expect("disconnect");
    next_status(&mut events, id, |s| *s == SessionStatus::Disconnected).await;
    // Without a secret, the previous one would be sent again.
    assert!(matches!(
        services.reconnect_with(id, typed(None, "", true)),
        Err(AppError::NeedsCredentials(_))
    ));

    // The first credentials are still in use, and nothing was saved.
    services.sessions().reconnect(id).expect("reconnect");
    next_status(&mut events, id, |s| *s == SessionStatus::Connected).await;
    let expected = ("tester".to_owned(), "pw".to_owned());
    assert_eq!(*attempts.lock().expect("attempts"), [expected.clone(), expected]);
    assert_eq!(saved_password(&creds, profile.id), None);

    // Closing the session forgets its secrets.
    services.sessions().close(id).expect("close");
    tokio::time::timeout(WAIT, async {
        while events.sessions.recv().await != Some(SessionEvent::Removed { id }) {}
    })
    .await
    .expect("removed");
    assert!(services.session_records().is_empty());
}

#[tokio::test]
async fn ssh_key_asks_for_the_passphrase_only_when_it_can_help() {
    use russh::keys::ssh_key::LineEnding;
    use russh::keys::{Algorithm, PrivateKey};

    let (port, _attempts) = ssh_server::start_recording().await;
    let (services, mut events, creds, dir) = services();
    let key = PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519).expect("key");
    let encrypted = key.encrypt(&mut rand::rng(), "phrase").expect("encrypt");
    let mut ids = Vec::new();
    for (name, key) in [
        ("plain", Some(&key)),
        ("encrypted", Some(&encrypted)),
        ("missing", None),
    ] {
        let path = dir.path().join(name);
        if let Some(key) = key {
            std::fs::write(&path, key.to_openssh(LineEnding::LF).expect("encode").as_bytes()).expect("write");
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).expect("chmod");
            }
        }
        let mut draft = ssh_draft(port);
        if let ConnectionOptions::Ssh(ssh) = &mut draft.options {
            ssh.auth = SshAuthMethod::PublicKey { key_path: path };
        }
        let profile = services
            .save_profile(None, draft, SecretUpdate::Keep)
            .await
            .expect("save");
        ids.push(profile.id);
    }

    // The server refuses every key: no passphrase can change that.
    let plain = services
        .connect(ids[0], ConnectCredentials::default())
        .await
        .expect("connect");
    trust_server(&services, &mut events).await;
    assert_eq!(
        next_failure(&mut events, plain).await.kind,
        FailureKind::Authentication
    );
    assert!(services.credential_retry(plain).await.is_none());

    // A key file that cannot be read: not a passphrase problem either.
    let missing = services
        .connect(ids[2], ConnectCredentials::default())
        .await
        .expect("connect");
    assert_eq!(
        next_failure(&mut events, missing).await.kind,
        FailureKind::Credentials
    );
    assert!(services.credential_retry(missing).await.is_none());

    // A wrong passphrase is asked again, then the key itself is refused.
    let locked = services
        .connect(ids[1], typed(None, "wrong", false))
        .await
        .expect("connect");
    assert_eq!(
        next_failure(&mut events, locked).await.kind,
        FailureKind::Credentials
    );
    let retry = services.credential_retry(locked).await.expect("retry");
    assert_eq!(retry.need, CredentialNeed::KeyPassphrase);
    assert!(!retry.can_use_saved);
    services
        .reconnect_with(locked, typed(None, "phrase", true))
        .expect("reconnect");
    assert_eq!(
        next_failure(&mut events, locked).await.kind,
        FailureKind::Authentication
    );
    assert!(services.credential_retry(locked).await.is_none());
    assert_eq!(
        creds.get(CredentialKey::key_passphrase(ids[1])).expect("get"),
        None
    );
    assert!(services.shutdown(WAIT).await);
}

/// A credential store that can be locked.
#[derive(Default)]
struct LockableStore {
    inner: MemoryStore,
    locked: std::sync::atomic::AtomicBool,
}

impl LockableStore {
    fn check(&self) -> Result<(), CredentialError> {
        if self.locked.load(Ordering::SeqCst) {
            return Err(CredentialError::AccessDenied);
        }
        Ok(())
    }
}

impl CredentialStore for LockableStore {
    fn get(&self, key: CredentialKey) -> Result<Option<SecretString>, CredentialError> {
        self.check()?;
        self.inner.get(key)
    }

    fn set(&self, key: CredentialKey, secret: &SecretString) -> Result<(), CredentialError> {
        self.check()?;
        self.inner.set(key, secret)
    }

    fn delete(&self, key: CredentialKey) -> Result<(), CredentialError> {
        self.check()?;
        self.inner.delete(key)
    }
}

#[tokio::test]
async fn a_locked_keychain_is_reported_and_can_be_bypassed() {
    let (port, _attempts) = ssh_server::start_recording().await;
    let store = Arc::new(LockableStore::default());
    let (services, mut events, _dir) = services_with(store.clone());
    let profile = services
        .save_profile(None, ssh_draft(port), SecretUpdate::Set(SecretString::from("pw")))
        .await
        .expect("save");
    store.locked.store(true, Ordering::SeqCst);

    let id = services
        .connect(profile.id, ConnectCredentials::default())
        .await
        .expect("connect");
    next_failure(&mut events, id).await;
    let retry = services.credential_retry(id).await.expect("retry");
    assert!(retry.can_use_saved_of(&retry.profile), "not refused");
    // The connection was edited meanwhile: its password is for something else.
    let edits: [fn(&mut ConnectionProfile); 4] = [
        |p| p.host = "other.test".to_owned(),
        |p| p.port += 1,
        |p| p.username = "admin".to_owned(),
        |p| p.has_saved_secret = false,
    ];
    for edit in edits {
        let mut current = retry.profile.clone();
        edit(&mut current);
        assert!(!retry.can_use_saved_of(&current));
    }
    assert_eq!(retry.failure.kind, FailureKind::Credentials);
    assert_eq!(retry.failure.message, CredentialError::AccessDenied.to_string());

    // The typed password does not need the keychain; saving it fails, with
    // the reason, and the session stays connected.
    services
        .reconnect_with(id, typed(None, "pw", true))
        .expect("reconnect");
    trust_server(&services, &mut events).await;
    next_status(&mut events, id, |s| *s == SessionStatus::Connected).await;
    assert_eq!(
        next_app_event(&mut events).await,
        AppEvent::SecretNotSaved {
            message: CredentialError::AccessDenied.to_string()
        }
    );
    assert!(services.shutdown(WAIT).await);
}

#[tokio::test]
async fn rdp_asks_for_the_user_name_and_the_password() {
    if !rdp_engine::is_supported() {
        return;
    }
    let (services, mut events, _creds, _dir) = services();
    let mut draft = ssh_draft(3389);
    draft.options = ConnectionOptions::Rdp(RdpOptions::default());
    let profile = services
        .save_profile(None, draft, SecretUpdate::Keep)
        .await
        .expect("save");
    // Fails before any network traffic: there is no password.
    let id = services
        .connect(profile.id, ConnectCredentials::default())
        .await
        .expect("connect");
    assert_eq!(next_failure(&mut events, id).await.kind, FailureKind::Credentials);
    let retry = services.credential_retry(id).await.expect("retry");
    assert_eq!(retry.need, CredentialNeed::UsernameAndPassword);
    assert_eq!(retry.username, "tester");
}

#[tokio::test]
async fn a_missing_gateway_password_is_not_asked_as_the_session_password() {
    if !rdp_engine::is_supported() {
        return;
    }
    let (services, mut events, _creds, _dir) = services();
    let mut draft = ssh_draft(3389);
    draft.host = "192.0.2.1".into();
    draft.options = ConnectionOptions::Rdp(RdpOptions {
        gateway: Some(domain::RdpGateway {
            host: "gw.example.test".into(),
            port: 443,
            use_session_credentials: false,
            username: "gw-user".into(),
        }),
        ..RdpOptions::default()
    });
    let profile = services
        .save_profile(None, draft, SecretUpdate::Set(SecretString::from("pw")))
        .await
        .expect("save");
    // Fails before any network traffic: no gateway password is saved.
    let id = services
        .connect(profile.id, ConnectCredentials::default())
        .await
        .expect("connect");
    assert_eq!(
        next_failure(&mut events, id).await.kind,
        FailureKind::GatewayCredentials
    );
    assert!(services.credential_retry(id).await.is_none());
}

/// In-process SSH agents for agent profiles; the user's real agent is never
/// reached by the tests.
mod test_agent {
    use std::sync::Arc;

    use domain::{FailureKind, SessionFailure};
    use protocol_api::BoxFuture;
    use russh::keys::PrivateKey;
    use russh::keys::agent::client::AgentClient;
    use ssh_engine::{AgentConnection, AgentConnector};
    use tokio::sync::mpsc;

    /// `russh::keys::agent::server` reached over in-memory streams.
    pub struct MemoryAgent {
        connections: mpsc::UnboundedSender<tokio::io::DuplexStream>,
    }

    impl MemoryAgent {
        pub async fn start(keys: &[&PrivateKey]) -> Arc<Self> {
            let (tx, rx) = mpsc::unbounded_channel::<tokio::io::DuplexStream>();
            let listener = Box::pin(futures::stream::unfold(rx, |mut rx| async move {
                rx.recv().await.map(|stream| (Ok(stream), rx))
            }));
            tokio::spawn(russh::keys::agent::server::serve(listener, ()));
            let this = Arc::new(Self { connections: tx });
            let mut client = AgentClient::connect(this.open());
            for key in keys {
                client.add_identity(key, &[]).await.expect("seed the agent");
            }
            this
        }

        fn open(&self) -> tokio::io::DuplexStream {
            let (ours, theirs) = tokio::io::duplex(64 * 1024);
            self.connections.send(theirs).expect("agent running");
            ours
        }
    }

    impl AgentConnector for MemoryAgent {
        fn connect(&self) -> BoxFuture<'static, Result<AgentConnection, SessionFailure>> {
            let stream = self.open();
            Box::pin(async move { Ok(Box::new(stream) as AgentConnection) })
        }
    }

    /// No agent is reachable.
    pub struct NoAgent;

    impl AgentConnector for NoAgent {
        fn connect(&self) -> BoxFuture<'static, Result<AgentConnection, SessionFailure>> {
            Box::pin(async {
                Err(SessionFailure::new(
                    FailureKind::Credentials,
                    "no SSH agent is available: SSH_AUTH_SOCK is not set",
                ))
            })
        }
    }
}

#[tokio::test]
async fn ssh_agent_profiles_never_ask_for_a_secret() {
    use russh::keys::{Algorithm, PrivateKey};

    let (port, attempts) = ssh_server::start_recording().await;
    let (services, mut events, creds, _dir) = services();
    let mut draft = ssh_draft(port);
    if let ConnectionOptions::Ssh(ssh) = &mut draft.options {
        ssh.auth = SshAuthMethod::Agent;
    }
    let profile = services
        .save_profile(None, draft, SecretUpdate::Keep)
        .await
        .expect("save");
    assert_eq!(
        services.credential_need(profile.id).await.expect("need"),
        CredentialNeed::None
    );

    // No agent: a credentials failure, but nothing to type.
    services.set_ssh_agent(Arc::new(test_agent::NoAgent));
    let id = services
        .connect(profile.id, ConnectCredentials::default())
        .await
        .expect("connect");
    trust_server(&services, &mut events).await;
    let failure = next_failure(&mut events, id).await;
    assert_eq!(failure.kind, FailureKind::Credentials);
    assert!(services.credential_retry(id).await.is_none());

    // The server refuses the agent's key: nothing to type either.
    let key = PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519).expect("key");
    services.set_ssh_agent(test_agent::MemoryAgent::start(&[&key]).await);
    let id = services
        .connect(profile.id, ConnectCredentials::default())
        .await
        .expect("connect");
    let failure = next_failure(&mut events, id).await;
    assert_eq!(failure.kind, FailureKind::Authentication);
    assert!(services.credential_retry(id).await.is_none());

    // No password was sent and no secret was stored.
    assert!(attempts.lock().expect("lock").is_empty());
    assert_eq!(saved_password(&creds, profile.id), None);
    assert_eq!(
        creds.get(CredentialKey::key_passphrase(profile.id)).expect("get"),
        None
    );
    assert!(services.shutdown(WAIT).await);
}

#[tokio::test]
async fn ssh_agent_profile_does_not_read_the_credential_store() {
    let store = Arc::new(LockableStore::default());
    let (services, _events, _dir) = services_with(Arc::clone(&store) as Arc<dyn CredentialStore>);
    let mut draft = ssh_draft(22);
    if let ConnectionOptions::Ssh(ssh) = &mut draft.options {
        ssh.auth = SshAuthMethod::Agent;
    }
    // A secret left from a former password login: never read for the agent.
    let profile = services
        .save_profile(None, draft, SecretUpdate::Set(SecretString::from("stale")))
        .await
        .expect("save");
    assert!(profile.has_saved_secret);
    store.locked.store(true, Ordering::SeqCst);
    assert_eq!(
        services.credential_need(profile.id).await.expect("need"),
        CredentialNeed::None
    );
}
