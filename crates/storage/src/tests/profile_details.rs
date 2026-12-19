use domain::{ProfileBatchEdit, ProfileColor, ProfileDetails, ValidationError};

use super::*;

fn annotations() -> ProfileDetails {
    ProfileDetails {
        favorite: true,
        color: Some(ProfileColor::Purple),
        notes: "Local reminder".into(),
    }
}

#[test]
fn v4_upgrade_keeps_profiles_and_annotations_are_local_to_each_id() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("db.sqlite");
    let profile = rdp_profile("One");
    let workspace = SavedWorkspace::new("Kept", [profile.id]);
    {
        let mut old = open_at(&path, 4);
        old.upsert_profile(&profile).expect("profile");
        old.upsert_workspace(&workspace).expect("workspace");
    }
    let mut store = Store::open(&path).expect("upgrade");
    assert_eq!(store.schema_version().expect("version"), CURRENT_SCHEMA_VERSION);
    assert_eq!(
        store.get_profile(profile.id).expect("kept"),
        Some(profile.clone())
    );
    assert_eq!(store.list_workspaces().expect("workspace"), vec![workspace]);
    assert!(store.list_profile_details().expect("defaults").is_empty());
    store
        .upsert_profile_with_details(&profile, Some(&annotations()))
        .expect("annotate");
    drop(store);

    let mut store = Store::open(&path).expect("reopen");
    assert_eq!(
        store.list_profile_details().expect("details")[&profile.id],
        annotations()
    );
    let group = ConnectionGroup {
        id: GroupId::new(),
        name: "Group".into(),
    };
    store.upsert_group(&group).expect("group");
    let mut moved = profile.clone();
    moved.group_id = Some(group.id);
    store.upsert_profile(&moved).expect("move");
    store.delete_group(group.id).expect("ungroup");
    assert_eq!(
        store.list_profile_details().expect("details")[&profile.id],
        annotations()
    );
    store.delete_profile(profile.id).expect("delete");
    assert!(store.list_profile_details().expect("details").is_empty());
    assert!(!foreign_key_violations(&store));
}

#[test]
fn invalid_or_corrupt_notes_cannot_partially_replace_profile_data() {
    let mut store = Store::open_in_memory().expect("store");
    let profile = ssh_profile("Original");
    let mut changed = profile.clone();
    changed.name = "Changed".into();
    store
        .upsert_profile_with_details(&profile, Some(&annotations()))
        .expect("save");
    let invalid = ProfileDetails {
        notes: "x".repeat(domain::MAX_PROFILE_NOTES_CHARS + 1),
        ..Default::default()
    };
    assert!(matches!(
        store.upsert_profile_with_details(&changed, Some(&invalid)),
        Err(StorageError::Invalid(ValidationError::InvalidNotes))
    ));
    assert_eq!(
        store.get_profile(profile.id).expect("kept"),
        Some(profile.clone())
    );
    assert_eq!(
        store.list_profile_details().expect("details")[&profile.id],
        annotations()
    );
    store
        .conn
        .execute("UPDATE profile_details SET notes = ?1", ["invalid\nline"])
        .expect("simulate corruption");
    assert!(store.list_profile_details().expect("skipped").is_empty());
    let edit = ProfileBatchEdit {
        favorite: Some(false),
        ..Default::default()
    };
    assert!(matches!(
        store.edit_profiles(&[profile.id], &edit),
        Err(StorageError::InvalidDetails)
    ));
}

