use std::path::PathBuf;

use domain::{ProfileDraft, RdpOptions, SshAuthMethod, SshOptions};

use super::*;

fn ssh_profile(name: &str) -> ConnectionProfile {
    ProfileDraft {
        name: name.into(),
        host: "ssh.example.test".into(),
        port: 2222,
        username: "alice".into(),
        group_id: None,
        tags: vec!["lab".into(), "linux".into()],
        options: ConnectionOptions::Ssh(SshOptions {
            auth: SshAuthMethod::PublicKey {
                key_path: PathBuf::from("/home/alice/.ssh/id_ed25519"),
            },
            ..SshOptions::default()
        }),
    }
    .into_new_profile(OffsetDateTime::UNIX_EPOCH + time::Duration::days(1))
    .expect("valid")
}

fn rdp_profile(name: &str) -> ConnectionProfile {
    ProfileDraft {
        name: name.into(),
        host: "192.0.2.5".into(),
        port: 3389,
        username: "bob".into(),
        group_id: None,
        tags: vec![],
        options: ConnectionOptions::Rdp(RdpOptions {
            domain: Some("CORP".into()),
            ..RdpOptions::default()
        }),
    }
    .into_new_profile(OffsetDateTime::UNIX_EPOCH)
    .expect("valid")
}

#[test]
fn fresh_database_is_at_current_version() {
    let store = Store::open_in_memory().expect("open");
    assert_eq!(store.schema_version().expect("version"), CURRENT_SCHEMA_VERSION);
}

#[test]
fn reopening_is_idempotent() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("db.sqlite");
    {
        let mut store = Store::open(&path).expect("open");
        store.upsert_profile(&ssh_profile("a")).expect("insert");
    }
    let store = Store::open(&path).expect("reopen");
    assert_eq!(store.schema_version().expect("version"), CURRENT_SCHEMA_VERSION);
    assert_eq!(store.list_profiles().expect("list").len(), 1);
}

#[test]
fn newer_schema_is_refused() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("db.sqlite");
    drop(Store::open(&path).expect("open"));
    {
        let conn = Connection::open(&path).expect("raw open");
        conn.execute(
            "INSERT INTO schema_migrations (version, applied_at) VALUES (99, 'x')",
            [],
        )
        .expect("insert");
    }
    match Store::open(&path) {
        Err(StorageError::NewerSchema { found: 99, supported }) => {
            assert_eq!(supported, CURRENT_SCHEMA_VERSION);
        }
        other => panic!("unexpected: {other:?}"),
    }
}

#[test]
fn v1_fixture_is_still_readable() {
    // Backward compatibility: rows written by schema v1 with options blob
    // version 1 must keep loading in later versions.
    let store = Store::open_in_memory().expect("open");
    store
        .conn
        .execute_batch(
            r#"INSERT INTO connection_profiles VALUES (
                '7d0f5b8e-2a52-4a8e-9a4c-0d3f8e1c2b11', 'Legacy', 'ssh', 'legacy.example.test', 22,
                'root', NULL, 1,
                '{"protocol":"ssh","auth":{"method":"password"},"connect_timeout_secs":10,"keepalive_interval_secs":0,"term":"xterm","scrollback_lines":500}',
                1, '2025-01-01T00:00:00Z', '2025-01-02T00:00:00Z', NULL);
               INSERT INTO profile_tags VALUES ('7d0f5b8e-2a52-4a8e-9a4c-0d3f8e1c2b11', 'old');"#,
        )
        .expect("fixture");
    let profiles = store.list_profiles().expect("list");
    assert_eq!(profiles.len(), 1);
    let p = &profiles[0];
    assert_eq!(p.name, "Legacy");
    assert!(p.has_saved_secret);
    assert_eq!(p.tags, vec!["old".to_owned()]);
    let ConnectionOptions::Ssh(ssh) = &p.options else {
        panic!("ssh options");
    };
    assert_eq!(ssh.scrollback_lines, 500);
}

