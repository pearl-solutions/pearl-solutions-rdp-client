//! SQLite storage for profiles, groups, saved workspaces, known hosts and
//! settings.
//!
//! * The database never contains secrets. A profile only records whether a
//!   secret exists in the OS credential store (`has_saved_secret`).
//! * The schema is versioned (`schema_migrations`). Migrations run in a
//!   transaction with foreign keys off and checked before commit; a
//!   database created by a newer version is refused instead of being
//!   modified. Schema 5 adds local profile details (ADR 0027).
//! * The API is synchronous. Callers must not use it on the UI thread
//!   (the application layer runs it on Tokio's blocking pool).
//! * Rows are validated when loaded; invalid rows are skipped and logged
//!   rather than crashing the application.

mod migrations;
mod profile_details;

use std::path::Path;

use domain::{
    ConnectionGroup, ConnectionOptions, ConnectionProfile, GroupId, MAX_WORKSPACE_ENTRIES, ProfileId,
    Protocol, SavedWorkspace, SavedWorkspaceId,
};
use rusqlite::{Connection, OptionalExtension, params};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;
use tracing::warn;

pub use migrations::CURRENT_SCHEMA_VERSION;

/// Storage errors. Messages never contain profile data.
#[derive(Debug, thiserror::Error)]
pub enum StorageError {
    /// SQLite error.
    #[error("database error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    /// The database was created by a newer version of the application.
    #[error("the database schema version {found} is newer than supported version {supported}")]
    NewerSchema {
        /// Version found in the database.
        found: i64,
        /// Highest version supported by this build.
        supported: i64,
    },
    /// Serialization of typed options failed.
    #[error("could not encode connection options")]
    Encode(#[from] serde_json::Error),
    /// The profile or group does not pass validation.
    #[error("invalid data: {0}")]
    Invalid(#[from] domain::ValidationError),
    /// Corrupt local annotations must not be overwritten by a batch edit.
    #[error("the saved connection details are invalid")]
    InvalidDetails,
    /// Referenced row does not exist.
    #[error("not found")]
    NotFound,
    /// An insert-only batch conflicts with an existing profile.
    #[error("a profile with this identifier already exists")]
    ProfileExists,
    /// A schema upgrade would leave rows referencing missing rows; the
    /// upgrade was rolled back and the database left unchanged.
    #[error("the database contains broken references; the schema upgrade was not applied")]
    BrokenReferences,
}

/// Result alias.
pub type Result<T> = std::result::Result<T, StorageError>;

/// A trusted server identity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KnownHost {
    /// Protocol.
    pub protocol: Protocol,
    /// Host as configured in the profile.
    pub host: String,
    /// Port.
    pub port: u16,
    /// Key algorithm (SSH) or `x509` (RDP and FTPS certificates).
    pub key_type: String,
    /// Fingerprint.
    pub fingerprint: String,
    /// When it was trusted.
    pub added_at: OffsetDateTime,
}

/// SQLite-backed store.
pub struct Store {
    conn: Connection,
}

impl std::fmt::Debug for Store {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Store")
    }
}

fn fmt_time(t: OffsetDateTime) -> String {
    // RFC 3339 formatting only fails for years outside 0..=9999.
    t.format(&Rfc3339)
        .unwrap_or_else(|_| "1970-01-01T00:00:00Z".to_owned())
}

fn parse_time(s: &str) -> Option<OffsetDateTime> {
    OffsetDateTime::parse(s, &Rfc3339).ok()
}

impl Store {
    /// Opens (or creates) a database file and applies migrations.
    pub fn open(path: &Path) -> Result<Self> {
        let conn = Connection::open(path)?;
        Self::init(conn)
    }

    /// Opens a private in-memory database (tests).
    pub fn open_in_memory() -> Result<Self> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(mut conn: Connection) -> Result<Self> {
        conn.pragma_update(None, "foreign_keys", true)?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        // WAL is not available for in-memory databases; ignore that case.
        let _ = conn.pragma_update(None, "journal_mode", "WAL");
        migrations::migrate(&mut conn)?;
        Ok(Self { conn })
    }

