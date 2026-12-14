use std::sync::Arc;
use std::time::Duration;

use credentials::MemoryStore;
use domain::{FailureKind, RdpOptions, SshOptions};

use super::*;
use crate::trust::{TrustReason, TrustSubject};

const WAIT: Duration = Duration::from_secs(10);

fn services_with(credentials: Arc<dyn CredentialStore>) -> (Services, EventStreams, tempfile::TempDir) {
    let dir = tempfile::tempdir().expect("tempdir");
    let paths = AppPaths {
        freerdp_dir: dir.path().join("freerdp"),
        downloads_dir: dir.path().join("downloads"),
    };
    let (services, streams) = Services::new(
        &AppConfig::default(),
        Store::open_in_memory().expect("store"),
        credentials,
        paths,
        Handle::current(),
    );
    (services, streams, dir)
}

fn services() -> (Services, EventStreams, Arc<MemoryStore>, tempfile::TempDir) {
    let creds = Arc::new(MemoryStore::default());
    let (s, e, d) = services_with(Arc::clone(&creds) as Arc<dyn CredentialStore>);
    (s, e, creds, d)
}

fn ssh_draft(port: u16) -> ProfileDraft {
    ProfileDraft {
        name: "Local SSH".into(),
        host: "127.0.0.1".into(),
        port,
        username: "tester".into(),
        group_id: None,
        tags: vec![],
        options: ConnectionOptions::Ssh(SshOptions {
            connect_timeout_secs: 5,
            keepalive_interval_secs: 0,
            ..SshOptions::default()
        }),
    }
}

#[tokio::test]
async fn profiles_and_secrets_lifecycle() {
    let (services, _events, creds, _dir) = services();
    let profile = services
        .save_profile(None, ssh_draft(22), SecretUpdate::Set(SecretString::from("pw")))
        .await
        .expect("save");
    assert!(profile.has_saved_secret);
    assert_eq!(
        creds
            .get(CredentialKey::password(profile.id))
            .expect("get")
            .map(|s| s.expose().to_owned()),
        Some("pw".to_owned())
    );
    assert_eq!(
        services.credential_need(profile.id).await.expect("need"),
        CredentialNeed::None
    );

    // Editing without touching the secret keeps it.
    let mut draft = profile.to_draft();
    draft.name = "Renamed".into();
    let updated = services
        .save_profile(Some(profile.id), draft, SecretUpdate::Keep)
        .await
        .expect("update");
    assert!(updated.has_saved_secret);
    assert_eq!(services.load().await.expect("load").profiles[0].name, "Renamed");

    // Clearing removes it from the keychain.
    services
        .save_profile(Some(profile.id), updated.to_draft(), SecretUpdate::Clear)
        .await
        .expect("clear");
    assert_eq!(creds.get(CredentialKey::password(profile.id)).expect("get"), None);
    assert_eq!(
        services.credential_need(profile.id).await.expect("need"),
        CredentialNeed::Password
    );

    services.delete_profile(profile.id).await.expect("delete");
    assert!(services.load().await.expect("load").profiles.is_empty());
}

#[tokio::test]
async fn invalid_profiles_are_rejected() {
    let (services, _events, _creds, _dir) = services();
    let mut draft = ssh_draft(22);
    draft.host = "not a host".into();
    assert!(matches!(
        services.save_profile(None, draft, SecretUpdate::Keep).await,
        Err(AppError::Validation(_))
    ));
}

#[tokio::test]
async fn unavailable_keychain_is_reported() {
    let (services, _events, _dir) = services_with(Arc::new(MemoryStore::unavailable()));
    let result = services
        .save_profile(None, ssh_draft(22), SecretUpdate::Set(SecretString::from("pw")))
        .await;
    assert!(matches!(
        result,
        Err(AppError::Credentials(CredentialError::Unavailable))
    ));
    // Nothing was written.
    assert!(services.load().await.expect("load").profiles.is_empty());
}

#[tokio::test]
async fn rdp_without_username_asks_for_it() {
    let (services, _events, _creds, _dir) = services();
    let profile = services
        .save_profile(
            None,
            ProfileDraft {
                name: "Desktop".into(),
                host: "192.0.2.1".into(),
                port: 3389,
                username: String::new(),
                group_id: None,
                tags: vec![],
                options: ConnectionOptions::Rdp(RdpOptions::default()),
            },
            SecretUpdate::Keep,
        )
        .await
        .expect("save");
    assert_eq!(
        services.credential_need(profile.id).await.expect("need"),
        CredentialNeed::UsernameAndPassword
    );
}

