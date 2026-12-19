//! Local, transactional edits of existing profiles.

use domain::{ProfileBatchEdit, ProfileId};

use super::{AppError, Services};

impl Services {
    /// Applies a bounded edit to the current saved profiles. Running sessions
    /// and stored credentials are unaffected. Any failure rolls back the edit.
    pub async fn edit_profiles(&self, ids: Vec<ProfileId>, edit: ProfileBatchEdit) -> Result<(), AppError> {
        self.blocking(move |store| store.edit_profiles(&ids, &edit)).await
    }
}