#[test]
fn profile_round_trip() {
    let mut store = Store::open_in_memory().expect("open");
    let mut ssh = ssh_profile("Server");
    let rdp = rdp_profile("Desktop");
    store.upsert_profile(&ssh).expect("insert ssh");
    store.upsert_profile(&rdp).expect("insert rdp");
    assert_eq!(store.get_profile(ssh.id).expect("get"), Some(ssh.clone()));
    assert_eq!(store.get_profile(rdp.id).expect("get"), Some(rdp.clone()));

    ssh.tags = vec!["changed".into()];
    ssh.name = "Server 2".into();
    store.upsert_profile(&ssh).expect("update");
    let names: Vec<_> = store
        .list_profiles()
        .expect("list")
        .into_iter()
        .map(|p| p.name)
        .collect();
    assert_eq!(names, vec!["Desktop", "Server 2"]);
    assert_eq!(
        store.get_profile(ssh.id).expect("get").map(|p| p.tags),
        Some(vec!["changed".to_owned()])
    );

    store.delete_profile(ssh.id).expect("delete");
    assert_eq!(store.get_profile(ssh.id).expect("get"), None);
}

#[test]
fn invalid_profile_is_not_written() {
    let mut store = Store::open_in_memory().expect("open");
    let mut p = ssh_profile("x");
    p.host = "bad host".into();
    assert!(matches!(store.upsert_profile(&p), Err(StorageError::Invalid(_))));
    assert!(store.list_profiles().expect("list").is_empty());
}

#[test]
fn corrupted_rows_are_skipped() {
    let mut store = Store::open_in_memory().expect("open");
    store.upsert_profile(&ssh_profile("good")).expect("insert");
    store
        .conn
        .execute_batch(
            r#"INSERT INTO connection_profiles VALUES
               ('not-a-uuid', 'Bad id', 'ssh', 'h', 22, 'u', NULL, 1, '{}', 0, '2025-01-01T00:00:00Z', '2025-01-01T00:00:00Z', NULL),
               ('11111111-1111-4111-8111-111111111111', 'Bad json', 'ssh', 'h', 22, 'u', NULL, 1, '{', 0, '2025-01-01T00:00:00Z', '2025-01-01T00:00:00Z', NULL),
               ('22222222-2222-4222-8222-222222222222', 'Future blob', 'ssh', 'h', 22, 'u', NULL, 7, '{}', 0, '2025-01-01T00:00:00Z', '2025-01-01T00:00:00Z', NULL),
               ('33333333-3333-4333-8333-333333333333', 'Mismatch', 'rdp', 'h', 22, 'u', NULL, 1, '{"protocol":"ssh","auth":{"method":"password"},"connect_timeout_secs":10,"keepalive_interval_secs":0,"term":"xterm","scrollback_lines":500}', 0, '2025-01-01T00:00:00Z', '2025-01-01T00:00:00Z', NULL),
               ('44444444-4444-4444-8444-444444444444', 'Bad host', 'ssh', 'bad host', 22, 'u', NULL, 1, '{"protocol":"ssh","auth":{"method":"password"},"connect_timeout_secs":10,"keepalive_interval_secs":0,"term":"xterm","scrollback_lines":500}', 0, '2025-01-01T00:00:00Z', '2025-01-01T00:00:00Z', NULL);"#,
        )
        .expect("fixture");
    let profiles = store.list_profiles().expect("list");
    assert_eq!(profiles.len(), 1);
    assert_eq!(profiles[0].name, "good");
}

#[test]
fn rdp_rows_written_before_opt_in_options_still_load() {
    let mut store = Store::open_in_memory().expect("open");
    store
        .conn
        .execute_batch(
            r#"INSERT INTO connection_profiles VALUES
               ('55555555-5555-4555-8555-555555555555', 'Old desktop', 'rdp', '192.0.2.7', 3389, 'u', NULL, 1, '{"protocol":"rdp","width":1024,"height":768,"domain":null,"security":"negotiate","connect_timeout_secs":30}', 0, '2025-01-01T00:00:00Z', '2025-01-01T00:00:00Z', NULL);"#,
        )
        .expect("fixture");
    let profiles = store.list_profiles().expect("list");
    assert_eq!(profiles.len(), 1);
    let ConnectionOptions::Rdp(rdp) = &profiles[0].options else {
        panic!("rdp options expected");
    };
    assert_eq!((rdp.width, rdp.height), (1024, 768));
    assert!(!rdp.graphics_pipeline && !rdp.audio && !rdp.clipboard);

    // Saving again writes the new fields and reads them back unchanged.
    let mut profile = profiles[0].clone();
    profile.options = ConnectionOptions::Rdp(RdpOptions {
        clipboard: true,
        ..rdp.clone()
    });
    store.upsert_profile(&profile).expect("update");
    assert_eq!(store.get_profile(profile.id).expect("get"), Some(profile));
}