#[tokio::test]
async fn export_import_round_trip() {
    let (services, _events, _creds, dir) = services();
    services
        .save_profile(
            None,
            ssh_draft(22),
            SecretUpdate::Set(SecretString::from("s3cret-value")),
        )
        .await
        .expect("save");
    let path = dir.path().join("export.json");
    assert_eq!(services.export_to(path.clone()).await.expect("export"), 1);
    let text = std::fs::read_to_string(&path).expect("read");
    assert!(!text.contains("s3cret-value"));

    let report = services.import_from(path).await.expect("import");
    assert_eq!(report.imported, 1);
    assert_eq!(report.renamed_ids, 1);
    assert_eq!(services.load().await.expect("load").profiles.len(), 2);
}

async fn next_status(
    events: &mut EventStreams,
    id: SessionId,
    pred: impl Fn(&SessionStatus) -> bool,
) -> SessionStatus {
    tokio::time::timeout(WAIT, async {
        loop {
            match events.sessions.recv().await {
                Some(SessionEvent::StatusChanged { id: got, status }) if got == id && pred(&status) => {
                    return status;
                }
                Some(_) => {}
                None => panic!("closed"),
            }
        }
    })
    .await
    .expect("status in time")
}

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

mod ssh_server {
    use std::sync::{Arc, Mutex};

    use russh::keys::{Algorithm, PrivateKey};
    use russh::server::{Auth, Msg, Session};
    use russh::{Channel, ChannelId};
    use tokio::net::TcpListener;

    /// User names and passwords received, in order.
    pub type Attempts = Arc<Mutex<Vec<(String, String)>>>;

    struct Handler(Attempts);

    impl russh::server::Handler for Handler {
        type Error = russh::Error;

        async fn auth_password(&mut self, user: &str, password: &str) -> Result<Auth, Self::Error> {
            if let Ok(mut attempts) = self.0.lock() {
                attempts.push((user.to_owned(), password.to_owned()));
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
            _c: u32,
            _r: u32,
            _pw: u32,
            _ph: u32,
            _modes: &[(russh::Pty, u32)],
            session: &mut Session,
        ) -> Result<(), Self::Error> {
            session.channel_success(channel)?;
            Ok(())
        }

        async fn shell_request(
            &mut self,
            channel: ChannelId,
            session: &mut Session,
        ) -> Result<(), Self::Error> {
            session.channel_success(channel)?;
            session.data(channel, b"ready\r\n".to_vec())?;
            Ok(())
        }

        async fn subsystem_request(
            &mut self,
            channel: ChannelId,
            _name: &str,
            session: &mut Session,
        ) -> Result<(), Self::Error> {
            session.channel_failure(channel)?;
            Ok(())
        }
    }

    pub async fn start() -> u16 {
        start_recording().await.0
    }

