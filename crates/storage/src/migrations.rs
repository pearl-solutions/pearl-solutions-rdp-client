//! Versioned schema migrations and decoding of versioned option blobs.

use domain::ConnectionOptions;
use rusqlite::{Connection, OptionalExtension, params};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

use crate::{Result, StorageError};

/// Schema version written by this build.
pub const CURRENT_SCHEMA_VERSION: i64 = 5;

/// Ordered migrations; index `i` upgrades the schema to version `i + 1`.
///
/// They run with foreign keys off (see [`migrate`]), so a migration that
/// rebuilds a table follows SQLite's procedure: create the new table, copy
/// the rows, drop the old table, rename the new one, recreate its indexes.
/// Never rename the old table first: references to it would follow it.
pub(crate) const MIGRATIONS: &[&str] = &[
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
    // Version 3: FTP profiles and FTPS certificates (ADR 0022). SQLite cannot
    // alter a CHECK constraint, so both tables are rebuilt with the same
    // columns in the same order. Tags and workspace entries reference
    // `connection_profiles` by name and are kept as they are.
    r"
    CREATE TABLE connection_profiles_v3 (
        id                 TEXT PRIMARY KEY NOT NULL,
        name               TEXT NOT NULL,
        protocol           TEXT NOT NULL CHECK (protocol IN ('ssh', 'rdp', 'ftp')),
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

    INSERT INTO connection_profiles_v3 (
        id, name, protocol, host, port, username, group_id, options_version,
        options_json, has_saved_secret, created_at, updated_at, last_connected_at
    )
    SELECT
        id, name, protocol, host, port, username, group_id, options_version,
        options_json, has_saved_secret, created_at, updated_at, last_connected_at
    FROM connection_profiles;

    DROP TABLE connection_profiles;
    ALTER TABLE connection_profiles_v3 RENAME TO connection_profiles;
    CREATE INDEX connection_profiles_group ON connection_profiles(group_id);

    CREATE TABLE known_hosts_v3 (
        protocol     TEXT NOT NULL CHECK (protocol IN ('ssh', 'rdp', 'ftp')),
        host         TEXT NOT NULL,
        port         INTEGER NOT NULL CHECK (port BETWEEN 1 AND 65535),
        key_type     TEXT NOT NULL,
        fingerprint  TEXT NOT NULL,
        added_at     TEXT NOT NULL,
        PRIMARY KEY (protocol, host, port, key_type)
    );

    INSERT INTO known_hosts_v3 (protocol, host, port, key_type, fingerprint, added_at)
    SELECT protocol, host, port, key_type, fingerprint, added_at FROM known_hosts;

    DROP TABLE known_hosts;
    ALTER TABLE known_hosts_v3 RENAME TO known_hosts;
    ",
    // Version 4: local terminal profiles (ADR 0025), which have no host and
    // port 0. Same rebuild as version 3; `known_hosts` is unchanged (a local
    // terminal has no server identity).
    r"
    CREATE TABLE connection_profiles_v4 (
        id                 TEXT PRIMARY KEY NOT NULL,
        name               TEXT NOT NULL,
        protocol           TEXT NOT NULL CHECK (protocol IN ('ssh', 'rdp', 'ftp', 'local')),
        host               TEXT NOT NULL,
        port               INTEGER NOT NULL
                           CHECK (port BETWEEN 1 AND 65535 OR (protocol = 'local' AND port = 0)),
        username           TEXT NOT NULL,
        group_id           TEXT REFERENCES connection_groups(id) ON DELETE SET NULL,
        options_version    INTEGER NOT NULL,
        options_json       TEXT NOT NULL,
        has_saved_secret   INTEGER NOT NULL DEFAULT 0 CHECK (has_saved_secret IN (0, 1)),
        created_at         TEXT NOT NULL,
        updated_at         TEXT NOT NULL,
        last_connected_at  TEXT
    );

    INSERT INTO connection_profiles_v4 (
        id, name, protocol, host, port, username, group_id, options_version,
        options_json, has_saved_secret, created_at, updated_at, last_connected_at
    )
    SELECT
        id, name, protocol, host, port, username, group_id, options_version,
        options_json, has_saved_secret, created_at, updated_at, last_connected_at
    FROM connection_profiles;

    DROP TABLE connection_profiles;
    ALTER TABLE connection_profiles_v4 RENAME TO connection_profiles;
    CREATE INDEX connection_profiles_group ON connection_profiles(group_id);
    ",
    // Version 5: profile annotations stay local (ADR 0027). Missing rows
    // mean no details, including for all profiles created before this migration.
    r"
    CREATE TABLE profile_details (
        profile_id TEXT PRIMARY KEY NOT NULL REFERENCES connection_profiles(id) ON DELETE CASCADE,
        favorite   INTEGER NOT NULL CHECK (favorite IN (0, 1)),
        color      TEXT CHECK (color IN ('red', 'orange', 'green', 'blue', 'purple')),
        notes      TEXT NOT NULL CHECK (length(notes) <= 512)
    );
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

/// Applies the pending migrations in one transaction.
///
/// Foreign keys are switched off around the transaction (the pragma is a
/// no-op inside one): with them on, dropping a rebuilt parent table would
/// cascade and delete every tag and workspace entry. `PRAGMA
/// foreign_key_check` must find no more broken references after the
/// migrations than before them, so dangling rows written earlier with
/// foreign keys off do not block the upgrade. The previous foreign-key
/// setting is restored on every path.
pub(crate) fn migrate(conn: &mut Connection) -> Result<()> {
    let found = current_version(conn)?;
    if found > CURRENT_SCHEMA_VERSION {
        return Err(StorageError::NewerSchema {
            found,
            supported: CURRENT_SCHEMA_VERSION,
        });
    }
    if found == CURRENT_SCHEMA_VERSION {
        return Ok(());
    }
    let foreign_keys: bool = conn.pragma_query_value(None, "foreign_keys", |row| row.get(0))?;
    conn.pragma_update(None, "foreign_keys", false)?;
    let applied = apply_migrations(conn, found);
    let restored = conn.pragma_update(None, "foreign_keys", foreign_keys);
    applied?;
    restored?;
    Ok(())
}

fn apply_migrations(conn: &mut Connection, found: i64) -> Result<()> {
    let tx = conn.transaction()?;
    let broken_before = broken_references(&tx)?;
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
    if broken_references(&tx)? > broken_before {
        // Dropping `tx` rolls the whole upgrade back.
        return Err(StorageError::BrokenReferences);
    }
    tx.commit()?;
    Ok(())
}

fn broken_references(conn: &Connection) -> Result<i64> {
    Ok(
        conn.query_row("SELECT COUNT(*) FROM pragma_foreign_key_check", [], |row| {
            row.get(0)
        })?,
    )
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
