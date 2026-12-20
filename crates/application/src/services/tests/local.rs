//! Local terminal sessions (ADR 0025). The sessions run `/bin/sh`, so they
//! are Unix only; ConPTY and WSL cannot run here.

use domain::{LocalShell, LocalTerminalOptions};

use super::*;

fn sh(script: &str) -> LocalShell {
    LocalShell::Program {
        program: "/bin/sh".into(),
        args: vec!["-c".into(), script.into()],
    }
}

fn local_draft(shell: LocalShell) -> ProfileDraft {
    let mut draft = ProfileDraft::new(Protocol::Local);
    draft.name = "Shell".into();
    draft.options = ConnectionOptions::Local(LocalTerminalOptions {
        shell,
        ..LocalTerminalOptions::default()
    });
    draft
}

fn screen(services: &Services, id: SessionId) -> String {
    let Some(SessionSurface::Terminal {
        terminal, channels, ..
    }) = services.sessions().surface(id)
    else {
        panic!("terminal surface expected");
    };
    assert!(channels.is_none(), "no SFTP side panel for a local terminal");
    let snapshot = terminal.lock().expect("terminal").snapshot();
    snapshot
        .lines
        .iter()
        .map(|l| l.text())
        .collect::<Vec<_>>()
        .join("\n")
}

