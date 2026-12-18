//! Events from the application layer to the presentation layer (in
//! addition to the session events emitted by the session manager).

use domain::SessionId;

use crate::transfers::{TransferInfo, TransferOutcome};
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
    /// Transfers were added to the queue of a files session (ADR 0021), in
    /// queue order.
    TransferQueued {
        /// Session.
        session: SessionId,
        /// The new transfers.
        transfers: Vec<TransferInfo>,
    },
    /// Progress of a file transfer (throttled; dropped when the channel is
    /// full). Sent for the transfer queue and for the SFTP side panel.
    TransferProgress {
        /// Session.
        session: SessionId,
        /// Transfer.
        id: TransferId,
        /// Bytes done.
        done: u64,
        /// Total bytes when known.
        total: Option<u64>,
    },
    /// A file transfer of the SFTP side panel ended (completed, failed or
    /// cancelled); its progress is no longer shown.
    TransferEnded(TransferId),
    /// A transfer of a queue ended (sent exactly once per queued transfer,
    /// after its [`AppEvent::TransferQueued`]).
    TransferFinished {
        /// Session.
        session: SessionId,
        /// Transfer.
        id: TransferId,
        /// How it ended.
        outcome: TransferOutcome,
    },
    /// A secret typed again after a refusal was accepted by the server and
    /// saved in the OS credential store. For RDP without NLA, "accepted" only
    /// means "connected": the remote logon screen checks the password later.
    SecretSaved,
    /// That secret was accepted by the server but could not be saved.
    SecretNotSaved {
        /// Reason, for the user.
        message: String,
    },
    /// A newer release is published (ADR 0018).
    UpdateAvailable {
        /// Its version.
        version: String,
        /// Its page on GitHub (release notes).
        page_url: String,
        /// This copy can install it itself.
        installable: bool,
        /// (version, notes) of the releases after the running version up
        /// to this one, newest first: bounded plain text from GitHub, never
        /// links. Empty when unavailable.
        notes: Vec<(String, String)>,
    },
    /// Download progress of the update (throttled).
    UpdateProgress {
        /// Bytes received.
        done: u64,
        /// Archive size when known.
        total: Option<u64>,
    },
    /// The update is installed; it runs after a restart.
    UpdateInstalled {
        /// Installed version.
        version: String,
    },
    /// The update could not be installed; the running copy is unchanged.
    UpdateFailed {
        /// Reason, for the user.
        message: String,
    },
}
