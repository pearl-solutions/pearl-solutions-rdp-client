//! Application layer: use cases and orchestration.
//!
//! * [`services::Services`]: profiles, credentials, connections, trust
//!   prompts, import/export and SFTP, all off the UI thread.
//! * [`workspace::Workspace`]: GPUI-independent window/tab model.
//! * [`config::AppConfig`]: non-sensitive configuration.
//! * [`ui_prefs::UiPrefs`]: remembered window layout.

pub mod config;
pub mod events;
mod factories;
pub mod import_export;
pub mod services;
pub mod trust;
pub mod ui_prefs;
mod updates;
pub mod workspace;

pub use config::AppConfig;
pub use events::{AppEvent, TransferId};
pub use services::{
    AppError, AppPaths, Catalog, ConnectCredentials, CredentialNeed, CredentialRetry, EventStreams,
    ImportReport, SecretUpdate, Services,
};
pub use trust::{PromptId, TrustDecision, TrustPrompt, TrustReason, TrustSubject};
pub use ui_prefs::{UiPrefs, WindowMode, WindowPlacement};
pub use workspace::{WindowId, Workspace};
