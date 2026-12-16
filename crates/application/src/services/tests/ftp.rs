//! FTP and FTPS profiles: stored passwords, files sessions, and import.

use super::*;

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
