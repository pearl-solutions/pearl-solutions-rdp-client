use std::sync::Arc;
use std::sync::atomic::Ordering;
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
    // A JSON export (former format) is still imported, without secrets.
    let catalog = services.load().await.expect("load");
    let path = dir.path().join("export.json");
    std::fs::write(
        &path,
        import_export::export(&catalog.profiles, &catalog.groups).expect("json"),
    )
    .expect("write");
    let report = services.import_from(path, None).await.expect("import");
    assert_eq!(report.imported, 1);
    assert_eq!(report.renamed_ids, 1);
    assert_eq!(report.secrets, 0);
    assert_eq!(services.load().await.expect("load").profiles.len(), 2);
}

#[tokio::test]
async fn encrypted_archive_carries_secrets_only_when_asked() {
    let (source, _events, _creds, dir) = services();
    let saved = source
        .save_profile(
            None,
            ssh_draft(22),
            SecretUpdate::Set(SecretString::from("s3cret-value")),
        )
        .await
        .expect("save");
    let password = || SecretString::from("archive-password");

    // With the secrets.
    let path = dir.path().join("with.psrc");
    let report = source
        .export_archive(path.clone(), password(), true)
        .await
        .expect("export");
    assert_eq!(
        report,
        ExportReport {
            profiles: 1,
            secrets: 1
        }
    );
    let bytes = std::fs::read(&path).expect("read");
    assert!(!String::from_utf8_lossy(&bytes).contains("s3cret-value"));

    let (target, _events, target_creds, _dir) = services();
    assert!(matches!(
        target.import_from(path.clone(), None).await,
        Err(AppError::Import(ImportError::PasswordRequired))
    ));
    assert!(matches!(
        target
            .import_from(path.clone(), Some(SecretString::from("wrong-password")))
            .await,
        Err(AppError::Import(ImportError::WrongPassword))
    ));
    assert!(target.load().await.expect("load").profiles.is_empty());
    let report = target.import_from(path, Some(password())).await.expect("import");
    assert_eq!(
        (report.imported, report.secrets, report.secrets_not_saved),
        (1, 1, 0)
    );
    let imported = target.load().await.expect("load").profiles;
    assert_eq!(imported[0].id, saved.id);
    assert!(imported[0].has_saved_secret);
    let secret = target_creds
        .get(CredentialKey::password(saved.id))
        .expect("get")
        .expect("secret saved");
    assert_eq!(secret.expose(), "s3cret-value");

    // Without the secrets.
    let path = dir.path().join("without.psrc");
    let report = source
        .export_archive(path.clone(), password(), false)
        .await
        .expect("export");
    assert_eq!(report.secrets, 0);
    let (target, _events, target_creds, _dir) = services();
    let report = target.import_from(path, Some(password())).await.expect("import");
    assert_eq!((report.imported, report.secrets), (1, 0));
    assert!(!target.load().await.expect("load").profiles[0].has_saved_secret);
    assert!(
        target_creds
            .get(CredentialKey::password(saved.id))
            .expect("get")
            .is_none()
    );

    // A short archive password is refused before anything is written.
    let path = dir.path().join("short.psrc");
    assert!(matches!(
        source
            .export_archive(path.clone(), SecretString::from("short"), true)
            .await,
        Err(AppError::Archive(ArchiveError::PasswordTooShort))
    ));
    assert!(!path.exists());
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
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};

    use russh::keys::{Algorithm, PrivateKey};
    use russh::server::{Auth, Msg, Session};
    use russh::{Channel, ChannelId};
    use tokio::net::TcpListener;

    /// User names and passwords received, in order.
    pub type Attempts = Arc<Mutex<Vec<(String, String)>>>;

    struct Handler {
        attempts: Attempts,
        /// Serve the `sftp` subsystem from this in-memory tree.
        sftp: Option<super::sftp_server::Tree>,
        channels: HashMap<ChannelId, Channel<Msg>>,
    }

    impl russh::server::Handler for Handler {
        type Error = russh::Error;

        async fn auth_password(&mut self, user: &str, password: &str) -> Result<Auth, Self::Error> {
            if let Ok(mut attempts) = self.attempts.lock() {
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
            channel: Channel<Msg>,
            reply: russh::server::ChannelOpenHandle,
            _session: &mut Session,
        ) -> Result<(), Self::Error> {
            if self.sftp.is_some() {
                self.channels.insert(channel.id(), channel);
            }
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
            name: &str,
            session: &mut Session,
        ) -> Result<(), Self::Error> {
            match (self.channels.remove(&channel), &self.sftp) {
                (Some(stream), Some(tree)) if name == "sftp" => {
                    session.channel_success(channel)?;
                    russh_sftp::server::run(stream.into_stream(), super::sftp_server::Server::new(tree))
                        .await;
                }
                _ => session.channel_failure(channel)?,
            }
            Ok(())
        }
    }

    pub async fn start() -> u16 {
        start_recording().await.0
    }

    /// Starts a server and returns its port and the attempts it records.
    pub async fn start_recording() -> (u16, Attempts) {
        start_full(None).await
    }

    /// Starts a server that also serves SFTP from `tree`.
    pub async fn start_with_sftp(tree: super::sftp_server::Tree) -> u16 {
        start_full(Some(tree)).await.0
    }

    async fn start_full(sftp: Option<super::sftp_server::Tree>) -> (u16, Attempts) {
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
                let handler = Handler {
                    attempts: Arc::clone(&recorded),
                    sftp: sftp.clone(),
                    channels: HashMap::new(),
                };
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
            .files_create_dir(unknown, "/home".into(), "a/b".into())
            .await,
        Err(AppError::Sftp(SftpError::InvalidName(
            sftp_engine::NameError::ForbiddenCharacter
        )))
    ));
    assert!(matches!(
        services
            .files_rename(unknown, "/home".into(), "a".into(), "..".into())
            .await,
        Err(AppError::Sftp(SftpError::InvalidName(
            sftp_engine::NameError::Reserved
        )))
    ));
    assert!(matches!(
        services
            .files_rename(unknown, "/home".into(), "../x".into(), "y".into())
            .await,
        Err(AppError::Sftp(SftpError::UnsafeName))
    ));
    assert!(matches!(
        services
            .files_remove(unknown, "/home".into(), "..".into(), true)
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
            .files_create_dir(unknown, "/home".into(), "new".into())
            .await,
        Err(AppError::NotFound)
    ));
    assert!(matches!(
        services
            .files_rename(unknown, "/home".into(), "a".into(), "b".into())
            .await,
        Err(AppError::NotFound)
    ));
    assert!(matches!(
        services
            .files_remove(unknown, "/home".into(), "a".into(), false)
            .await,
        Err(AppError::NotFound)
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
    let session = SessionId::new();
    {
        // A transfer that stops halfway (failure or cancellation).
        let mut report = services.progress_reporter(session, id);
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
        session,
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

/// A minimal in-memory SFTP server (folders only) for files sessions.
mod sftp_server {
    use std::collections::{BTreeSet, HashMap};
    use std::sync::{Arc, Mutex};

    use russh_sftp::protocol::{Attrs, File, FileAttributes, Handle, Name, Status, StatusCode, Version};

    /// Folder paths (absolute, normalized), shared with the test.
    pub type Tree = Arc<Mutex<BTreeSet<String>>>;

    pub fn tree(folders: &[&str]) -> Tree {
        Arc::new(Mutex::new(folders.iter().map(|f| (*f).to_owned()).collect()))
    }

    pub struct Server {
        tree: Tree,
        handles: HashMap<String, bool>,
    }

    impl Server {
        pub fn new(tree: &Tree) -> Self {
            Self {
                tree: Arc::clone(tree),
                handles: HashMap::new(),
            }
        }

        fn folders(&self) -> Result<std::sync::MutexGuard<'_, BTreeSet<String>>, StatusCode> {
            self.tree.lock().map_err(|_| StatusCode::Failure)
        }
    }

    fn ok(id: u32) -> Status {
        Status {
            id,
            status_code: StatusCode::Ok,
            error_message: "Ok".into(),
            language_tag: "en-US".into(),
        }
    }

    fn dir_attrs() -> FileAttributes {
        let mut attrs = FileAttributes::empty();
        attrs.set_dir(true);
        attrs.permissions = Some(0o040_755);
        attrs
    }

    fn children(folders: &BTreeSet<String>, dir: &str) -> Vec<String> {
        let prefix = if dir == "/" {
            "/".to_owned()
        } else {
            format!("{dir}/")
        };
        folders
            .iter()
            .filter_map(|f| f.strip_prefix(&prefix))
            .filter(|rest| !rest.is_empty() && !rest.contains('/'))
            .map(str::to_owned)
            .collect()
    }

    impl russh_sftp::server::Handler for Server {
        type Error = StatusCode;

        fn unimplemented(&self) -> Self::Error {
            StatusCode::OpUnsupported
        }

        async fn init(
            &mut self,
            _version: u32,
            _ext: HashMap<String, String>,
        ) -> Result<Version, Self::Error> {
            Ok(Version::new())
        }

        async fn realpath(&mut self, id: u32, path: String) -> Result<Name, Self::Error> {
            let path = if path == "." || path.is_empty() {
                "/".to_owned()
            } else {
                path
            };
            Ok(Name {
                id,
                files: vec![File::dummy(path)],
            })
        }

        async fn lstat(&mut self, id: u32, path: String) -> Result<Attrs, Self::Error> {
            if self.folders()?.contains(&path) {
                Ok(Attrs {
                    id,
                    attrs: dir_attrs(),
                })
            } else {
                Err(StatusCode::NoSuchFile)
            }
        }

        async fn stat(&mut self, id: u32, path: String) -> Result<Attrs, Self::Error> {
            self.lstat(id, path).await
        }

        async fn opendir(&mut self, id: u32, path: String) -> Result<Handle, Self::Error> {
            if !self.folders()?.contains(&path) {
                return Err(StatusCode::NoSuchFile);
            }
            self.handles.insert(path.clone(), false);
            Ok(Handle { id, handle: path })
        }

        async fn readdir(&mut self, id: u32, handle: String) -> Result<Name, Self::Error> {
            let done = self.handles.get_mut(&handle).ok_or(StatusCode::Failure)?;
            if std::mem::replace(done, true) {
                return Err(StatusCode::Eof);
            }
            let names = children(&*self.folders()?, &handle);
            Ok(Name {
                id,
                files: names.into_iter().map(|n| File::new(n, dir_attrs())).collect(),
            })
        }

        async fn close(&mut self, id: u32, handle: String) -> Result<Status, Self::Error> {
            self.handles.remove(&handle);
            Ok(ok(id))
        }

        async fn mkdir(
            &mut self,
            id: u32,
            path: String,
            _attrs: FileAttributes,
        ) -> Result<Status, Self::Error> {
            if self.folders()?.insert(path) {
                Ok(ok(id))
            } else {
                Err(StatusCode::Failure)
            }
        }

        async fn rmdir(&mut self, id: u32, path: String) -> Result<Status, Self::Error> {
            let mut folders = self.folders()?;
            if !children(&folders, &path).is_empty() || !folders.remove(&path) {
                return Err(StatusCode::Failure);
            }
            Ok(ok(id))
        }

        async fn rename(&mut self, id: u32, from: String, to: String) -> Result<Status, Self::Error> {
            let mut folders = self.folders()?;
            if folders.contains(&to) || !children(&folders, &from).is_empty() || !folders.remove(&from) {
                return Err(StatusCode::Failure);
            }
            folders.insert(to);
            Ok(ok(id))
        }
    }
}

#[tokio::test]
async fn files_session_is_its_own_connection_next_to_the_terminal() {
    let tree = sftp_server::tree(&["/", "/projects", "/projects/old"]);
    let port = ssh_server::start_with_sftp(std::sync::Arc::clone(&tree)).await;
    let (services, mut events, _creds, _dir) = services();
    let profile = services
        .save_profile(None, ssh_draft(port), SecretUpdate::Set(SecretString::from("pw")))
        .await
        .expect("save");

    let terminal = services
        .connect(profile.id, ConnectCredentials::default())
        .await
        .expect("terminal");
    trust_server(&services, &mut events).await;
    next_status(&mut events, terminal, |s| *s == SessionStatus::Connected).await;

    // Same profile, second connection: the host key is already known (the
    // protocol stays SSH), so no prompt.
    let files = services
        .open_files(profile.id, ConnectCredentials::default())
        .await
        .expect("files");
    next_status(&mut events, files, |s| *s == SessionStatus::Connected).await;
    assert!(events.app.try_recv().is_err());
    let snapshot = services.sessions().snapshot(files).expect("snapshot");
    assert_eq!(
        (snapshot.protocol, snapshot.kind),
        (Protocol::Ssh, SessionKind::Files)
    );
    assert_eq!(
        services.sessions().snapshot(terminal).map(|s| s.kind),
        Some(SessionKind::Terminal)
    );
    assert!(matches!(
        services.sessions().surface(files),
        Some(SessionSurface::Files { .. })
    ));

    let listing = services.files_list(files, None).await.expect("list");
    assert_eq!(listing.path, "/");
    assert_eq!(listing.entries.len(), 1);
    assert_eq!(listing.entries[0].name, "projects");
    assert_eq!(
        services
            .files_create_dir(files, "/projects".into(), "new".into())
            .await
            .expect("mkdir"),
        "/projects/new"
    );
    assert!(matches!(
        services
            .files_create_dir(files, "/projects".into(), "new".into())
            .await,
        Err(AppError::Sftp(SftpError::AlreadyExists))
    ));
    assert_eq!(
        services
            .files_rename(files, "/projects".into(), "new".into(), "renamed".into())
            .await
            .expect("rename"),
        "/projects/renamed"
    );
    services
        .files_remove(files, "/projects".into(), "renamed".into(), true)
        .await
        .expect("rmdir");
    assert!(matches!(
        services
            .files_remove(files, "/".into(), "projects".into(), true)
            .await,
        Err(AppError::Sftp(SftpError::NotEmpty))
    ));
    assert!(!tree.lock().expect("lock").contains("/projects/renamed"));

    // The same operations reach the side panel's SFTP channel of the
    // terminal session.
    let listing = services
        .files_list(terminal, Some("/projects".into()))
        .await
        .expect("list through the terminal");
    assert_eq!(listing.entries.len(), 1);

    // Closing the terminal never touches the files session.
    services.sessions().close(terminal).expect("close");
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(
        services.sessions().snapshot(files).map(|s| s.status),
        Some(SessionStatus::Connected)
    );
    assert!(services.files_list(files, None).await.is_ok());

    // Closed: gone, and its file system with it.
    services.sessions().close(files).expect("close");
    tokio::time::timeout(WAIT, async {
        while services.sessions().snapshot(files).is_some() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("removed");
    assert!(matches!(
        services.files_list(files, None).await,
        Err(AppError::NotFound)
    ));
    assert!(services.shutdown(WAIT).await);
}

#[tokio::test]
async fn files_sessions_are_for_ssh_profiles_and_validate_names() {
    let (services, _events, _creds, _dir) = services();
    let rdp = services
        .save_profile(
            None,
            ProfileDraft {
                name: "Desktop".into(),
                host: "127.0.0.1".into(),
                port: 3389,
                username: "tester".into(),
                group_id: None,
                tags: vec![],
                options: ConnectionOptions::Rdp(RdpOptions::default()),
            },
            SecretUpdate::Keep,
        )
        .await
        .expect("save");
    assert!(matches!(
        services.open_files(rdp.id, ConnectCredentials::default()).await,
        Err(AppError::Unsupported(_))
    ));
    assert!(services.sessions().list().is_empty());

    let unknown = SessionId::new();
    assert!(matches!(
        services.files_create_dir(unknown, "/".into(), "a/b".into()).await,
        Err(AppError::Sftp(SftpError::InvalidName(
            sftp_engine::NameError::ForbiddenCharacter
        )))
    ));
    assert!(matches!(
        services
            .files_rename(unknown, "/".into(), "../x".into(), "y".into())
            .await,
        Err(AppError::Sftp(SftpError::UnsafeName))
    ));
    assert!(matches!(
        services
            .files_remove(unknown, "/".into(), "..".into(), true)
            .await,
        Err(AppError::Sftp(SftpError::UnsafeName))
    ));
    assert!(matches!(
        services.files_list(unknown, None).await,
        Err(AppError::NotFound)
    ));
}

#[tokio::test]
async fn files_session_without_sftp_fails_and_has_no_file_system() {
    let port = ssh_server::start().await;
    let (services, mut events, _creds, _dir) = services();
    let profile = services
        .save_profile(None, ssh_draft(port), SecretUpdate::Set(SecretString::from("pw")))
        .await
        .expect("save");
    let files = services
        .open_files(profile.id, ConnectCredentials::default())
        .await
        .expect("files");
    trust_server(&services, &mut events).await;
    let failure = next_failure(&mut events, files).await;
    assert_eq!(failure.kind, FailureKind::Protocol);
    assert!(matches!(
        services.files_list(files, None).await,
        Err(AppError::Sftp(SftpError::NotConnected))
    ));
    assert!(services.shutdown(WAIT).await);
}

// ----- transfer queue and local pane (ADR 0021) --------------------------------

/// Waits for the finished events of `ids` (other events are skipped).
async fn transfer_outcomes(
    events: &mut EventStreams,
    ids: &[TransferId],
) -> HashMap<TransferId, crate::TransferOutcome> {
    let mut outcomes = HashMap::new();
    tokio::time::timeout(WAIT, async {
        while outcomes.len() < ids.len() {
            if let AppEvent::TransferFinished { id, outcome, .. } = events.app.recv().await.expect("events")
                && ids.contains(&id)
            {
                assert!(outcomes.insert(id, outcome).is_none(), "finished twice");
            }
        }
    })
    .await
    .expect("transfers finish in time");
    outcomes
}

/// A connected files session on a test server serving `tree`.
async fn files_session(tree: &sftp_server::Tree) -> (Services, EventStreams, SessionId, tempfile::TempDir) {
    let port = ssh_server::start_with_sftp(std::sync::Arc::clone(tree)).await;
    let (services, mut events, _creds, dir) = services();
    let profile = services
        .save_profile(None, ssh_draft(port), SecretUpdate::Set(SecretString::from("pw")))
        .await
        .expect("save");
    let files = services
        .open_files(profile.id, ConnectCredentials::default())
        .await
        .expect("files");
    trust_server(&services, &mut events).await;
    next_status(&mut events, files, |s| *s == SessionStatus::Connected).await;
    (services, events, files, dir)
}

#[tokio::test]
async fn queued_folder_transfers_never_overwrite_or_merge() {
    let tree = sftp_server::tree(&["/", "/projects", "/projects/a", "/projects/a/b"]);
    let (services, mut events, files, dir) = files_session(&tree).await;
    let local = services.local_home().await.expect("downloads folder");
    assert_eq!(local, dir.path().join("downloads"));

    // A local folder with the same name is never merged into.
    std::fs::create_dir(local.join("projects")).expect("mkdir");
    std::fs::write(local.join("projects/keep.txt"), b"mine").expect("write");
    let ids = services
        .enqueue_download(files, "/".into(), vec!["projects".into()], local.clone())
        .await
        .expect("queued");
    let outcomes = transfer_outcomes(&mut events, &ids).await;
    assert_eq!(outcomes[&ids[0]], crate::TransferOutcome::Done);
    assert_eq!(
        std::fs::read(local.join("projects/keep.txt")).expect("kept"),
        b"mine"
    );
    assert!(!local.join("projects/a").exists());
    assert!(
        local.join("projects (1)/a/b").is_dir(),
        "a free name, never merged"
    );

    let source = dir.path().join("source");
    std::fs::create_dir_all(source.join("upload-me/inner")).expect("mkdir");
    let ids = services
        .enqueue_upload(files, vec![source.join("upload-me")], "/projects".into())
        .await
        .expect("queued");
    let outcomes = transfer_outcomes(&mut events, &ids).await;
    assert_eq!(outcomes[&ids[0]], crate::TransferOutcome::Done);
    assert!(tree.lock().expect("tree").contains("/projects/upload-me/inner"));
    let ids = services
        .enqueue_upload(files, vec![source.join("upload-me")], "/projects".into())
        .await
        .expect("queued");
    let outcomes = transfer_outcomes(&mut events, &ids).await;
    assert!(matches!(&outcomes[&ids[0]], crate::TransferOutcome::Failed(m) if m.contains("already exists")));
    assert!(services.transfers_of(files).is_empty());
    assert!(services.shutdown(WAIT).await);
}

#[tokio::test]
async fn closing_a_files_session_cancels_its_transfers() {
    let tree = sftp_server::tree(&["/", "/projects", "/projects/a", "/projects/a/b"]);
    let (services, mut events, files, _dir) = files_session(&tree).await;
    let local = services.local_home().await.expect("downloads folder");
    let ids = services
        .enqueue_download(files, "/".into(), vec!["projects".into(); 200], local)
        .await
        .expect("queued");
    assert_eq!(ids.len(), 200);
    assert!(!services.transfers_of(files).is_empty());

    services.sessions().close(files).expect("close");
    let outcomes = transfer_outcomes(&mut events, &ids).await;
    assert!(outcomes.values().any(|o| *o == crate::TransferOutcome::Cancelled));
    assert!(outcomes.values().all(|o| matches!(
        o,
        crate::TransferOutcome::Done | crate::TransferOutcome::Cancelled
    )));
    assert!(services.transfers_of(files).is_empty());
    assert!(services.shutdown(WAIT).await);
}

#[tokio::test]
async fn transfers_are_checked_before_they_are_queued() {
    let tree = sftp_server::tree(&["/", "/projects"]);
    let (services, _events, files, dir) = files_session(&tree).await;
    let local = services.local_home().await.expect("downloads folder");
    let unknown = SessionId::new();

    assert!(matches!(
        services
            .enqueue_download(unknown, "/".into(), vec!["projects".into()], local.clone())
            .await,
        Err(AppError::NotFound)
    ));
    assert!(matches!(
        services
            .enqueue_download(files, "/".into(), vec!["missing".into()], local.clone())
            .await,
        Err(AppError::NotFound)
    ));
    assert!(matches!(
        services
            .enqueue_download(files, "/".into(), vec!["../escape".into()], local.clone())
            .await,
        Err(AppError::Sftp(SftpError::UnsafeName))
    ));
    assert!(matches!(
        services
            .enqueue_download(
                files,
                "/".into(),
                vec!["projects".into()],
                PathBuf::from("relative")
            )
            .await,
        Err(AppError::Io(std::io::ErrorKind::InvalidInput))
    ));
    assert!(matches!(
        services
            .enqueue_download(
                files,
                "/".into(),
                vec!["projects".into()],
                dir.path().join("missing")
            )
            .await,
        Err(AppError::Io(std::io::ErrorKind::NotFound))
    ));
    assert!(matches!(
        services
            .enqueue_download(
                files,
                "/".into(),
                vec!["projects".into(); MAX_QUEUED_TRANSFERS + 1],
                local.clone()
            )
            .await,
        Err(AppError::QueueFull)
    ));
    assert!(matches!(
        services
            .enqueue_upload(files, vec![PathBuf::from("relative.txt")], "/".into())
            .await,
        Err(AppError::Io(std::io::ErrorKind::InvalidInput))
    ));
    assert!(matches!(
        services
            .enqueue_upload(files, vec![local.clone()], String::new())
            .await,
        Err(AppError::Sftp(_))
    ));
    assert!(services.transfers_of(files).is_empty());

    // Not connected any more: refused.
    services.sessions().disconnect(files).expect("disconnect");
    tokio::time::timeout(WAIT, async {
        while services.sessions().snapshot(files).map(|s| s.status) == Some(SessionStatus::Connected) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("disconnected");
    assert!(matches!(
        services
            .enqueue_upload(files, vec![local.clone()], "/".into())
            .await,
        Err(AppError::Sftp(SftpError::NotConnected))
    ));
    assert!(!services.cancel_transfer(TransferId(u64::MAX)).await);
    assert!(services.shutdown(WAIT).await);
}

#[tokio::test]
async fn the_local_pane_lists_and_creates_folders() {
    let (services, _events, _creds, _dir) = services();
    let home = services.local_home().await.expect("downloads folder");
    assert!(home.is_dir());
    let created = services
        .create_local_dir(home.clone(), "New folder".into())
        .await
        .expect("mkdir");
    assert_eq!(created, home.join("New folder"));
    assert!(matches!(
        services.create_local_dir(home.clone(), "New folder".into()).await,
        Err(AppError::Sftp(SftpError::AlreadyExists))
    ));
    assert!(matches!(
        services.create_local_dir(home.clone(), "../up".into()).await,
        Err(AppError::Sftp(SftpError::InvalidName(_)))
    ));
    std::fs::write(home.join("note.txt"), b"hi").expect("write");
    let listing = services.list_local(home.clone()).await.expect("list");
    assert_eq!(listing.path, home);
    let mut names: Vec<_> = listing
        .entries
        .iter()
        .map(|e| (e.name.as_str(), e.is_dir))
        .collect();
    names.sort_unstable();
    assert_eq!(names, [("New folder", true), ("note.txt", false)]);
    assert!(matches!(
        services.list_local(PathBuf::from("relative")).await,
        Err(AppError::Sftp(SftpError::Local(std::io::ErrorKind::InvalidInput)))
    ));
}

fn ftp_draft(security: domain::FtpSecurity) -> ProfileDraft {
    ProfileDraft {
        name: "Local FTP".into(),
        host: "127.0.0.1".into(),
        port: 2121,
        username: "anonymous".into(),
        group_id: None,
        tags: vec![],
        options: ConnectionOptions::Ftp(domain::FtpOptions {
            security,
            ..domain::FtpOptions::default()
        }),
    }
}

#[tokio::test]
async fn ftp_passwords_are_stored_like_other_passwords() {
    let (services, _events, creds, _dir) = services();
    let profile = services
        .save_profile(
            None,
            ftp_draft(domain::FtpSecurity::ExplicitTls),
            SecretUpdate::Keep,
        )
        .await
        .expect("save");
    assert_eq!(
        services.credential_need(profile.id).await.expect("need"),
        CredentialNeed::Password
    );

    let profile = services
        .save_profile(
            Some(profile.id),
            profile.to_draft(),
            SecretUpdate::Set(SecretString::from("saved-test-secret")),
        )
        .await
        .expect("save the password");
    assert!(profile.has_saved_secret);
    assert_eq!(
        saved_password(&creds, profile.id).as_deref(),
        Some("saved-test-secret")
    );
    assert_eq!(
        creds.get(CredentialKey::key_passphrase(profile.id)).expect("get"),
        None
    );
    assert_eq!(
        services.credential_need(profile.id).await.expect("need"),
        CredentialNeed::None
    );

    // A password with a line break would inject an FTP command: refused,
    // and the saved one is kept.
    for bad in ["pw\r\nDELE x", "pw\n", "pw\r"] {
        assert!(matches!(
            services
                .save_profile(
                    Some(profile.id),
                    profile.to_draft(),
                    SecretUpdate::Set(SecretString::from(bad)),
                )
                .await,
            Err(AppError::Validation(ValidationError::InvalidFtpPassword))
        ));
    }
    assert_eq!(
        saved_password(&creds, profile.id).as_deref(),
        Some("saved-test-secret")
    );

    services.delete_profile(profile.id).await.expect("delete");
    assert_eq!(saved_password(&creds, profile.id), None);
}

/// A minimal plain FTP server on 127.0.0.1 with one folder `docs` (one
/// control connection; EPSV and LIST only).
async fn tiny_ftp_server() -> u16 {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port = listener.local_addr().expect("addr").port();
    tokio::spawn(async move {
        let Ok((socket, _)) = listener.accept().await else {
            return;
        };
        let mut control = BufReader::new(socket);
        let mut passive = None;
        let _ = control.get_mut().write_all(b"220 ready\r\n").await;
        let mut line = String::new();
        while control.read_line(&mut line).await.unwrap_or(0) > 0 {
            let command = line.split_whitespace().next().unwrap_or("").to_ascii_uppercase();
            line.clear();
            let reply: &[u8] = match command.as_str() {
                "USER" => b"331 password\r\n",
                "PASS" => b"230 logged in\r\n",
                "FEAT" => b"211-Features:\r\n EPSV\r\n211 End\r\n",
                "PWD" => b"257 \"/\" is current\r\n",
                "EPSV" => {
                    let data = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
                    let port = data.local_addr().expect("addr").port();
                    passive = Some(data);
                    let text = format!("229 Entering Extended Passive Mode (|||{port}|)\r\n");
                    let _ = control.get_mut().write_all(text.as_bytes()).await;
                    continue;
                }
                "LIST" => {
                    let _ = control.get_mut().write_all(b"150 listing\r\n").await;
                    if let Some(data) = passive.take()
                        && let Ok((mut data, _)) = data.accept().await
                    {
                        let _ = data
                            .write_all(b"drwxr-xr-x 1 owner group 0 Jan 02 03:04 docs\r\n")
                            .await;
                    }
                    b"226 done\r\n"
                }
                "TYPE" | "CWD" | "NOOP" => b"200 ok\r\n",
                _ => b"502 not implemented\r\n",
            };
            let _ = control.get_mut().write_all(reply).await;
        }
    });
    port
}

#[tokio::test]
async fn ftp_profiles_open_a_files_session() {
    let (services, mut events, creds, _dir) = services();
    let mut draft = ftp_draft(domain::FtpSecurity::Plain);
    draft.port = tiny_ftp_server().await;
    let profile = services
        .save_profile(None, draft, SecretUpdate::Keep)
        .await
        .expect("save");

    // A password with a line break is refused before anything else.
    assert!(matches!(
        services
            .connect(profile.id, typed(None, "pw\r\nDELE x", true))
            .await,
        Err(AppError::Validation(ValidationError::InvalidFtpPassword))
    ));
    assert_eq!(saved_password(&creds, profile.id), None);
    assert_eq!(services.sessions().len(), 0);

    // "Connect" opens the explorer: FTP has no terminal.
    let session = services
        .connect(profile.id, typed(None, "typed-test-secret", false))
        .await
        .expect("connect");
    next_status(&mut events, session, |s| *s == SessionStatus::Connected).await;
    let snapshot = services.sessions().snapshot(session).expect("snapshot");
    assert_eq!(
        (snapshot.protocol, snapshot.kind),
        (Protocol::Ftp, SessionKind::Files)
    );
    assert!(matches!(
        services.sessions().surface(session),
        Some(SessionSurface::Files { .. })
    ));
    let listing = services.files_list(session, None).await.expect("list");
    assert_eq!(listing.path, "/");
    assert_eq!(listing.entries.len(), 1);
    assert_eq!(listing.entries[0].name, "docs");
    assert!(listing.entries[0].is_dir);
    assert_eq!(saved_password(&creds, profile.id), None, "not remembered");
}

#[tokio::test]
async fn imported_ftp_profiles_always_use_tls() {
    let (source, _events, _creds, dir) = services();
    let mut draft = ftp_draft(domain::FtpSecurity::Plain);
    if let ConnectionOptions::Ftp(ftp) = &mut draft.options {
        ftp.start_dir = Some("/pub".into());
        ftp.connect_timeout_secs = 42;
    }
    source
        .save_profile(None, draft, SecretUpdate::Keep)
        .await
        .expect("save");
    let path = dir.path().join("export.json");
    let catalog = source.load().await.expect("load");
    std::fs::write(
        &path,
        import_export::export(&catalog.profiles, &catalog.groups).expect("json"),
    )
    .expect("write");
    let exported: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).expect("read")).expect("json");
    assert_eq!(
        exported["profiles"][0]["options"]["security"], "plain",
        "exports keep the stored value"
    );

    let (target, _events, _creds, _dir) = services();
    let report = target.import_from(path, None).await.expect("import");
    assert_eq!(report.imported, 1);
    let imported = target.load().await.expect("load").profiles;
    assert_eq!(
        imported[0].options,
        ConnectionOptions::Ftp(domain::FtpOptions {
            security: domain::FtpSecurity::ExplicitTls,
            connect_timeout_secs: 42,
            start_dir: Some("/pub".into()),
        })
    );
}

#[test]
fn ftp_logins_and_transfers_follow_the_adr() {
    let now = OffsetDateTime::UNIX_EPOCH;
    let then = ftp_draft(domain::FtpSecurity::ExplicitTls)
        .into_new_profile(now)
        .expect("valid");
    let mut edited = then.clone();
    edited.options = ConnectionOptions::Ftp(domain::FtpOptions {
        security: domain::FtpSecurity::Plain,
        ..domain::FtpOptions::default()
    });
    assert!(same_login(&then, &then, "anonymous"));
    assert!(same_login(&edited, &then, "anonymous"));
    assert!(!same_login(&then, &then, "someone-else"));
    let mut moved = then.clone();
    moved.port = 21;
    assert!(!same_login(&moved, &then, "anonymous"));
    let ssh = ssh_draft(2121).into_new_profile(now).expect("valid");
    assert!(!same_login(&ssh, &then, "anonymous"));

    assert_eq!(secret_key(&then), CredentialKey::password(then.id));
    assert_eq!(transfer_concurrency(Protocol::Ftp), 1);
    assert_eq!(transfer_concurrency(Protocol::Ssh), 2);
}