#[test]
fn oversized_options_blob_is_rejected() {
    let huge = format!("{{\"protocol\":\"ssh\",\"pad\":\"{}\"}}", "x".repeat(70 * 1024));
    assert!(migrations::decode_options(1, &huge).is_none());
}

#[test]
fn deleting_group_ungroups_profiles() {
    let mut store = Store::open_in_memory().expect("open");
    let group = ConnectionGroup {
        id: GroupId::new(),
        name: "Lab".into(),
    };
    store.upsert_group(&group).expect("group");
    let mut p = ssh_profile("a");
    p.group_id = Some(group.id);
    store.upsert_profile(&p).expect("insert");
    assert_eq!(store.list_groups().expect("groups"), vec![group.clone()]);
    store.delete_group(group.id).expect("delete group");
    assert_eq!(
        store.get_profile(p.id).expect("get").and_then(|p| p.group_id),
        None
    );
}

#[test]
fn saved_secret_flag() {
    let mut store = Store::open_in_memory().expect("open");
    let p = ssh_profile("a");
    store.upsert_profile(&p).expect("insert");
    store.set_has_saved_secret(p.id, true).expect("flag");
    assert!(
        store
            .get_profile(p.id)
            .expect("get")
            .is_some_and(|p| p.has_saved_secret)
    );
    assert!(matches!(
        store.set_has_saved_secret(ProfileId::new(), true),
        Err(StorageError::NotFound)
    ));
}

#[test]
fn known_hosts_lifecycle() {
    let store = Store::open_in_memory().expect("open");
    let mut host = KnownHost {
        protocol: Protocol::Ssh,
        host: "ssh.example.test".into(),
        port: 22,
        key_type: "ssh-ed25519".into(),
        fingerprint: "SHA256:aaaa".into(),
        added_at: OffsetDateTime::UNIX_EPOCH,
    };
    store.upsert_known_host(&host).expect("insert");
    host.fingerprint = "SHA256:bbbb".into();
    store.upsert_known_host(&host).expect("replace");
    let found = store
        .known_hosts_for(Protocol::Ssh, "ssh.example.test", 22)
        .expect("lookup");
    assert_eq!(found, vec![host.clone()]);
    assert!(
        store
            .known_hosts_for(Protocol::Rdp, "ssh.example.test", 22)
            .expect("lookup")
            .is_empty()
    );
    assert_eq!(store.list_known_hosts().expect("list").len(), 1);
    store
        .delete_known_host(Protocol::Ssh, "ssh.example.test", 22)
        .expect("delete");
    assert!(store.list_known_hosts().expect("list").is_empty());
}

#[test]
fn settings_round_trip() {
    let store = Store::open_in_memory().expect("open");
    assert_eq!(store.get_setting("theme").expect("get"), None);
    store.set_setting("theme", "dark").expect("set");
    store.set_setting("theme", "light").expect("set");
    assert_eq!(store.get_setting("theme").expect("get").as_deref(), Some("light"));
}

#[test]
fn v1_database_is_upgraded_to_v2_without_losing_profiles() {
    // Backward compatibility: a database written by schema v1 (no
    // workspace tables) is upgraded in place.
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("db.sqlite");
    let profile = ssh_profile("Kept");
    {
        let mut store = Store::open(&path).expect("open");
        store.upsert_profile(&profile).expect("insert");
        store
            .conn
            .execute_batch(
                "DROP TABLE saved_workspace_entries;
                 DROP TABLE saved_workspaces;
                 DELETE FROM schema_migrations WHERE version > 1;",
            )
            .expect("downgrade to v1");
        assert_eq!(store.schema_version().expect("version"), 1);
    }
    let mut store = Store::open(&path).expect("reopen");
    assert_eq!(store.schema_version().expect("version"), 2);
    assert_eq!(store.get_profile(profile.id).expect("get"), Some(profile.clone()));
    assert!(store.list_workspaces().expect("list").is_empty());
    let workspace = SavedWorkspace::new("After upgrade", [profile.id]);
    store.upsert_workspace(&workspace).expect("save");
    assert_eq!(store.list_workspaces().expect("list"), vec![workspace]);
}

