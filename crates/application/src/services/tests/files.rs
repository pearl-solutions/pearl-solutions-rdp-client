//! Files sessions over SFTP: validation, file management, the transfer
//! queue, and the local pane.

use super::*;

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
