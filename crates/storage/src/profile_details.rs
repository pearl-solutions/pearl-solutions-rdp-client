//! Local profile annotations and atomic edits of saved connections.

use std::collections::HashMap;

use domain::{
    ConnectionProfile, MAX_PROFILE_NOTES_CHARS, ProfileBatchEdit, ProfileColor, ProfileDetails, ProfileId,
};
use rusqlite::{OptionalExtension, Row, Transaction, TransactionBehavior, params};
use time::OffsetDateTime;
use tracing::warn;

use crate::{Result, StorageError, Store};

fn read_details(row: &Row<'_>) -> Option<ProfileDetails> {
    let favorite = match row.get::<_, i64>(0).ok()? {
        0 => false,
        1 => true,
        _ => return None,
    };
    let color = match row.get_ref(1).ok()?.as_str_or_null().ok()? {
        Some(value) => Some(ProfileColor::parse(value)?),
        None => None,
    };
    let notes = row.get_ref(2).ok()?.as_str().ok()?;
    if notes.len() > MAX_PROFILE_NOTES_CHARS * 4 {
        return None;
    }
    let details = ProfileDetails {
        favorite,
        color,
        notes: notes.to_owned(),
    };
    details.validate().ok()?;
    Some(details)
}

fn write_details(tx: &Transaction<'_>, id: ProfileId, details: &ProfileDetails) -> Result<()> {
    details.validate()?;
    if *details == ProfileDetails::default() {
        tx.execute(
            "DELETE FROM profile_details WHERE profile_id = ?1",
            [id.to_string()],
        )?;
    } else {
        tx.execute(
            "INSERT INTO profile_details (profile_id, favorite, color, notes) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(profile_id) DO UPDATE SET favorite = excluded.favorite,
                 color = excluded.color, notes = excluded.notes",
            params![
                id.to_string(),
                details.favorite,
                details.color.map(ProfileColor::as_str),
                details.notes
            ],
        )?;
    }
    Ok(())
}

impl Store {
    /// Loads the local details of all annotated profiles. Missing rows use defaults.
    pub fn list_profile_details(&self) -> Result<HashMap<ProfileId, ProfileDetails>> {
        let mut stmt = self
            .conn
            .prepare("SELECT favorite, color, notes, profile_id FROM profile_details")?;
        let mut rows = stmt.query([])?;
        let mut result = HashMap::new();
        while let Some(row) = rows.next()? {
            let id = row.get_ref(3)?.as_str().ok().and_then(|s| s.parse().ok());
            if let (Some(id), Some(details)) = (id, read_details(row)) {
                result.insert(id, details);
            } else {
                warn!("skipping invalid profile details");
            }
        }
        Ok(result)
    }

    /// Saves a profile and optional annotations together. Passing `None`
    /// preserves annotations, for example when moving a profile to a group.
    pub fn upsert_profile_with_details(
        &mut self,
        profile: &ConnectionProfile,
        details: Option<&ProfileDetails>,
    ) -> Result<()> {
        let tx = self.conn.transaction()?;
        Self::write_profile(&tx, profile)?;
        if let Some(details) = details {
            write_details(&tx, profile.id, details)?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Re-reads the selected profiles under a single write transaction.
    /// Missing profiles or incompatible changes invalidate the entire edit.
    pub fn edit_profiles(&mut self, ids: &[ProfileId], edit: &ProfileBatchEdit) -> Result<()> {
        edit.validate_selection(ids)?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(Some(group)) = edit.group_id
            && !tx
                .prepare("SELECT 1 FROM connection_groups WHERE id = ?1")?
                .exists([group.to_string()])?
        {
            return Err(StorageError::NotFound);
        }
        let now = OffsetDateTime::now_utc();
        let mut changes = Vec::with_capacity(ids.len());
        let edit_details = edit.color.is_some() || edit.favorite.is_some();
        for &id in ids {
            let mut profile = Self::read_profile(&tx, id)?.ok_or(StorageError::NotFound)?;
            let mut details = ProfileDetails::default();
            if edit_details
                && let Some(row) = tx
                    .query_row(
                        "SELECT favorite, color, notes FROM profile_details WHERE profile_id = ?1",
                        [id.to_string()],
                        |row| Ok(read_details(row)),
                    )
                    .optional()?
            {
                details = row.ok_or(StorageError::InvalidDetails)?;
            }
            if edit.apply_to(&mut profile, &mut details, now)? {
                changes.push((profile, details));
            }
        }
        for (profile, details) in changes {
            Self::write_profile(&tx, &profile)?;
            if edit_details {
                write_details(&tx, profile.id, &details)?;
            }
        }
        tx.commit()?;
        Ok(())
    }
}