#[test]
fn workspace_round_trip_keeps_order() {
    let mut store = Store::open_in_memory().expect("open");
    let (a, b, c) = (ssh_profile("a"), rdp_profile("b"), rdp_profile("c"));
    for p in [&a, &b, &c] {
        store.upsert_profile(p).expect("insert");
    }
    let mut lab = SavedWorkspace::new("Lab", [c.id, a.id, b.id]);
    let other = SavedWorkspace::new("Another", [b.id]);
    store.upsert_workspace(&lab).expect("save");
    store.upsert_workspace(&other).expect("save");
    assert_eq!(
        store.list_workspaces().expect("list"),
        vec![other.clone(), lab.clone()]
    );

    // Updating replaces the name and the entries.
    lab.name = "Lab 2".into();
    lab.profiles = vec![b.id, c.id];
    store.upsert_workspace(&lab).expect("update");
    assert_eq!(
        store.list_workspaces().expect("list"),
        vec![other.clone(), lab.clone()]
    );

    store.delete_workspace(lab.id).expect("delete");
    assert_eq!(store.list_workspaces().expect("list"), vec![other]);
    // Profiles are never deleted with a workspace.
    assert_eq!(store.list_profiles().expect("list").len(), 3);
}

#[test]
fn invalid_workspaces_are_not_written() {
    let mut store = Store::open_in_memory().expect("open");
    let a = ssh_profile("a");
    store.upsert_profile(&a).expect("insert");
    let empty = SavedWorkspace::new("Empty", []);
    assert!(matches!(
        store.upsert_workspace(&empty),
        Err(StorageError::Invalid(_))
    ));
    // A profile that does not exist: nothing is written.
    let unknown = SavedWorkspace::new("Unknown", [a.id, ProfileId::new()]);
    assert!(matches!(
        store.upsert_workspace(&unknown),
        Err(StorageError::NotFound)
    ));
    assert!(store.list_workspaces().expect("list").is_empty());
}

#[test]
fn deleting_a_profile_updates_and_prunes_workspaces() {
    let mut store = Store::open_in_memory().expect("open");
    let (a, b) = (ssh_profile("a"), rdp_profile("b"));
    store.upsert_profile(&a).expect("insert");
    store.upsert_profile(&b).expect("insert");
    let both = SavedWorkspace::new("Both", [a.id, b.id]);
    let only_a = SavedWorkspace::new("Only a", [a.id]);
    store.upsert_workspace(&both).expect("save");
    store.upsert_workspace(&only_a).expect("save");
    // Editing a profile keeps it in its workspaces.
    let mut renamed = a.clone();
    renamed.name = "a2".into();
    store.upsert_profile(&renamed).expect("update");
    assert_eq!(store.list_workspaces().expect("list").len(), 2);

    store.delete_profile(a.id).expect("delete");
    let left = store.list_workspaces().expect("list");
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].id, both.id);
    assert_eq!(left[0].profiles, vec![b.id]);
}

#[test]
fn corrupted_workspace_rows_are_skipped() {
    let mut store = Store::open_in_memory().expect("open");
    let a = ssh_profile("a");
    store.upsert_profile(&a).expect("insert");
    let good = SavedWorkspace::new("Good", [a.id]);
    store.upsert_workspace(&good).expect("save");
    store
        .conn
        .execute_batch(&format!(
            "INSERT INTO saved_workspaces VALUES ('not-a-uuid', 'Bad id', 'x', 'x');
             INSERT INTO saved_workspaces VALUES ('{}', 'bad\nname', 'x', 'x');
             INSERT INTO saved_workspace_entries VALUES ('not-a-uuid', 0, '{}');",
            SavedWorkspaceId::new(),
            a.id
        ))
        .expect("corrupt");
    assert_eq!(store.list_workspaces().expect("list"), vec![good]);
}
