//! Saved workspaces: a named, ordered list of connection profiles that the
//! user opens together.
//!
//! A saved workspace only references profiles. It holds no session, host or
//! credential: opening it connects each profile through the normal
//! connection flow (credential prompts, host-key and certificate checks),
//! and only when the user asks for it explicitly.

use std::collections::HashSet;

use crate::ids::{ProfileId, SavedWorkspaceId};
use crate::profile::{MAX_WORKSPACE_ENTRIES, ValidationError, validate_name};

/// A named, ordered list of connection profiles.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedWorkspace {
    /// Identifier.
    pub id: SavedWorkspaceId,
    /// Display name.
    pub name: String,
    /// Profiles, in tab order. Never empty, no duplicates.
    pub profiles: Vec<ProfileId>,
}

impl SavedWorkspace {
    /// Creates a workspace from the profiles of open tabs, in order. A
    /// profile shown twice is kept once (at its first position).
    pub fn new(name: impl Into<String>, profiles: impl IntoIterator<Item = ProfileId>) -> Self {
        let mut seen = HashSet::new();
        Self {
            id: SavedWorkspaceId::new(),
            name: name.into().trim().to_owned(),
            profiles: profiles.into_iter().filter(|p| seen.insert(*p)).collect(),
        }
    }

    /// Validates the name and the profile list.
    pub fn validate(&self) -> Result<(), ValidationError> {
        validate_name(&self.name)?;
        if self.profiles.is_empty() {
            return Err(ValidationError::EmptyWorkspace);
        }
        if self.profiles.len() > MAX_WORKSPACE_ENTRIES {
            return Err(ValidationError::TooManyWorkspaceEntries);
        }
        let mut seen = HashSet::with_capacity(self.profiles.len());
        if !self.profiles.iter().all(|p| seen.insert(*p)) {
            return Err(ValidationError::DuplicateWorkspaceEntry);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_keeps_order_and_drops_duplicates() {
        let [a, b, c] = [ProfileId::new(), ProfileId::new(), ProfileId::new()];
        let ws = SavedWorkspace::new("  Lab  ", [b, a, b, c, a]);
        assert_eq!(ws.name, "Lab");
        assert_eq!(ws.profiles, vec![b, a, c]);
        assert_eq!(ws.validate(), Ok(()));
    }

    #[test]
    fn invalid_workspaces_are_rejected() {
        let a = ProfileId::new();
        assert_eq!(
            SavedWorkspace::new("", [a]).validate(),
            Err(ValidationError::InvalidName)
        );
        assert_eq!(
            SavedWorkspace::new("bad\nname", [a]).validate(),
            Err(ValidationError::InvalidName)
        );
        assert_eq!(
            SavedWorkspace::new("x".repeat(129), [a]).validate(),
            Err(ValidationError::InvalidName)
        );
        assert_eq!(
            SavedWorkspace::new("empty", []).validate(),
            Err(ValidationError::EmptyWorkspace)
        );
        let many = SavedWorkspace::new("many", (0..=MAX_WORKSPACE_ENTRIES).map(|_| ProfileId::new()));
        assert_eq!(many.validate(), Err(ValidationError::TooManyWorkspaceEntries));
        let max = SavedWorkspace::new("max", (0..MAX_WORKSPACE_ENTRIES).map(|_| ProfileId::new()));
        assert_eq!(max.validate(), Ok(()));
        let mut duplicate = SavedWorkspace::new("dup", [a]);
        duplicate.profiles.push(a);
        assert_eq!(
            duplicate.validate(),
            Err(ValidationError::DuplicateWorkspaceEntry)
        );
    }
}
