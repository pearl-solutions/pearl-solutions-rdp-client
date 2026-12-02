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
    use std::sync::Arc;

    use russh::keys::{Algorithm, PrivateKey};
    use russh::server::{Auth, Msg, Session};
    use russh::{Channel, ChannelId};
    use tokio::net::TcpListener;

    #[derive(Clone)]
    struct Handler;

    impl russh::server::Handler for Handler {
        type Error = russh::Error;

        async fn auth_password(&mut self, user: &str, password: &str) -> Result<Auth, Self::Error> {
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
                tokio::spawn(async move {
                    if let Ok(session) = russh::server::run_stream(config, socket, Handler).await {
                        let _ = session.await;
                    }
                });
            }
        });
        port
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