#[test]
fn batch_edit_preserves_unselected_fields_and_reapplying_is_a_no_op() {
    let mut store = Store::open_in_memory().expect("store");
    let mut first = rdp_profile("One");
    first.has_saved_secret = true;
    first.last_connected_at = Some(OffsetDateTime::UNIX_EPOCH);
    let second = rdp_profile("Two");
    let ids = [first.id, second.id];
    store
        .upsert_profile_with_details(&first, Some(&annotations()))
        .expect("first");
    store.upsert_profile(&second).expect("second");
    let group = ConnectionGroup {
        id: GroupId::new(),
        name: "Group".into(),
    };
    store.upsert_group(&group).expect("group");
    let edit = ProfileBatchEdit {
        tags: Some(vec!["work".into()]),
        group_id: Some(Some(group.id)),
        favorite: Some(true),
        color: Some(Some(ProfileColor::Green)),
        rdp_size: Some((1920, 1080)),
    };
    store.edit_profiles(&ids, &edit).expect("edit");
    let profiles = store.list_profiles().expect("profiles");
    let details = store.list_profile_details().expect("details");
    for (saved, mut expected) in profiles.iter().zip([first, second]) {
        expected.group_id = Some(group.id);
        expected.tags = vec!["work".into()];
        expected.updated_at = saved.updated_at;
        if let ConnectionOptions::Rdp(options) = &mut expected.options {
            options.width = 1920;
            options.height = 1080;
        }
        assert_eq!(*saved, expected);
        assert!(details[&saved.id].favorite);
        assert_eq!(details[&saved.id].color, Some(ProfileColor::Green));
    }
    assert_eq!(details[&ids[0]].notes, annotations().notes);
    assert!(details[&ids[1]].notes.is_empty());
    store.edit_profiles(&ids, &edit).expect("reapply");
    assert_eq!(store.list_profiles().expect("unchanged"), profiles);
    let clear = ProfileBatchEdit {
        tags: Some(Vec::new()),
        group_id: Some(None),
        color: Some(None),
        favorite: Some(false),
        ..Default::default()
    };
    store.edit_profiles(&ids, &clear).expect("clear");
    assert!(
        store
            .list_profiles()
            .expect("profiles")
            .iter()
            .all(|p| p.tags.is_empty() && p.group_id.is_none())
    );
    let details = store.list_profile_details().expect("details");
    assert_eq!(details.len(), 1);
    assert_eq!(details[&ids[0]].notes, annotations().notes);
}

#[test]
fn invalid_selection_or_write_failure_rolls_back_the_entire_batch() {
    let mut store = Store::open_in_memory().expect("store");
    let rdp = rdp_profile("One");
    let ssh = ssh_profile("Two");
    let ids = [rdp.id, ssh.id];
    store.upsert_profile(&rdp).expect("rdp");
    store.upsert_profile(&ssh).expect("ssh");
    let edit = ProfileBatchEdit {
        favorite: Some(true),
        tags: Some(vec!["work".into()]),
        ..Default::default()
    };
    let incompatible = ProfileBatchEdit {
        rdp_size: Some((1920, 1080)),
        ..edit.clone()
    };
    assert!(matches!(
        store.edit_profiles(&ids, &incompatible),
        Err(StorageError::Invalid(ValidationError::NonRdpSelection))
    ));
    let invalid = ProfileBatchEdit {
        rdp_size: Some((0, 0)),
        ..edit.clone()
    };
    assert!(matches!(
        store.edit_profiles(&[rdp.id], &invalid),
        Err(StorageError::Invalid(ValidationError::InvalidResolution))
    ));
    assert!(matches!(
        store.edit_profiles(&[rdp.id, rdp.id], &edit),
        Err(StorageError::Invalid(ValidationError::InvalidProfileSelection))
    ));
    let missing_group = ProfileBatchEdit {
        group_id: Some(Some(GroupId::new())),
        ..edit.clone()
    };
    assert!(matches!(
        store.edit_profiles(&ids, &missing_group),
        Err(StorageError::NotFound)
    ));
    store
        .conn
        .execute_batch(
            "CREATE TRIGGER reject_second BEFORE INSERT ON profile_details
         WHEN (SELECT count(*) FROM profile_details) = 1
         BEGIN SELECT RAISE(ABORT, 'simulated failure'); END;",
        )
        .expect("trigger");
    assert!(matches!(
        store.edit_profiles(&ids, &edit),
        Err(StorageError::Sqlite(_))
    ));
    assert_eq!(
        store.list_profiles().expect("unchanged"),
        vec![rdp.clone(), ssh.clone()]
    );
    assert!(store.list_profile_details().expect("unchanged").is_empty());
    store.delete_profile(ssh.id).expect("delete");
    assert!(matches!(
        store.edit_profiles(&ids, &edit),
        Err(StorageError::NotFound)
    ));
    assert_eq!(store.list_profiles().expect("unchanged"), vec![rdp]);
    assert!(store.list_profile_details().expect("unchanged").is_empty());
}
