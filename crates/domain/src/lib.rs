//! Core domain types for Remote Manager.
//!
//! This crate is deliberately independent of GPUI, Tokio, FreeRDP and storage.
//! It defines identifiers, connection profiles and their validation rules,
//! the session state machine and the secret wrapper used across the
//! application.

pub mod ids;
pub mod profile;
pub mod secret;
pub mod session;

pub use ids::{GroupId, ProfileId, SessionId};
pub use profile::{
    ConnectionGroup, ConnectionOptions, ConnectionProfile, ProfileDraft, Protocol, RdpOptions,
    RdpSecurityMode, SshAuthMethod, SshOptions, ValidationError,
};
pub use secret::SecretString;
pub use session::{FailureKind, InvalidTransition, SessionFailure, SessionSnapshot, SessionStatus};