    /// Starts a server and returns its port and the attempts it records.
    pub async fn start_recording() -> (u16, Attempts) {
        let attempts = Attempts::default();
        let recorded = Arc::clone(&attempts);
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let config = Arc::new(russh::server::Config {
            keys: vec![PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519).expect("key")],
            auth_rejection_time: std::time::Duration::from_millis(10),
            auth_rejection_time_initial: Some(std::time::Duration::ZERO),
            ..Default::default()
        });
        tokio::spawn(async move {
            while let Ok((socket, _)) = listener.accept().await {
                let config = Arc::clone(&config);
                let handler = Handler(Arc::clone(&recorded));
                tokio::spawn(async move {
                    if let Ok(session) = russh::server::run_stream(config, socket, handler).await {
                        let _ = session.await;
                    }
                });
            }
        });
        (port, attempts)
    }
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
    assert!(services.sftp_list(second, None).await.is_err());
    assert!(matches!(
        services
            .sftp_create_dir(second, "/tmp".into(), "new".into())
            .await,
        Err(AppError::Sftp(_))
    ));
    assert!(matches!(
        services
            .sftp_delete(second, "/tmp".into(), "old".into(), false)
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
async fn profiles_move_between_groups() {
    let (services, _events, _creds, _dir) = services();
    let profile = services
        .save_profile(None, ssh_draft(22), SecretUpdate::Keep)
        .await
        .expect("save");
    let group = ConnectionGroup {
        id: GroupId::new(),
        name: "Servers".into(),
    };
    services.save_group(group.clone()).await.expect("group");

    services
        .move_profile_to_group(profile.id, Some(group.id))
        .await
        .expect("move");
    assert_eq!(
        services.load().await.expect("load").profiles[0].group_id,
        Some(group.id)
    );

    // Moving to the same group is a no-op.
    services
        .move_profile_to_group(profile.id, Some(group.id))
        .await
        .expect("same group");

    services
        .move_profile_to_group(profile.id, None)
        .await
        .expect("ungroup");
    assert_eq!(services.load().await.expect("load").profiles[0].group_id, None);
}

#[tokio::test]
async fn moving_to_unknown_group_or_profile_fails() {
    let (services, _events, _creds, _dir) = services();
    let profile = services
        .save_profile(None, ssh_draft(22), SecretUpdate::Keep)
        .await
        .expect("save");
    assert!(matches!(
        services
            .move_profile_to_group(profile.id, Some(GroupId::new()))
            .await,
        Err(AppError::NotFound)
    ));
    assert_eq!(services.load().await.expect("load").profiles[0].group_id, None);
    assert!(matches!(
        services.move_profile_to_group(ProfileId::new(), None).await,
        Err(AppError::NotFound)
    ));
}

#[tokio::test]
async fn deleting_a_group_keeps_its_profiles() {
    let (services, _events, _creds, _dir) = services();
    let profile = services
        .save_profile(None, ssh_draft(22), SecretUpdate::Keep)
        .await
        .expect("save");
    let group = ConnectionGroup {
        id: GroupId::new(),
        name: "Temp".into(),
    };
    services.save_group(group.clone()).await.expect("group");
    services
        .move_profile_to_group(profile.id, Some(group.id))
        .await
        .expect("move");
    services.delete_group(group.id).await.expect("delete group");
    let catalog = services.load().await.expect("load");
    assert!(catalog.groups.is_empty());
    assert_eq!(catalog.profiles.len(), 1);
    assert_eq!(catalog.profiles[0].group_id, None);
}

#[tokio::test]
async fn sftp_file_management_validates_before_connecting() {
    let (services, _events, _creds, _dir) = services();
    let unknown = SessionId::new();
    // Invalid names are refused before any SFTP channel is looked up.
    assert!(matches!(
        services
            .sftp_create_dir(unknown, "/home".into(), "a/b".into())
            .await,
        Err(AppError::Sftp(SftpError::InvalidName(
            sftp_engine::NameError::ForbiddenCharacter
        )))
    ));
    assert!(matches!(
        services
            .sftp_rename(unknown, "/home".into(), "a".into(), "..".into())
            .await,
        Err(AppError::Sftp(SftpError::InvalidName(
            sftp_engine::NameError::Reserved
        )))
    ));
    assert!(matches!(
        services
            .sftp_rename(unknown, "/home".into(), "../x".into(), "y".into())
            .await,
        Err(AppError::Sftp(SftpError::UnsafeName))
    ));
    assert!(matches!(
        services
            .sftp_delete(unknown, "/home".into(), "..".into(), true)
            .await,
        Err(AppError::Sftp(SftpError::UnsafeName))
    ));
    let too_many = vec![PathBuf::from("f.txt"); sftp_engine::MAX_UPLOAD_BATCH + 1];
    assert!(matches!(
        services
            .sftp_upload_files(unknown, too_many, "/home".into())
            .await,
        Err(AppError::Sftp(SftpError::TooManyFiles))
    ));
    // Valid requests on a session without SFTP fail cleanly.
    assert!(matches!(
        services
            .sftp_create_dir(unknown, "/home".into(), "new".into())
            .await,
        Err(AppError::Unsupported(_))
    ));
    assert!(matches!(
        services
            .sftp_rename(unknown, "/home".into(), "a".into(), "b".into())
            .await,
        Err(AppError::Unsupported(_))
    ));
    assert!(matches!(
        services
            .sftp_delete(unknown, "/home".into(), "a".into(), false)
            .await,
        Err(AppError::Unsupported(_))
    ));
    assert!(matches!(
        services
            .sftp_upload_files(unknown, vec![PathBuf::from("f.txt")], "/home".into())
            .await,
        Err(AppError::Unsupported(_))
    ));
}

#[tokio::test]
async fn transfer_progress_always_ends() {
    let (services, mut events, _creds, _dir) = services();
    let id = services.new_transfer_id();
    {
        // A transfer that stops halfway (failure or cancellation).
        let mut report = services.progress_reporter(id);
        report(sftp_engine::Progress {
            done: 2 * 1024 * 1024,
            total: Some(10 * 1024 * 1024),
        });
    }
    let mut received = Vec::new();
    while let Ok(event) = events.app.try_recv() {
        received.push(event);
    }
    assert_eq!(received.last(), Some(&AppEvent::TransferEnded(id)));
    assert!(received.contains(&AppEvent::TransferProgress {
        id,
        done: 2 * 1024 * 1024,
        total: Some(10 * 1024 * 1024),
    }));
}

#[tokio::test]
async fn saved_workspaces_lifecycle() {
    let (services, _events, _creds, _dir) = services();
    let a = services
        .save_profile(None, ssh_draft(22), SecretUpdate::Keep)
        .await
        .expect("save");
    let b = services
        .save_profile(None, ssh_draft(2222), SecretUpdate::Keep)
        .await
        .expect("save");
    let mut workspace = SavedWorkspace::new("Lab", [b.id, a.id]);
    services
        .save_workspace(workspace.clone())
        .await
        .expect("save workspace");
    assert_eq!(
        services.load().await.expect("load").workspaces,
        vec![workspace.clone()]
    );
    // Saving never opens a session.
    assert!(services.sessions().is_empty());

    workspace.profiles = vec![a.id];
    services.save_workspace(workspace.clone()).await.expect("update");
    assert_eq!(
        services.load().await.expect("load").workspaces,
        vec![workspace.clone()]
    );

    // Invalid or dangling workspaces are refused.
    assert!(
        services
            .save_workspace(SavedWorkspace::new("", [a.id]))
            .await
            .is_err()
    );
    assert!(
        services
            .save_workspace(SavedWorkspace::new("Gone", [ProfileId::new()]))
            .await
            .is_err()
    );

    // Deleting its last connection removes the workspace.
    services.delete_profile(a.id).await.expect("delete profile");
    assert!(services.load().await.expect("load").workspaces.is_empty());

    let other = SavedWorkspace::new("Other", [b.id]);
    services.save_workspace(other.clone()).await.expect("save");
    services.delete_workspace(other.id).await.expect("delete");
    let catalog = services.load().await.expect("load");
    assert!(catalog.workspaces.is_empty());
    assert_eq!(catalog.profiles.len(), 1);
}

/// Answers the host key prompt of the first connection to a test server.
async fn trust_server(services: &Services, events: &mut EventStreams) {
    let event = tokio::time::timeout(WAIT, events.app.recv())
        .await
        .expect("prompt in time")
        .expect("event");
    let AppEvent::TrustPrompt(prompt) = event else {
        panic!("expected a trust prompt, got {event:?}");
    };
    services.resolve_prompt(prompt.id, TrustDecision::AcceptAndRemember);
}

async fn next_app_event(events: &mut EventStreams) -> AppEvent {
    tokio::time::timeout(WAIT, events.app.recv())
        .await
        .expect("event in time")
        .expect("event")
}

async fn next_failure(events: &mut EventStreams, id: SessionId) -> SessionFailure {
    match next_status(events, id, |s| matches!(s, SessionStatus::Failed(_))).await {
        SessionStatus::Failed(failure) => failure,
        _ => unreachable!(),
    }
}

fn typed(username: Option<&str>, secret: &str, remember: bool) -> ConnectCredentials {
    ConnectCredentials {
        username: username.map(str::to_owned),
        secret: Some(SecretString::from(secret)),
        remember,
    }
}

fn saved_password(creds: &MemoryStore, id: ProfileId) -> Option<String> {
    creds
        .get(CredentialKey::password(id))
        .expect("get")
        .map(|s| s.expose().to_owned())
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
