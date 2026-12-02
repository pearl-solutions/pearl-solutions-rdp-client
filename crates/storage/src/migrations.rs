//! Versioned schema migrations and decoding of versioned option blobs.

use domain::ConnectionOptions;
use rusqlite::{Connection, OptionalExtension, params};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

use crate::{Result, StorageError};

/// Schema version written by this build.
pub const CURRENT_SCHEMA_VERSION: i64 = 2;

/// Ordered migrations; index `i` upgrades the schema to version `i + 1`.
const MIGRATIONS: &[&str] = &[
    // Version 1: initial schema.
    r"
    CREATE TABLE connection_groups (
        id          TEXT PRIMARY KEY NOT NULL,
        name        TEXT NOT NULL,
        created_at  TEXT NOT NULL
    );

    CREATE TABLE connection_profiles (
        id                 TEXT PRIMARY KEY NOT NULL,
        name               TEXT NOT NULL,
        protocol           TEXT NOT NULL CHECK (protocol IN ('ssh', 'rdp')),
        host               TEXT NOT NULL,
        port               INTEGER NOT NULL CHECK (port BETWEEN 1 AND 65535),
        username           TEXT NOT NULL,
        group_id           TEXT REFERENCES connection_groups(id) ON DELETE SET NULL,
        options_version    INTEGER NOT NULL,
        options_json       TEXT NOT NULL,
        has_saved_secret   INTEGER NOT NULL DEFAULT 0 CHECK (has_saved_secret IN (0, 1)),
        created_at         TEXT NOT NULL,
        updated_at         TEXT NOT NULL,
        last_connected_at  TEXT
    );

    CREATE INDEX connection_profiles_group ON connection_profiles(group_id);

    CREATE TABLE profile_tags (
        profile_id  TEXT NOT NULL REFERENCES connection_profiles(id) ON DELETE CASCADE,
        tag         TEXT NOT NULL,
        PRIMARY KEY (profile_id, tag)
    );

    CREATE TABLE known_hosts (
        protocol     TEXT NOT NULL CHECK (protocol IN ('ssh', 'rdp')),
        host         TEXT NOT NULL,
        port         INTEGER NOT NULL CHECK (port BETWEEN 1 AND 65535),
        key_type     TEXT NOT NULL,
        fingerprint  TEXT NOT NULL,
        added_at     TEXT NOT NULL,
        PRIMARY KEY (protocol, host, port, key_type)
    );

    CREATE TABLE app_settings (
        key    TEXT PRIMARY KEY NOT NULL,
        value  TEXT NOT NULL
    );
    ",
    // Version 2: saved workspaces (named, ordered lists of profiles). An
    // entry disappears with its profile; `Store::delete_profile` removes
    // workspaces left without entries.
    r"
    CREATE TABLE saved_workspaces (
        id          TEXT PRIMARY KEY NOT NULL,
        name        TEXT NOT NULL,
        created_at  TEXT NOT NULL,
        updated_at  TEXT NOT NULL
    );

    CREATE TABLE saved_workspace_entries (
        workspace_id  TEXT NOT NULL REFERENCES saved_workspaces(id) ON DELETE CASCADE,
        position      INTEGER NOT NULL CHECK (position >= 0),
        profile_id    TEXT NOT NULL REFERENCES connection_profiles(id) ON DELETE CASCADE,
        PRIMARY KEY (workspace_id, position),
        UNIQUE (workspace_id, profile_id)
    );

    CREATE INDEX saved_workspace_entries_profile ON saved_workspace_entries(profile_id);
    ",
];

const _: () = assert!(MIGRATIONS.len() as i64 == CURRENT_SCHEMA_VERSION);

pub(crate) fn current_version(conn: &Connection) -> Result<i64> {
    let exists: Option<String> = conn
        .query_row(
            "SELECT name FROM sqlite_master WHERE type = 'table' AND name = 'schema_migrations'",
            [],
            |row| row.get(0),
        )
        .optional()?;
    if exists.is_none() {
        return Ok(0);
    }
    Ok(conn.query_row(
        "SELECT COALESCE(MAX(version), 0) FROM schema_migrations",
        [],
        |row| row.get(0),
    )?)
}

pub(crate) fn migrate(conn: &mut Connection) -> Result<()> {
    let found = current_version(conn)?;
    if found > CURRENT_SCHEMA_VERSION {
        return Err(StorageError::NewerSchema {
            found,
            supported: CURRENT_SCHEMA_VERSION,
        });
    }
    let tx = conn.transaction()?;
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS schema_migrations (
             version     INTEGER PRIMARY KEY NOT NULL,
             applied_at  TEXT NOT NULL
         );",
    )?;
    let now = OffsetDateTime::now_utc()
        .format(&Rfc3339)
        .unwrap_or_else(|_| "1970-01-01T00:00:00Z".to_owned());
    for (index, sql) in MIGRATIONS.iter().enumerate() {
        let version = i64::try_from(index).unwrap_or(i64::MAX) + 1;
        if version <= found {
            continue;
        }
        tx.execute_batch(sql)?;
        tx.execute(
            "INSERT INTO schema_migrations (version, applied_at) VALUES (?1, ?2)",
            params![version, now],
        )?;
    }
    tx.commit()?;
    Ok(())
}

/// Decodes a stored options blob of a given schema version. Unknown
/// versions and malformed blobs yield `None`.
pub(crate) fn decode_options(version: i64, json: &str) -> Option<ConnectionOptions> {
    const MAX_OPTIONS_BYTES: usize = 64 * 1024;
    if json.len() > MAX_OPTIONS_BYTES {
        return None;
    }
    match version {
        1 => serde_json::from_str(json).ok(),
        _ => None,
    }
}
