use std::path::PathBuf;

use domain::{
    FtpOptions, FtpSecurity, LocalShell, LocalTerminalOptions, ProfileDraft, RdpOptions, SshAuthMethod,
    SshOptions,
};

use super::*;

mod profile_details;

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
fn profile_batches_are_insert_only_and_atomic() {
    let mut store = Store::open_in_memory().expect("store");
    let original = rdp_profile("Existing");
    store.upsert_profile(&original).expect("existing");
    let added = rdp_profile("New");
    let mut conflict = original.clone();
    conflict.name = "Changed".into();
    assert!(matches!(
        store.insert_profiles(&[added.clone(), conflict]),
        Err(StorageError::ProfileExists)
    ));
    assert_eq!(store.list_profiles().expect("unchanged"), [original]);
    let mut invalid = rdp_profile("Invalid");
    invalid.port = 0;
    assert!(matches!(
        store.insert_profiles(&[added.clone(), invalid]),
        Err(StorageError::Invalid(_))
    ));
    assert!(store.get_profile(added.id).expect("rolled back").is_none());
    store
        .insert_profiles(&[added.clone(), rdp_profile("Other")])
        .expect("insert");
    assert_eq!(store.get_profile(added.id).expect("get"), Some(added));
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
    assert_eq!(store.count_profiles().expect("count"), 6);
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
        let mut store = open_at(&path, 1);
        store.upsert_profile(&profile).expect("insert");
        assert_eq!(store.schema_version().expect("version"), 1);
    }
    let mut store = Store::open(&path).expect("reopen");
    assert_eq!(store.schema_version().expect("version"), CURRENT_SCHEMA_VERSION);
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

#[test]
fn ssh_agent_profile_round_trips_without_a_migration() {
    let mut store = Store::open_in_memory().expect("open");
    let mut profile = ssh_profile("agent");
    if let ConnectionOptions::Ssh(ssh) = &mut profile.options {
        ssh.auth = SshAuthMethod::Agent;
    }
    store.upsert_profile(&profile).expect("insert");
    assert_eq!(store.schema_version().expect("version"), CURRENT_SCHEMA_VERSION);
    let listed = store.list_profiles().expect("list");
    assert_eq!(listed, vec![profile]);
}

#[test]
fn rdp_gateway_profile_round_trips_without_a_migration() {
    let mut store = Store::open_in_memory().expect("open");
    let mut profile = rdp_profile("through a gateway");
    if let ConnectionOptions::Rdp(rdp) = &mut profile.options {
        rdp.gateway = Some(domain::RdpGateway {
            host: "gw.example.test".into(),
            port: 8443,
            use_session_credentials: false,
            username: "gw-user".into(),
        });
    }
    store.upsert_profile(&profile).expect("insert");
    assert_eq!(store.schema_version().expect("version"), CURRENT_SCHEMA_VERSION);
    assert_eq!(store.list_profiles().expect("list"), vec![profile]);
}

fn ftp_profile(name: &str) -> ConnectionProfile {
    ProfileDraft {
        name: name.into(),
        host: "files.example.test".into(),
        port: 21,
        username: "anonymous".into(),
        group_id: None,
        tags: vec!["files".into()],
        options: ConnectionOptions::Ftp(FtpOptions {
            security: FtpSecurity::Plain,
            connect_timeout_secs: 20,
            start_dir: Some("/pub".into()),
        }),
    }
    .into_new_profile(OffsetDateTime::UNIX_EPOCH)
    .expect("valid")
}

/// Opens `path` as a database at schema 2, built with the SQL that shipped
/// with schema 2 and with foreign keys on, as `Store::init` sets them.
fn open_v2(path: &Path) -> Store {
    open_at(path, 2)
}

