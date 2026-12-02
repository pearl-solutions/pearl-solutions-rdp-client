//! Events from the application layer to the presentation layer (in
//! addition to the session events emitted by the session manager).

use crate::trust::{PromptId, TrustPrompt};

/// Identifies a file transfer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TransferId(pub u64);

/// Recommended capacity of the application event channel.
pub const APP_EVENT_CAPACITY: usize = 256;

/// Application event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppEvent {
    /// A server identity needs an explicit decision.
    TrustPrompt(TrustPrompt),
    /// A prompt expired without an answer (it was rejected).
    TrustPromptExpired(PromptId),
    /// Progress of a file transfer (throttled).
    TransferProgress {
        /// Transfer.
        id: TransferId,
        /// Bytes done.
        done: u64,
        /// Total bytes when known.
        total: Option<u64>,
    },
    /// A file transfer ended (completed, failed or cancelled); its progress
    /// is no longer shown.
    TransferEnded(TransferId),
}
