//! Profiles, groups, saved workspaces, and profile import, export, and
//! encrypted archives.

use super::*;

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