/// Opens `path` as a database at schema `version` (see [`open_v2`]).
fn open_at(path: &Path, version: usize) -> Store {
    let conn = Connection::open(path).expect("raw open");
    conn.pragma_update(None, "foreign_keys", true)
        .expect("foreign keys");
    conn.execute_batch(
        "CREATE TABLE schema_migrations (
             version     INTEGER PRIMARY KEY NOT NULL,
             applied_at  TEXT NOT NULL
         );",
    )
    .expect("migrations table");
    for (index, sql) in migrations::MIGRATIONS[..version].iter().enumerate() {
        conn.execute_batch(sql).expect("old schema");
        conn.execute(
            "INSERT INTO schema_migrations (version, applied_at) VALUES (?1, 'x')",
            params![i64::try_from(index).expect("small") + 1],
        )
        .expect("version row");
    }
    let store = Store { conn };
    assert_eq!(
        store.schema_version().expect("version"),
        i64::try_from(version).expect("small")
    );
    store
}

fn foreign_key_violations(store: &Store) -> bool {
    store
        .conn
        .prepare("PRAGMA foreign_key_check")
        .expect("prepare")
        .exists([])
        .expect("check")
}

#[test]
fn v2_database_is_upgraded_to_v3_without_losing_data() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("db.sqlite");
    let group = ConnectionGroup {
        id: GroupId::new(),
        name: "Lab".into(),
    };
    let ssh = ssh_profile("Kept SSH");
    let mut rdp = rdp_profile("Kept RDP");
    rdp.group_id = Some(group.id);
    rdp.has_saved_secret = true;
    rdp.last_connected_at = Some(OffsetDateTime::UNIX_EPOCH + time::Duration::hours(3));
    let workspace = SavedWorkspace::new("Morning", [rdp.id, ssh.id]);
    let hosts = [
        KnownHost {
            protocol: Protocol::Ssh,
            host: "ssh.example.test".into(),
            port: 2222,
            key_type: "ssh-ed25519".into(),
            fingerprint: "SHA256:aaaa".into(),
            added_at: OffsetDateTime::UNIX_EPOCH,
        },
        KnownHost {
            protocol: Protocol::Rdp,
            host: "192.0.2.5".into(),
            port: 3389,
            key_type: "x509".into(),
            fingerprint: "SHA256:bbbb".into(),
            added_at: OffsetDateTime::UNIX_EPOCH,
        },
    ];
    {
        let mut store = open_v2(&path);
        store.upsert_group(&group).expect("group");
        store.upsert_profile(&ssh).expect("ssh");
        store.upsert_profile(&rdp).expect("rdp");
        store.upsert_workspace(&workspace).expect("workspace");
        for host in &hosts {
            store.upsert_known_host(host).expect("known host");
        }
        // Schema 2 refuses FTP rows: this is why migration 3 exists.
        assert!(store.upsert_profile(&ftp_profile("Too early")).is_err());
    }

    let mut store = Store::open(&path).expect("upgrade");
    assert_eq!(store.schema_version().expect("version"), CURRENT_SCHEMA_VERSION);
    assert!(!foreign_key_violations(&store));
    let foreign_keys: bool = store
        .conn
        .pragma_query_value(None, "foreign_keys", |row| row.get(0))
        .expect("pragma");
    assert!(foreign_keys, "foreign keys are switched back on");

    let mut expected = vec![ssh.clone(), rdp.clone()];
    expected.sort_by(|a, b| a.name.cmp(&b.name));
    let mut profiles = store.list_profiles().expect("list");
    profiles.sort_by(|a, b| a.name.cmp(&b.name));
    assert_eq!(profiles, expected, "profiles, tags and groups are kept");
    assert_eq!(store.list_groups().expect("groups"), vec![group.clone()]);
    assert_eq!(
        store.list_workspaces().expect("workspaces"),
        vec![workspace.clone()]
    );
    let mut known = store.list_known_hosts().expect("known hosts");
    known.sort_by_key(|h| h.port);
    assert_eq!(known, hosts.to_vec());

    // FTP rows and FTPS certificates are accepted after the upgrade.
    let ftp = ftp_profile("FTP");
    store.upsert_profile(&ftp).expect("ftp profile");
    assert_eq!(store.get_profile(ftp.id).expect("get"), Some(ftp.clone()));
    let certificate = KnownHost {
        protocol: Protocol::Ftp,
        host: "files.example.test".into(),
        port: 21,
        key_type: "x509".into(),
        fingerprint: "SHA256:cccc".into(),
        added_at: OffsetDateTime::UNIX_EPOCH,
    };
    store.upsert_known_host(&certificate).expect("ftp certificate");
    assert_eq!(
        store
            .known_hosts_for(Protocol::Ftp, "files.example.test", 21)
            .expect("lookup"),
        vec![certificate]
    );

    // The rebuilt table is still the parent of tags and workspace entries:
    // deleting a profile cascades as before.
    store.delete_profile(ssh.id).expect("delete");
    let tags: i64 = store
        .conn
        .query_row(
            "SELECT COUNT(*) FROM profile_tags WHERE profile_id = ?1",
            params![ssh.id.to_string()],
            |row| row.get(0),
        )
        .expect("count");
    assert_eq!(tags, 0);
    let workspaces = store.list_workspaces().expect("workspaces");
    assert_eq!(workspaces.len(), 1);
    assert_eq!(workspaces[0].profiles, vec![rdp.id]);

    // The CHECK constraints still refuse unknown protocols, and the group
    // index was recreated.
    assert!(
        store
            .conn
            .execute(
                "UPDATE connection_profiles SET protocol = 'vnc' WHERE id = ?1",
                params![rdp.id.to_string()],
            )
            .is_err()
    );
    assert!(
        store
            .conn
            .execute(
                "INSERT INTO known_hosts VALUES ('vnc', 'h.example.test', 1, 'x', 'y', 'z')",
                [],
            )
            .is_err()
    );
    let index: Option<String> = store
        .conn
        .query_row(
            "SELECT name FROM sqlite_master WHERE type = 'index' AND name = 'connection_profiles_group'",
            [],
            |row| row.get(0),
        )
        .optional()
        .expect("index lookup");
    assert!(index.is_some());
}