async fn removed(events: &mut EventStreams, id: SessionId) {
    tokio::time::timeout(WAIT, async {
        loop {
            match events.sessions.recv().await {
                Some(SessionEvent::Removed { id: got }) if got == id => return,
                Some(_) => {}
                None => panic!("closed"),
            }
        }
    })
    .await
    .expect("removed in time");
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_saved_local_terminal_runs_its_program_without_credentials() {
    let (services, mut events, creds, _dir) = services();
    let profile = services
        .save_profile(
            None,
            local_draft(sh("printf 'from profile'; exit 4")),
            SecretUpdate::Keep,
        )
        .await
        .expect("saved");
    assert_eq!(
        services.credential_need(profile.id).await.expect("need"),
        CredentialNeed::None
    );
    assert!(matches!(
        services
            .open_files(profile.id, ConnectCredentials::default())
            .await,
        Err(AppError::Unsupported(_))
    ));
    let id = services
        .connect(profile.id, ConnectCredentials::default())
        .await
        .expect("connect");
    let snapshot = services.sessions().snapshot(id).expect("snapshot");
    assert_eq!(
        (snapshot.protocol, snapshot.kind),
        (Protocol::Local, SessionKind::Terminal)
    );
    next_status(&mut events, id, |s| *s == SessionStatus::Connected).await;
    next_status(&mut events, id, |s| *s == SessionStatus::Disconnected).await;
    let shown = screen(&services, id);
    assert!(shown.contains("from profile"), "{shown}");
    assert!(shown.contains("[process exited with code 4]"), "{shown}");
    // Nothing was read from or written to the credential store.
    assert!(saved_password(&creds, profile.id).is_none());
    assert_eq!(services.credential_retry(id).await, None);

    // An explicit reconnection starts the program again.
    services.sessions().reconnect(id).expect("reconnect");
    next_status(&mut events, id, |s| *s == SessionStatus::Connected).await;
    services.sessions().close(id).expect("close");
    removed(&mut events, id).await;
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn the_quick_terminal_saves_nothing_and_closes_its_program() {
    let (services, mut events, _creds, _dir) = services();
    services.set_quick_terminal_shell(sh("echo quick; sleep 300"));
    let id = services.open_local_terminal().expect("open");
    next_status(&mut events, id, |s| *s == SessionStatus::Connected).await;
    let catalog = services.load().await.expect("load");
    assert!(catalog.profiles.is_empty(), "nothing is saved");
    let snapshot = services.sessions().snapshot(id).expect("snapshot");
    assert_eq!(snapshot.title, "Local terminal");
    assert_eq!(snapshot.protocol, Protocol::Local);

    services
        .sessions()
        .send(id, protocol_api::EngineCommand::TerminalInput(b"x".to_vec()))
        .expect("input accepted");
    services.sessions().close(id).expect("close");
    // `sleep 300` is hung up: the session goes away well before.
    removed(&mut events, id).await;
    assert!(services.sessions().snapshot(id).is_none());
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn a_picked_shell_runs_and_duplicates_into_a_second_session() {
    let (services, mut events, _creds, _dir) = services();
    let first = services
        .open_local_shell(sh("echo picked; sleep 300"))
        .expect("open");
    next_status(&mut events, first, |s| *s == SessionStatus::Connected).await;
    let second = services.duplicate_local(first).expect("duplicate");
    assert_ne!(first, second);
    next_status(&mut events, second, |s| *s == SessionStatus::Connected).await;
    let (a, b) = (
        services.sessions().snapshot(first).expect("first"),
        services.sessions().snapshot(second).expect("second"),
    );
    assert_eq!(a.profile_id, b.profile_id, "same (unsaved) profile");
    tokio::time::timeout(WAIT, async {
        while !screen(&services, second).contains("picked") {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the duplicate runs the same shell");
    assert!(services.load().await.expect("load").profiles.is_empty());
    for id in [first, second] {
        services.sessions().close(id).expect("close");
        removed(&mut events, id).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn only_known_local_sessions_are_duplicated_here() {
    let (services, _events, _creds, _dir) = services();
    assert!(matches!(
        services.duplicate_local(SessionId::new()),
        Err(AppError::NotFound)
    ));
}

#[tokio::test(flavor = "multi_thread")]
async fn importing_skips_local_terminals_with_a_custom_command() {
    let (services, _events, _creds, dir) = services();
    let profiles = vec![
        local_draft(LocalShell::Default)
            .into_new_profile(OffsetDateTime::UNIX_EPOCH)
            .expect("valid"),
        local_draft(sh("echo hidden"))
            .into_new_profile(OffsetDateTime::UNIX_EPOCH)
            .expect("valid"),
    ];
    let path = dir.path().join("profiles.json");
    std::fs::write(&path, import_export::export(&profiles, &[]).expect("export")).expect("write");
    let report = services.import_from(path, None).await.expect("import");
    assert_eq!(report.imported, 1);
    assert_eq!(
        report.rejected,
        vec![(1, import_export::CUSTOM_COMMAND_SKIPPED.to_owned())]
    );
    let catalog = services.load().await.expect("load");
    assert_eq!(catalog.profiles.len(), 1);
    assert_eq!(catalog.profiles[0].options, profiles[0].options);
}

#[tokio::test(flavor = "multi_thread")]
async fn shell_detection_runs_off_the_caller() {
    let (services, _events, _creds, _dir) = services();
    let shells = services.detect_shells().await;
    assert!(shells.len() <= local_engine::detect::MAX_SHELLS);
}

#[tokio::test(flavor = "multi_thread")]
async fn archived_local_terminals_never_bring_a_secret() {
    let (services, _events, creds, dir) = services();
    let profile = local_draft(LocalShell::Default)
        .into_new_profile(OffsetDateTime::UNIX_EPOCH)
        .expect("valid");
    let password = SecretString::from("archive-password");
    let secrets = ArchiveSecrets {
        profile: vec![(profile.id, SecretString::from("planted"))],
        gateway: Vec::new(),
    };
    let bytes = archive::seal(std::slice::from_ref(&profile), &[], &secrets, &password).expect("seal");
    let path = dir.path().join("local.psrc");
    std::fs::write(&path, bytes).expect("write");
    let report = services.import_from(path, Some(password)).await.expect("import");
    assert_eq!((report.imported, report.secrets), (1, 0));
    assert!(!services.load().await.expect("load").profiles[0].has_saved_secret);
    assert!(creds.get(secret_key(&profile)).expect("get").is_none());
}
