//! Core domain types for Pearl Solutions Remote Client.
//!
//! This crate is deliberately independent of GPUI, Tokio, FreeRDP and storage.
//! It defines identifiers, connection profiles and their validation rules,
//! the session state machine and the secret wrapper used across the
//! application.

pub mod ids;
pub mod profile;
mod profile_details;
pub mod saved_workspace;
pub mod secret;
pub mod session;

pub use ids::{GroupId, ProfileId, SavedWorkspaceId, SessionId};
pub use profile::MAX_WORKSPACE_ENTRIES;
pub use profile::{
    ConnectionGroup, ConnectionOptions, ConnectionProfile, FtpOptions, FtpSecurity, LocalShell,
    LocalTerminalOptions, ProfileDraft, Protocol, RdpGateway, RdpOptions, RdpSecurityMode, SshAuthMethod,
    SshOptions, ValidationError, validate_wsl_distribution,
};
pub use profile_details::{
    MAX_PROFILE_BATCH, MAX_PROFILE_NOTES_CHARS, ProfileBatchEdit, ProfileColor, ProfileDetails,
};
pub use saved_workspace::SavedWorkspace;
pub use secret::SecretString;
pub use session::{
    FailureKind, InvalidTransition, SessionFailure, SessionKind, SessionSnapshot, SessionStatus,
};