#[test]
fn an_orphan_written_before_the_upgrade_does_not_block_it() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("db.sqlite");
    let ssh = ssh_profile("Kept");
    {
        let mut store = open_v2(&path);
        store.upsert_profile(&ssh).expect("ssh");
        // A tag left behind by a tool that wrote with foreign keys off.
        store
            .conn
            .pragma_update(None, "foreign_keys", false)
            .expect("foreign keys off");
        store
            .conn
            .execute(
                "INSERT INTO profile_tags VALUES ('7d0f5b8e-2a52-4a8e-9a4c-0d3f8e1c2b11', 'orphan')",
                [],
            )
            .expect("orphan");
    }
    let mut store = Store::open(&path).expect("upgrade");
    assert_eq!(store.schema_version().expect("version"), CURRENT_SCHEMA_VERSION);
    assert_eq!(store.get_profile(ssh.id).expect("get"), Some(ssh));
    store.upsert_profile(&ftp_profile("FTP")).expect("ftp");
}

#[test]
fn a_failed_upgrade_leaves_the_v2_database_unchanged() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("db.sqlite");
    let ssh = ssh_profile("Kept");
    {
        let mut store = open_v2(&path);
        store.upsert_profile(&ssh).expect("ssh");
        // Makes migration 3 fail halfway, after it has started rebuilding.
        store
            .conn
            .execute_batch("CREATE TABLE known_hosts_v3 (x)")
            .expect("blocking table");
    }
    assert!(Store::open(&path).is_err());
    // Rolled back: still schema 2, the profile is there, FTP still refused.
    let mut store = Store {
        conn: Connection::open(&path).expect("raw open"),
    };
    assert_eq!(store.schema_version().expect("version"), 2);
    assert_eq!(store.get_profile(ssh.id).expect("get"), Some(ssh));
    assert!(store.upsert_profile(&ftp_profile("FTP")).is_err());
}

