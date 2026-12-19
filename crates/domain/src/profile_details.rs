//! Local catalog annotations and the settings allowed in a bulk edit.

use std::collections::HashSet;
use std::fmt;

use crate::{ConnectionOptions, ConnectionProfile, GroupId, ProfileId, ValidationError};

/// Maximum number of characters in one local note.
pub const MAX_PROFILE_NOTES_CHARS: usize = 512;
/// Maximum number of profiles changed in a single transaction.
pub const MAX_PROFILE_BATCH: usize = 1_000;

/// A local label color. The presentation layer supplies the palette.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProfileColor {
    Red,
    Orange,
    Green,
    Blue,
    Purple,
}

impl ProfileColor {
    /// Stable order for the color picker.
    pub const ALL: [Self; 5] = [Self::Red, Self::Orange, Self::Green, Self::Blue, Self::Purple];

    /// Stable storage identifier.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Red => "red",
            Self::Orange => "orange",
            Self::Green => "green",
            Self::Blue => "blue",
            Self::Purple => "purple",
        }
    }

    /// Accepts only known storage identifiers.
    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|c| c.as_str() == value)
    }
}

/// Personal details kept off the wire and out of profile exports.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct ProfileDetails {
    /// Also show the profile in Favorites.
    pub favorite: bool,
    /// A personalized color for the profile label.
    pub color: Option<ProfileColor>,
    /// Local plain text. Never use for secrets.
    pub notes: String,
}

impl fmt::Debug for ProfileDetails {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProfileDetails")
            .field("favorite", &self.favorite)
            .field("color", &self.color)
            .finish_non_exhaustive()
    }
}

impl ProfileDetails {
    /// Notes are a single line. Validation errors never echo the input.
    pub fn validate(&self) -> Result<(), ValidationError> {
        if self.notes.chars().count() > MAX_PROFILE_NOTES_CHARS
            || self
                .notes
                .chars()
                .any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'))
        {
            return Err(ValidationError::InvalidNotes);
        }
        Ok(())
    }
}

/// Only explicitly selected fields change. For group and color,
/// `Some(None)` removes the value. Tags replace the whole list.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct ProfileBatchEdit {
    /// Dispatch to an existing group or ungroup the selection.
    pub group_id: Option<Option<GroupId>>,
    /// Replace the tags, using an empty list to clear them.
    pub tags: Option<Vec<String>>,
    /// Pin or unpin the selection.
    pub favorite: Option<bool>,
    /// Assign or clear the label color.
    pub color: Option<Option<ProfileColor>>,
    /// Initial width and height in pixels for an RDP-only selection.
    pub rdp_size: Option<(u32, u32)>,
}

impl ProfileBatchEdit {
    /// True when no change has been selected.
    pub fn is_empty(&self) -> bool {
        self == &Self::default()
    }

    /// Checks the selection before loading any profiles.
    pub fn validate_selection(&self, ids: &[ProfileId]) -> Result<(), ValidationError> {
        if self.is_empty() {
            return Err(ValidationError::EmptyProfileEdit);
        }
        if !(1..=MAX_PROFILE_BATCH).contains(&ids.len())
            || ids.iter().collect::<HashSet<_>>().len() != ids.len()
        {
            return Err(ValidationError::InvalidProfileSelection);
        }
        Ok(())
    }

    /// Returns whether the freshly loaded pair changed. Invalid edits leave
    /// both unchanged, as do edits that only reapply the current values.
    pub fn apply_to(
        &self,
        profile: &mut ConnectionProfile,
        details: &mut ProfileDetails,
        now: time::OffsetDateTime,
    ) -> Result<bool, ValidationError> {
        let mut draft = profile.to_draft();
        if let Some(group) = self.group_id {
            draft.group_id = group;
        }
        if let Some(tags) = &self.tags {
            draft.tags.clone_from(tags);
        }
        if let Some((width, height)) = self.rdp_size {
            let ConnectionOptions::Rdp(options) = &mut draft.options else {
                return Err(ValidationError::NonRdpSelection);
            };
            options.width = width;
            options.height = height;
        }
        draft.validate()?;
        let favorite = self.favorite.unwrap_or(details.favorite);
        let color = self.color.unwrap_or(details.color);
        if profile.group_id == draft.group_id
            && profile.tags == draft.tags
            && profile.options == draft.options
            && details.favorite == favorite
            && details.color == color
        {
            return Ok(false);
        }
        profile.group_id = draft.group_id;
        profile.tags = draft.tags;
        profile.options = draft.options;
        profile.updated_at = now;
        details.favorite = favorite;
        details.color = color;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notes_are_bounded_and_excluded_from_diagnostics() {
        let mut details = ProfileDetails {
            notes: "é".repeat(MAX_PROFILE_NOTES_CHARS),
            ..Default::default()
        };
        assert!(details.validate().is_ok());
        assert!(!format!("{details:?}").contains('é'));
        details.notes.push('x');
        assert_eq!(details.validate(), Err(ValidationError::InvalidNotes));
        for separator in ['\n', '\r', '\0', '\u{2028}', '\u{2029}'] {
            details.notes = format!("line{separator}break");
            assert_eq!(details.validate(), Err(ValidationError::InvalidNotes));
        }
        for color in ProfileColor::ALL {
            assert_eq!(ProfileColor::parse(color.as_str()), Some(color));
        }
        assert_eq!(ProfileColor::parse("unknown"), None);
    }

    #[test]
    fn batch_edits_require_distinct_profiles_and_explicit_changes() {
        let mut ids: Vec<_> = (0..MAX_PROFILE_BATCH).map(|_| ProfileId::new()).collect();
        let mut edit = ProfileBatchEdit::default();
        assert_eq!(
            edit.validate_selection(&ids),
            Err(ValidationError::EmptyProfileEdit)
        );
        edit.favorite = Some(false);
        assert!(edit.validate_selection(&ids).is_ok());
        ids.push(ProfileId::new());
        for invalid in [&[][..], &ids[..], &[ids[0], ids[0]]] {
            assert_eq!(
                edit.validate_selection(invalid),
                Err(ValidationError::InvalidProfileSelection)
            );
        }
    }
}