    /// Current schema version.
    pub fn schema_version(&self) -> Result<i64> {
        migrations::current_version(&self.conn)
    }

    // ----- groups -----------------------------------------------------

    /// All groups, sorted by name.
    pub fn list_groups(&self) -> Result<Vec<ConnectionGroup>> {
        let mut stmt = self
            .conn
            .prepare("SELECT id, name FROM connection_groups ORDER BY name COLLATE NOCASE")?;
        let rows = stmt.query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))?;
        let mut groups = Vec::new();
        for row in rows {
            let (id, name) = row?;
            match id.parse::<GroupId>() {
                Ok(id) => {
                    let group = ConnectionGroup { id, name };
                    if group.validate().is_ok() {
                        groups.push(group);
                    } else {
                        warn!("skipping invalid group row");
                    }
                }
                Err(_) => warn!("skipping group row with invalid id"),
            }
        }
        Ok(groups)
    }

    /// Inserts or renames a group.
    pub fn upsert_group(&self, group: &ConnectionGroup) -> Result<()> {
        group.validate()?;
        self.conn.execute(
            "INSERT INTO connection_groups (id, name, created_at) VALUES (?1, ?2, ?3)
             ON CONFLICT(id) DO UPDATE SET name = excluded.name",
            params![
                group.id.to_string(),
                group.name.trim(),
                fmt_time(OffsetDateTime::now_utc())
            ],
        )?;
        Ok(())
    }

    /// Deletes a group; its profiles become ungrouped.
    pub fn delete_group(&self, id: GroupId) -> Result<()> {
        self.conn.execute(
            "DELETE FROM connection_groups WHERE id = ?1",
            params![id.to_string()],
        )?;
        Ok(())
    }

    // ----- profiles ---------------------------------------------------

    /// All valid profiles, sorted by name.
    pub fn list_profiles(&self) -> Result<Vec<ConnectionProfile>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, name, protocol, host, port, username, group_id, options_version,
                    options_json, has_saved_secret, created_at, updated_at, last_connected_at
             FROM connection_profiles ORDER BY name COLLATE NOCASE",
        )?;
        let rows = stmt.query_map([], row_to_raw)?;
        let mut profiles = Vec::new();
        for row in rows {
            let raw = row?;
            match Self::raw_to_profile(&self.conn, raw) {
                Some(profile) => profiles.push(profile),
                None => warn!("skipping invalid profile row"),
            }
        }
        Ok(profiles)
    }

    /// Number of stored profiles, including the invalid ones that
    /// [`Store::list_profiles`] leaves out.
    pub fn count_profiles(&self) -> Result<usize> {
        let count: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM connection_profiles", [], |row| row.get(0))?;
        Ok(usize::try_from(count).unwrap_or(0))
    }

    /// One profile.
    pub fn get_profile(&self, id: ProfileId) -> Result<Option<ConnectionProfile>> {
        Self::read_profile(&self.conn, id)
    }

    fn read_profile(conn: &Connection, id: ProfileId) -> Result<Option<ConnectionProfile>> {
        let raw = conn
            .query_row(
                "SELECT id, name, protocol, host, port, username, group_id, options_version,
                        options_json, has_saved_secret, created_at, updated_at, last_connected_at
                 FROM connection_profiles WHERE id = ?1",
                params![id.to_string()],
                row_to_raw,
            )
            .optional()?;
        Ok(raw.and_then(|raw| Self::raw_to_profile(conn, raw)))
    }

    fn tags_of(conn: &Connection, id: &str) -> Result<Vec<String>> {
        let mut stmt = conn.prepare("SELECT tag FROM profile_tags WHERE profile_id = ?1 ORDER BY tag")?;
        let tags = stmt
            .query_map(params![id], |row| row.get::<_, String>(0))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(tags)
    }

    fn raw_to_profile(conn: &Connection, raw: RawProfile) -> Option<ConnectionProfile> {
        let id: ProfileId = raw.id.parse().ok()?;
        let protocol = Protocol::parse(&raw.protocol)?;
        let options = migrations::decode_options(raw.options_version, &raw.options_json)?;
        if options.protocol() != protocol {
            return None;
        }
        let group_id = match raw.group_id {
            Some(g) => Some(g.parse::<GroupId>().ok()?),
            None => None,
        };
        let tags = Self::tags_of(conn, &raw.id).ok()?;
        let profile = ConnectionProfile {
            id,
            name: raw.name,
            host: raw.host,
            port: u16::try_from(raw.port).ok()?,
            username: raw.username,
            group_id,
            tags,
            options,
            has_saved_secret: raw.has_saved_secret,
            created_at: parse_time(&raw.created_at)?,
            updated_at: parse_time(&raw.updated_at)?,
            last_connected_at: raw.last_connected_at.as_deref().and_then(parse_time),
        };
        profile.validate().ok()?;
        Some(profile)
    }

    /// Inserts or updates a profile (validated first).
    pub fn upsert_profile(&mut self, profile: &ConnectionProfile) -> Result<()> {
        self.upsert_profile_with_details(profile, None)
    }

    fn write_profile(tx: &rusqlite::Transaction<'_>, profile: &ConnectionProfile) -> Result<()> {
        profile.validate()?;
        let options_json = serde_json::to_string(&profile.options)?;
        let id = profile.id.to_string();
        tx.execute(
            "INSERT INTO connection_profiles (id, name, protocol, host, port, username, group_id,
                 options_version, options_json, has_saved_secret, created_at, updated_at,
                 last_connected_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)
             ON CONFLICT(id) DO UPDATE SET name = excluded.name, protocol = excluded.protocol,
                 host = excluded.host, port = excluded.port, username = excluded.username,
                 group_id = excluded.group_id, options_version = excluded.options_version,
                 options_json = excluded.options_json,
                 has_saved_secret = excluded.has_saved_secret,
                 updated_at = excluded.updated_at, last_connected_at = excluded.last_connected_at",
            params![
                id,
                profile.name,
                profile.protocol().as_str(),
                profile.host,
                profile.port,
                profile.username,
                profile.group_id.map(|g| g.to_string()),
                ConnectionOptions::SCHEMA_VERSION,
                options_json,
                profile.has_saved_secret,
                fmt_time(profile.created_at),
                fmt_time(profile.updated_at),
                profile.last_connected_at.map(fmt_time),
            ],
        )?;
        tx.execute("DELETE FROM profile_tags WHERE profile_id = ?1", params![id])?;
        for tag in &profile.tags {
            tx.execute(
                "INSERT OR IGNORE INTO profile_tags (profile_id, tag) VALUES (?1, ?2)",
                params![id, tag],
            )?;
        }
        Ok(())
    }

    /// Records whether a secret is stored for the profile.
    pub fn set_has_saved_secret(&self, id: ProfileId, value: bool) -> Result<()> {
        let n = self.conn.execute(
            "UPDATE connection_profiles SET has_saved_secret = ?2 WHERE id = ?1",
            params![id.to_string(), value],
        )?;
        if n == 0 {
            return Err(StorageError::NotFound);
        }
        Ok(())
    }

    /// Records a successful connection.
    pub fn touch_last_connected(&self, id: ProfileId, at: OffsetDateTime) -> Result<()> {
        self.conn.execute(
            "UPDATE connection_profiles SET last_connected_at = ?2 WHERE id = ?1",
            params![id.to_string(), fmt_time(at)],
        )?;
        Ok(())
    }

    /// Inserts a whole batch or none of it. An existing identifier, even
    /// one repeated within the batch, rolls back the transaction.
    pub fn insert_profiles(&mut self, profiles: &[ConnectionProfile]) -> Result<()> {
        let tx = self.conn.transaction()?;
        for profile in profiles {
            let exists: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM connection_profiles WHERE id = ?1)",
                params![profile.id.to_string()],
                |row| row.get(0),
            )?;
            if exists {
                return Err(StorageError::ProfileExists);
            }
            Self::write_profile(&tx, profile)?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Deletes a profile (and its tags). It is removed from saved
    /// workspaces; a workspace left without connections is deleted.
    pub fn delete_profile(&mut self, id: ProfileId) -> Result<()> {
        let tx = self.conn.transaction()?;
        tx.execute(
            "DELETE FROM connection_profiles WHERE id = ?1",
            params![id.to_string()],
        )?;
        tx.execute(
            "DELETE FROM saved_workspaces
             WHERE id NOT IN (SELECT workspace_id FROM saved_workspace_entries)",
            [],
        )?;
        tx.commit()?;
        Ok(())
    }

    // ----- saved workspaces -------------------------------------------

    /// All valid saved workspaces, sorted by name. Entries keep their
    /// order; rows that do not validate are skipped.
    pub fn list_workspaces(&self) -> Result<Vec<SavedWorkspace>> {
        let mut stmt = self
            .conn
            .prepare("SELECT id, name FROM saved_workspaces ORDER BY name COLLATE NOCASE, id")?;
        let rows = stmt
            .query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut entries = self.conn.prepare(
            "SELECT profile_id FROM saved_workspace_entries WHERE workspace_id = ?1
             ORDER BY position LIMIT ?2",
        )?;
        let mut workspaces = Vec::with_capacity(rows.len());
        for (raw_id, name) in rows {
            let Ok(id) = raw_id.parse::<SavedWorkspaceId>() else {
                warn!("skipping workspace row with invalid id");
                continue;
            };
            // One more than allowed, so that an oversized list is detected.
            let limit = i64::try_from(MAX_WORKSPACE_ENTRIES + 1).unwrap_or(i64::MAX);
            let profiles = entries
                .query_map(params![raw_id, limit], |row| row.get::<_, String>(0))?
                .filter_map(|r| r.ok().and_then(|p| p.parse::<ProfileId>().ok()))
                .collect();
            let workspace = SavedWorkspace { id, name, profiles };
            if workspace.validate().is_ok() {
                workspaces.push(workspace);
            } else {
                warn!("skipping invalid workspace row");
            }
        }
        Ok(workspaces)
    }

    /// Inserts or replaces a saved workspace (name and entries). Every
    /// profile must exist.
    pub fn upsert_workspace(&mut self, workspace: &SavedWorkspace) -> Result<()> {
        workspace.validate()?;
        let id = workspace.id.to_string();
        let now = fmt_time(OffsetDateTime::now_utc());
        let tx = self.conn.transaction()?;
        tx.execute(
            "INSERT INTO saved_workspaces (id, name, created_at, updated_at) VALUES (?1, ?2, ?3, ?3)
             ON CONFLICT(id) DO UPDATE SET name = excluded.name, updated_at = excluded.updated_at",
            params![id, workspace.name.trim(), now],
        )?;
        tx.execute(
            "DELETE FROM saved_workspace_entries WHERE workspace_id = ?1",
            params![id],
        )?;
        for (position, profile) in workspace.profiles.iter().enumerate() {
            let inserted = tx.execute(
                "INSERT INTO saved_workspace_entries (workspace_id, position, profile_id)
                 SELECT ?1, ?2, id FROM connection_profiles WHERE id = ?3",
                params![
                    id,
                    i64::try_from(position).unwrap_or(i64::MAX),
                    profile.to_string()
                ],
            )?;
            if inserted == 0 {
                // Dropping `tx` rolls the whole change back.
                return Err(StorageError::NotFound);
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Deletes a saved workspace (never its profiles).
    pub fn delete_workspace(&self, id: SavedWorkspaceId) -> Result<()> {
        self.conn.execute(
            "DELETE FROM saved_workspaces WHERE id = ?1",
            params![id.to_string()],
        )?;
        Ok(())
    }

    // ----- known hosts ------------------------------------------------

    /// Known identities for a host and port.
    pub fn known_hosts_for(&self, protocol: Protocol, host: &str, port: u16) -> Result<Vec<KnownHost>> {
        let mut stmt = self.conn.prepare(
            "SELECT key_type, fingerprint, added_at FROM known_hosts
             WHERE protocol = ?1 AND host = ?2 AND port = ?3 ORDER BY key_type",
        )?;
        let rows = stmt.query_map(params![protocol.as_str(), host, port], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })?;
        let mut hosts = Vec::new();
        for row in rows {
            let (key_type, fingerprint, added_at) = row?;
            hosts.push(KnownHost {
                protocol,
                host: host.to_owned(),
                port,
                key_type,
                fingerprint,
                added_at: parse_time(&added_at).unwrap_or(OffsetDateTime::UNIX_EPOCH),
            });
        }
        Ok(hosts)
    }

    /// All known identities.
    pub fn list_known_hosts(&self) -> Result<Vec<KnownHost>> {
        let mut stmt = self.conn.prepare(
            "SELECT protocol, host, port, key_type, fingerprint, added_at FROM known_hosts
             ORDER BY host, port, protocol, key_type",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, String>(5)?,
            ))
        })?;
        let mut hosts = Vec::new();
        for row in rows {
            let (protocol, host, port, key_type, fingerprint, added_at) = row?;
            let (Some(protocol), Ok(port)) = (Protocol::parse(&protocol), u16::try_from(port)) else {
                warn!("skipping invalid known host row");
                continue;
            };
            hosts.push(KnownHost {
                protocol,
                host,
                port,
                key_type,
                fingerprint,
                added_at: parse_time(&added_at).unwrap_or(OffsetDateTime::UNIX_EPOCH),
            });
        }
        Ok(hosts)
    }

    /// Trusts an identity (replacing any previous one of the same type).
    pub fn upsert_known_host(&self, host: &KnownHost) -> Result<()> {
        self.conn.execute(
            "INSERT INTO known_hosts (protocol, host, port, key_type, fingerprint, added_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(protocol, host, port, key_type)
             DO UPDATE SET fingerprint = excluded.fingerprint, added_at = excluded.added_at",
            params![
                host.protocol.as_str(),
                host.host,
                host.port,
                host.key_type,
                host.fingerprint,
                fmt_time(host.added_at),
            ],
        )?;
        Ok(())
    }

    /// Forgets every identity of a host and port.
    pub fn delete_known_host(&self, protocol: Protocol, host: &str, port: u16) -> Result<()> {
        self.conn.execute(
            "DELETE FROM known_hosts WHERE protocol = ?1 AND host = ?2 AND port = ?3",
            params![protocol.as_str(), host, port],
        )?;
        Ok(())
    }

    // ----- settings ---------------------------------------------------

    /// Reads a non-sensitive setting.
    pub fn get_setting(&self, key: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row(
                "SELECT value FROM app_settings WHERE key = ?1",
                params![key],
                |row| row.get(0),
            )
            .optional()?)
    }

    /// Writes a non-sensitive setting.
    pub fn set_setting(&self, key: &str, value: &str) -> Result<()> {
        self.conn.execute(
            "INSERT INTO app_settings (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )?;
        Ok(())
    }
}

struct RawProfile {
    id: String,
    name: String,
    protocol: String,
    host: String,
    port: i64,
    username: String,
    group_id: Option<String>,
    options_version: i64,
    options_json: String,
    has_saved_secret: bool,
    created_at: String,
    updated_at: String,
    last_connected_at: Option<String>,
}

fn row_to_raw(row: &rusqlite::Row<'_>) -> rusqlite::Result<RawProfile> {
    Ok(RawProfile {
        id: row.get(0)?,
        name: row.get(1)?,
        protocol: row.get(2)?,
        host: row.get(3)?,
        port: row.get(4)?,
        username: row.get(5)?,
        group_id: row.get(6)?,
        options_version: row.get(7)?,
        options_json: row.get(8)?,
        has_saved_secret: row.get(9)?,
        created_at: row.get(10)?,
        updated_at: row.get(11)?,
        last_connected_at: row.get(12)?,
    })
}

#[cfg(test)]
mod tests;