#[test]
fn ftp_profiles_round_trip() {
    let mut store = Store::open_in_memory().expect("open");
    let profile = ftp_profile("FTP");
    store.upsert_profile(&profile).expect("insert");
    assert_eq!(store.list_profiles().expect("list"), vec![profile.clone()]);
    let (protocol, json): (String, String) = store
        .conn
        .query_row(
            "SELECT protocol, options_json FROM connection_profiles WHERE id = ?1",
            params![profile.id.to_string()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .expect("row");
    assert_eq!(protocol, "ftp");
    assert_eq!(
        json,
        r#"{"protocol":"ftp","security":"plain","connect_timeout_secs":20,"start_dir":"/pub"}"#
    );
}

#[test]
fn ftp_fixture_rows_are_validated_when_loaded() {
    let store = Store::open_in_memory().expect("open");
    store
        .conn
        .execute_batch(
            r#"INSERT INTO connection_profiles VALUES (
                '0b8e9f3a-6a51-4f7e-8a0c-3f1d2e4b5c61', 'Files', 'ftp', 'files.example.test', 21,
                'anonymous', NULL, 1, '{"protocol":"ftp"}',
                0, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z', NULL);
               INSERT INTO connection_profiles VALUES (
                '1c9f0a4b-7b62-4a8f-9b1d-4a2e3f5c6d72', 'Relative', 'ftp', 'files.example.test', 21,
                'anonymous', NULL, 1, '{"protocol":"ftp","start_dir":"pub"}',
                0, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z', NULL);
               INSERT INTO connection_profiles VALUES (
                '2d0a1b5c-8c73-4b9a-8c2e-5b3f4a6d7e83', 'No user', 'ftp', 'files.example.test', 21,
                '', NULL, 1, '{"protocol":"ftp"}',
                0, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z', NULL);
               INSERT INTO connection_profiles VALUES (
                '3e1b2c6d-9d84-4cab-9d3f-6c4a5b7e8f94', 'Mismatch', 'ftp', 'files.example.test', 21,
                'anonymous', NULL, 1,
                '{"protocol":"ssh","auth":{"method":"password"},"connect_timeout_secs":10,"keepalive_interval_secs":0,"term":"xterm","scrollback_lines":500}',
                0, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z', NULL);"#,
        )
        .expect("fixture");
    let profiles = store.list_profiles().expect("list");
    assert_eq!(profiles.len(), 1);
    assert_eq!(profiles[0].name, "Files");
    assert_eq!(profiles[0].options, ConnectionOptions::Ftp(FtpOptions::default()));
}

fn local_profile(name: &str, shell: LocalShell) -> ConnectionProfile {
    let mut draft = ProfileDraft::new(Protocol::Local);
    draft.name = name.into();
    draft.tags = vec!["local".into()];
    draft.options = ConnectionOptions::Local(LocalTerminalOptions {
        shell,
        working_dir: Some("/tmp".into()),
        scrollback_lines: 2000,
    });
    draft.into_new_profile(OffsetDateTime::UNIX_EPOCH).expect("valid")
}

#[test]
fn v3_database_is_upgraded_to_v4_without_losing_data() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("db.sqlite");
    let group = ConnectionGroup {
        id: GroupId::new(),
        name: "Lab".into(),
    };
    let ssh = ssh_profile("Kept SSH");
    let mut ftp = ftp_profile("Kept FTP");
    ftp.group_id = Some(group.id);
    ftp.has_saved_secret = true;
    ftp.last_connected_at = Some(OffsetDateTime::UNIX_EPOCH + time::Duration::hours(3));
    let workspace = SavedWorkspace::new("Morning", [ftp.id, ssh.id]);
    let host = KnownHost {
        protocol: Protocol::Ftp,
        host: "files.example.test".into(),
        port: 21,
        key_type: "x509".into(),
        fingerprint: "SHA256:cccc".into(),
        added_at: OffsetDateTime::UNIX_EPOCH,
    };
    let local = local_profile("Shell", LocalShell::Default);
    {
        let mut store = open_at(&path, 3);
        store.upsert_group(&group).expect("group");
        store.upsert_profile(&ssh).expect("ssh");
        store.upsert_profile(&ftp).expect("ftp");
        store.upsert_workspace(&workspace).expect("workspace");
        store.upsert_known_host(&host).expect("known host");
        // Schema 3 refuses local rows: this is why migration 4 exists.
        assert!(store.upsert_profile(&local).is_err());
    }

    let mut store = Store::open(&path).expect("upgrade");
    assert_eq!(store.schema_version().expect("version"), CURRENT_SCHEMA_VERSION);
    assert!(!foreign_key_violations(&store));

    let mut expected = vec![ssh.clone(), ftp.clone()];
    expected.sort_by(|a, b| a.name.cmp(&b.name));
    let mut profiles = store.list_profiles().expect("list");
    profiles.sort_by(|a, b| a.name.cmp(&b.name));
    assert_eq!(
        profiles, expected,
        "profiles, tags, groups and secret flags are kept"
    );
    assert_eq!(store.list_groups().expect("groups"), vec![group]);
    assert_eq!(store.list_workspaces().expect("workspaces"), vec![workspace]);
    assert_eq!(store.list_known_hosts().expect("known hosts"), vec![host]);

    // Local profiles are accepted after the upgrade, and can join a
    // workspace.
    store.upsert_profile(&local).expect("local profile");
    assert_eq!(store.get_profile(local.id).expect("get"), Some(local.clone()));
    store
        .upsert_workspace(&SavedWorkspace::new("Shells", [local.id]))
        .expect("workspace with a local terminal");

    // Deleting a profile still cascades to its tags and workspace entries.
    store.delete_profile(ssh.id).expect("delete");
    let tags: i64 = store
        .conn
        .query_row(
            "SELECT COUNT(*) FROM profile_tags WHERE profile_id = ?1",
            params![ssh.id.to_string()],
            |row| row.get(0),
        )
        .expect("count");
    assert_eq!(tags, 0);

    // Port 0 is only for local rows; unknown protocols are still refused.
    for sql in [
        "UPDATE connection_profiles SET port = 0 WHERE protocol = 'ftp'",
        "UPDATE connection_profiles SET protocol = 'vnc' WHERE protocol = 'ftp'",
        "UPDATE connection_profiles SET port = 70000 WHERE protocol = 'local'",
        "UPDATE connection_profiles SET port = -1 WHERE protocol = 'local'",
    ] {
        assert!(store.conn.execute(sql, []).is_err(), "{sql}");
    }
    assert!(
        store
            .conn
            .execute(
                "INSERT INTO known_hosts VALUES ('local', 'h.example.test', 1, 'x', 'y', 'z')",
                [],
            )
            .is_err(),
        "known hosts need no local rows"
    );
    let index: Option<String> = store
        .conn
        .query_row(
            "SELECT name FROM sqlite_master WHERE type = 'index' AND name = 'connection_profiles_group'",
            [],
            |row| row.get(0),
        )
        .optional()
        .expect("index lookup");
    assert!(index.is_some());
}

#[test]
fn local_profiles_round_trip() {
    let mut store = Store::open_in_memory().expect("open");
    for shell in [
        LocalShell::Default,
        LocalShell::Program {
            program: "/bin/bash".into(),
            args: vec!["-l".into()],
        },
        LocalShell::Wsl {
            distribution: "Ubuntu".into(),
        },
    ] {
        let profile = local_profile("Shell", shell);
        store.upsert_profile(&profile).expect("insert");
        assert_eq!(store.get_profile(profile.id).expect("get"), Some(profile));
    }
}

#[test]
fn invalid_local_rows_are_skipped_when_loaded() {
    let store = Store::open_in_memory().expect("open");
    // A local row with a host, and one whose program carries a NUL.
    for (id, host, options) in [
        (
            "4b7c6c1e-8d1f-4a5e-9f55-1a2b3c4d5e01",
            "h.example.test",
            r#"{"protocol":"local","shell":{"kind":"default"},"scrollback_lines":10}"#,
        ),
        (
            "4b7c6c1e-8d1f-4a5e-9f55-1a2b3c4d5e02",
            "",
            r#"{"protocol":"local","shell":{"kind":"program","program":"sh\u0000","args":[]},"scrollback_lines":10}"#,
        ),
    ] {
        store
            .conn
            .execute(
                "INSERT INTO connection_profiles (id, name, protocol, host, port, username, group_id,
                     options_version, options_json, has_saved_secret, created_at, updated_at)
                 VALUES (?1, 'Bad', 'local', ?2, 0, '', NULL, 1, ?3, 0,
                     '1970-01-01T00:00:00Z', '1970-01-01T00:00:00Z')",
                params![id, host, options],
            )
            .expect("raw insert");
    }
    assert!(store.list_profiles().expect("list").is_empty());
}
