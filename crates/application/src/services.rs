//! Application services used by the presentation layer.
//!
//! Every method that touches storage, the credential store, the file system
//! or the network is `async` and must be run on the Tokio runtime (never on
//! the UI thread). Blocking work goes through `spawn_blocking`.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use credentials::{CredentialError, CredentialKey, CredentialStore};
use domain::{
    ConnectionGroup, ConnectionOptions, ConnectionProfile, FailureKind, FtpOptions, GroupId, LocalShell,
    LocalTerminalOptions, ProfileDraft, ProfileId, Protocol, SavedWorkspace, SavedWorkspaceId, SecretString,
    SessionFailure, SessionId, SessionKind, SessionStatus, SshAuthMethod, ValidationError,
};
use local_engine::LocalLaunch;
use local_engine::detect::{self, DetectedShell};
use protocol_api::files::check_remote_dir;
use protocol_api::{FileSlot, FrameBuffer, RemoteFs, RenderSignal, SessionSurface};
use session_manager::{
    ManagerError, OpenSession, SESSION_EVENT_CAPACITY, SessionEvent, SessionManager, SessionManagerConfig,
};
use sftp_engine::{
    Listing, MAX_UPLOAD_BATCH, SftpClient, SftpError, UploadOutcome, is_safe_name, validate_new_name,
};
use ssh_engine::{AgentConnector, SshChannels, SystemAgent};
use storage::{KnownHost, StorageError, Store};
use terminal_engine::TerminalEmulator;
use time::OffsetDateTime;
use tokio::runtime::Handle;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};

use crate::config::AppConfig;
use crate::events::{APP_EVENT_CAPACITY, AppEvent, TransferId};
use crate::factories::{FtpFactory, LocalFactory, RdpFactory, SshFactory, SshSurface, TypedSecrets};
use crate::import_export::archive::{self, ArchiveError, ArchiveSecrets};
use crate::import_export::bulk::{self, BulkPreview};
use crate::import_export::{self, ImportError};
use crate::local_fs::{self, LocalListing, MAX_LOCAL_ENTRIES};
use crate::transfers::{MAX_QUEUED_TRANSFERS, NewTransfer, TransferInfo, TransferJob, TransferQueues};
use crate::trust::{PromptId, TrustDecision, TrustHandle, TrustService};
use crate::updates::UpdateService;

mod profile_details;

/// Default terminal size before the view reports its real size.
const INITIAL_COLS: u16 = 80;
const INITIAL_ROWS: u16 = 24;

/// Application-level errors (displayable, without secrets).
#[derive(Debug, thiserror::Error)]
pub enum AppError {
    /// Validation failed.
    #[error("{0}")]
    Validation(#[from] ValidationError),
    /// Storage failed.
    #[error("storage error: {0}")]
    Storage(String),
    /// Credential store failed.
    #[error("{0}")]
    Credentials(#[from] CredentialError),
    /// Unknown profile, group or session.
    #[error("not found")]
    NotFound,
    /// The session manager refused the operation.
    #[error("{0}")]
    Session(#[from] ManagerError),
    /// Credentials must be provided before connecting.
    #[error("credentials are required")]
    NeedsCredentials(CredentialNeed),
    /// Import failed.
    #[error("{0}")]
    Import(#[from] ImportError),
    /// Local file error.
    #[error("file error: {0}")]
    Io(std::io::ErrorKind),
    /// Remote file system error (SFTP side panel or files session).
    #[error("{0}")]
    Sftp(#[from] SftpError),
    /// The session's transfer queue is full.
    #[error("too many transfers waiting (maximum {MAX_QUEUED_TRANSFERS} per session)")]
    QueueFull,
    /// Feature not available.
    #[error("{0}")]
    Unsupported(&'static str),
    /// An encrypted archive could not be written.
    #[error("{0}")]
    Archive(#[from] ArchiveError),
    /// The update check failed.
    #[error("update check failed: {0}")]
    Update(String),
    /// Internal error.
    #[error("internal error")]
    Internal,
}

impl From<StorageError> for AppError {
    fn from(err: StorageError) -> Self {
        match err {
            StorageError::Invalid(v) => AppError::Validation(v),
            StorageError::NotFound => AppError::NotFound,
            other => AppError::Storage(other.to_string()),
        }
    }
}

/// What must be asked before connecting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CredentialNeed {
    /// Nothing.
    None,
    /// A password.
    Password,
    /// A user name and a password (RDP profile without user name).
    UsernameAndPassword,
    /// The private key passphrase.
    KeyPassphrase,
}

/// Credentials typed by the user at connection time.
#[derive(Debug, Default, Clone)]
pub struct ConnectCredentials {
    /// User name override (RDP profiles without user name).
    pub username: Option<String>,
    /// Password or key passphrase.
    pub secret: Option<SecretString>,
    /// Save the secret in the OS credential store.
    pub remember: bool,
}

/// What to ask to connect a session again after its credentials were
/// refused or could not be used (see [`Services::credential_retry`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CredentialRetry {
    /// The connection as the session uses it (it may have been edited or
    /// deleted since).
    pub profile: ConnectionProfile,
    /// [`CredentialNeed::UsernameAndPassword`] or
    /// [`CredentialNeed::KeyPassphrase`].
    pub need: CredentialNeed,
    /// User name of the failed attempt.
    pub username: String,
    /// Why the session failed.
    pub failure: SessionFailure,
    /// The saved password could not be read (locked keychain, for example)
    /// and nothing was refused: an ordinary reconnection reads it again.
    /// Never for a key: its passphrase may have been read and be wrong.
    pub can_use_saved: bool,
}

impl CredentialRetry {
    /// Whether new credentials may fix a failure of this kind. The final
    /// answer depends on the session: [`Services::credential_retry`].
    pub const fn may_fix(kind: FailureKind) -> bool {
        matches!(kind, FailureKind::Authentication | FailureKind::Credentials)
    }

    /// Whether the saved password of `current`, the connection as it is now,
    /// may be used by the session: it was not refused, and the connection
    /// still has the same server and account.
    pub fn can_use_saved_of(&self, current: &ConnectionProfile) -> bool {
        self.can_use_saved && current.has_saved_secret && same_login(current, &self.profile, &self.username)
    }
}

/// How to change a profile's saved secret.
#[derive(Debug, Clone)]
pub enum SecretUpdate {
    /// Keep the current state.
    Keep,
    /// Store a new secret.
    Set(SecretString),
    /// Delete the saved secret.
    Clear,
}

/// Profiles, groups and saved workspaces.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Catalog {
    /// Profiles sorted by name.
    pub profiles: Vec<ConnectionProfile>,
    /// Stored profiles left out of `profiles` because they are not valid.
    pub unreadable_profiles: usize,
    /// Local annotations, absent for profiles with default settings.
    pub details: HashMap<ProfileId, domain::ProfileDetails>,
    /// Groups sorted by name.
    pub groups: Vec<ConnectionGroup>,
    /// Saved workspaces sorted by name.
    pub workspaces: Vec<SavedWorkspace>,
}

/// Result of an import.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportReport {
    /// Profiles imported.
    pub imported: usize,
    /// Groups imported.
    pub groups: usize,
    /// Profiles given a new identifier because of a conflict.
    pub renamed_ids: usize,
    /// Invalid entries skipped, with reasons.
    pub rejected: Vec<(usize, String)>,
    /// Secrets of an archive saved in the credential store.
    pub secrets: usize,
    /// Secrets of an archive that could not be saved (credential store
    /// unavailable, or a value refused for its profile).
    pub secrets_not_saved: usize,
}

/// Result of an archive export.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExportReport {
    /// Profiles exported.
    pub profiles: usize,
    /// Saved secrets included.
    pub secrets: usize,
}

/// Local directories used by the application.
#[derive(Debug, Clone)]
pub struct AppPaths {
    /// Private FreeRDP configuration directory.
    pub freerdp_dir: PathBuf,
    /// Default download directory for SFTP.
    pub downloads_dir: PathBuf,
}

/// What the services remember about an open session.
struct SessionRecord {
    /// The profile when the session was opened.
    profile: ConnectionProfile,
    /// Credentials typed for this session, shared with its engine factory.
    typed: Arc<Mutex<TypedSecrets>>,
    /// Save the typed secret once the server accepted it.
    save_when_connected: bool,
}

impl SessionRecord {
    /// User name the session connects with.
    fn username(&self) -> String {
        self.typed
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .username
            .clone()
            .unwrap_or_else(|| self.profile.username.clone())
    }
}

/// A typed secret that the server accepted and the user wants to save.
struct AcceptedSecret {
    /// The profile when the session was opened.
    profile: ConnectionProfile,
    /// User name it was accepted for.
    username: String,
    secret: SecretString,
}

struct Inner {
    store: Arc<Mutex<Store>>,
    credentials: Arc<dyn CredentialStore>,
    sessions: SessionManager,
    trust: Arc<TrustService>,
    runtime: Handle,
    paths: AppPaths,
    app_events: mpsc::Sender<AppEvent>,
    session_records: Mutex<HashMap<SessionId, SessionRecord>>,
    sftp: tokio::sync::Mutex<HashMap<SessionId, Arc<SftpClient>>>,
    /// Transfer queues of the files sessions (ADR 0021).
    transfers: TransferQueues,
    shutdown: CancellationToken,
    updates: UpdateService,
    /// SSH agent used by agent profiles.
    ssh_agent: Mutex<Arc<dyn AgentConnector>>,
    /// Program of the quick "New local terminal" action.
    quick_shell: Mutex<LocalShell>,
}

/// Application services. Cheap to clone.
#[derive(Clone)]
pub struct Services {
    inner: Arc<Inner>,
}

/// Receivers for the presentation layer.
pub struct EventStreams {
    /// Session lifecycle and output notifications.
    pub sessions: mpsc::Receiver<SessionEvent>,
    /// Trust prompts and transfer progress.
    pub app: mpsc::Receiver<AppEvent>,
}

/// Sends [`AppEvent::TransferEnded`] when dropped (see
/// `Services::progress_reporter`).
struct TransferEndGuard {
    events: mpsc::Sender<AppEvent>,
    id: TransferId,
}

impl Drop for TransferEndGuard {
    fn drop(&mut self) {
        let _ = self.events.try_send(AppEvent::TransferEnded(self.id));
    }
}

impl Services {
    /// Builds the services. Must be called from within the Tokio runtime
    /// referenced by `runtime` or with it entered.
    pub fn new(
        config: &AppConfig,
        store: Store,
        credentials: Arc<dyn CredentialStore>,
        paths: AppPaths,
        runtime: Handle,
    ) -> (Self, EventStreams) {
        let (manager_tx, mut manager_rx) = mpsc::channel(SESSION_EVENT_CAPACITY);
        let (ui_session_tx, ui_session_rx) = mpsc::channel(SESSION_EVENT_CAPACITY);
        let (app_tx, app_rx) = mpsc::channel(APP_EVENT_CAPACITY);
        let store = Arc::new(Mutex::new(store));
        let sessions = SessionManager::new(
            SessionManagerConfig {
                max_sessions: config.limits.max_sessions,
                stop_timeout: Duration::from_secs(config.limits.stop_timeout_secs),
            },
            manager_tx,
            runtime.clone(),
        );
        let trust = TrustService::new(
            Arc::clone(&store),
            app_tx.clone(),
            Duration::from_secs(config.limits.prompt_timeout_secs),
        );
        let shutdown = CancellationToken::new();
        let transfers = TransferQueues::new(app_tx.clone(), shutdown.clone(), runtime.clone());
        let services = Self {
            inner: Arc::new(Inner {
                store,
                credentials,
                sessions,
                trust,
                runtime: runtime.clone(),
                paths,
                app_events: app_tx,
                session_records: Mutex::new(HashMap::new()),
                sftp: tokio::sync::Mutex::new(HashMap::new()),
                transfers,
                shutdown,
                updates: UpdateService::new(config.updates.check_at_startup),
                ssh_agent: Mutex::new(Arc::new(SystemAgent)),
                quick_shell: Mutex::new(LocalShell::Default),
            }),
        };

        // Forward session events to the UI, applying side effects first.
        let this = services.clone();
        runtime.spawn(async move {
            while let Some(event) = manager_rx.recv().await {
                this.on_session_event(&event).await;
                if ui_session_tx.send(event).await.is_err() {
                    break;
                }
            }
        });
        (
            services,
            EventStreams {
                sessions: ui_session_rx,
                app: app_rx,
            },
        )
    }

    /// The session manager (non-blocking operations: input, resize,
    /// disconnect, reconnect, close).
    pub fn sessions(&self) -> &SessionManager {
        &self.inner.sessions
    }

    /// The Tokio runtime running the services.
    pub fn runtime(&self) -> &Handle {
        &self.inner.runtime
    }

    /// Removes what a previous update left and, unless turned off in the
    /// configuration, checks GitHub for a newer release a few seconds
    /// later ([`AppEvent::UpdateAvailable`], ADR 0018). Call once at start.
    pub fn start_update_check(&self) {
        let this = self.clone();
        self.inner.runtime.spawn(async move {
            let inner = &this.inner;
            inner
                .updates
                .start(inner.app_events.clone(), inner.shutdown.clone())
                .await;
        });
    }

    /// Checks GitHub now, at the user's request, even when the start-up
    /// check is turned off. Returns whether a newer release exists; it is
    /// announced with [`AppEvent::UpdateAvailable`].
    pub async fn check_for_updates(&self) -> Result<bool, AppError> {
        let inner = &self.inner;
        inner
            .updates
            .check(&inner.app_events, &inner.shutdown)
            .await
            .map_err(|err| AppError::Update(err.to_string()))
    }

    /// Downloads, verifies and installs the available update in the
    /// background ([`AppEvent::UpdateProgress`], then
    /// [`AppEvent::UpdateInstalled`] or [`AppEvent::UpdateFailed`]).
    pub fn install_update(&self) {
        let this = self.clone();
        self.inner.runtime.spawn(async move {
            let inner = &this.inner;
            inner
                .updates
                .install(inner.app_events.clone(), inner.shutdown.clone())
                .await;
        });
    }

    /// Asks for the installed update to be started after the application
    /// shuts down. Returns `false` when no update is installed.
    pub fn request_update_restart(&self) -> bool {
        self.inner.updates.request_restart()
    }

    /// Starts the updated application if a restart was requested. Call
    /// after [`Services::shutdown`].
    pub fn restart_if_requested(&self) {
        self.inner.updates.restart_if_requested();
    }

    async fn on_session_event(&self, event: &SessionEvent) {
        match event {
            SessionEvent::StatusChanged {
                id,
                status: SessionStatus::Connected,
            } => {
                let Some((profile, accepted)) = self.session_accepted(*id) else {
                    return;
                };
                let now = OffsetDateTime::now_utc();
                let _ = self
                    .blocking(move |store| store.touch_last_connected(profile, now))
                    .await;
                if let Some(accepted) = accepted {
                    // Apart: a keychain waiting for the user must not hold
                    // back the events of the sessions.
                    let this = self.clone();
                    self.inner
                        .runtime
                        .spawn(async move { this.save_accepted_secret(accepted).await });
                }
            }
            // Disconnected, failed or closing: its transfers stop.
            SessionEvent::StatusChanged { id, status } if !status.is_active() => {
                self.inner.sftp.lock().await.remove(id);
                self.inner.transfers.cancel_session(*id).await;
            }
            SessionEvent::Removed { id } => {
                self.inner.sftp.lock().await.remove(id);
                self.inner.transfers.cancel_session(*id).await;
                self.session_records().remove(id);
            }
            _ => {}
        }
    }

    fn session_records(&self) -> MutexGuard<'_, HashMap<SessionId, SessionRecord>> {
        self.inner
            .session_records
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Profile of a session that just connected, with the typed secret to
    /// save, if any (handed over once). RDP without NLA: the remote logon
    /// screen checks the password later and its answer is not known here.
    fn session_accepted(&self, id: SessionId) -> Option<(ProfileId, Option<AcceptedSecret>)> {
        let mut records = self.session_records();
        let record = records.get_mut(&id)?;
        let accepted = if std::mem::take(&mut record.save_when_connected) {
            let username = record.username();
            let typed = record.typed.lock().unwrap_or_else(PoisonError::into_inner);
            typed.secret.clone().map(|secret| AcceptedSecret {
                profile: record.profile.clone(),
                username,
                secret,
            })
        } else {
            None
        };
        Some((record.profile.id, accepted))
    }

    /// Saves a secret accepted by the server in the OS credential store and
    /// reports the outcome.
    async fn save_accepted_secret(&self, accepted: AcceptedSecret) {
        let event = match self.store_accepted_secret(accepted).await {
            Ok(true) => AppEvent::SecretSaved,
            Ok(false) => AppEvent::SecretNotSaved {
                message: "the connection was edited, or has another user name".to_owned(),
            },
            Err(err) => AppEvent::SecretNotSaved {
                message: err.to_string(),
            },
        };
        let _ = self.inner.app_events.send(event).await;
    }

    /// Returns `false`, without saving, when the profile would use the
    /// secret for another server or account than the one that accepted it.
    async fn store_accepted_secret(&self, accepted: AcceptedSecret) -> Result<bool, AppError> {
        let profile = self.profile(accepted.profile.id).await?;
        let key = secret_key(&profile);
        if !same_login(&profile, &accepted.profile, &accepted.username) {
            return Ok(false);
        }
        self.credentials(move |c| c.set(key, &accepted.secret)).await?;
        self.blocking(move |store| store.set_has_saved_secret(profile.id, true))
            .await?;
        Ok(true)
    }

    async fn blocking<T: Send + 'static>(
        &self,
        f: impl FnOnce(&mut Store) -> Result<T, StorageError> + Send + 'static,
    ) -> Result<T, AppError> {
        let store = Arc::clone(&self.inner.store);
        tokio::task::spawn_blocking(move || {
            let mut store = store.lock().unwrap_or_else(PoisonError::into_inner);
            f(&mut store)
        })
        .await
        .map_err(|_| AppError::Internal)?
        .map_err(AppError::from)
    }

    async fn credentials<T: Send + 'static>(
        &self,
        f: impl FnOnce(&dyn CredentialStore) -> Result<T, CredentialError> + Send + 'static,
    ) -> Result<T, AppError> {
        let store = Arc::clone(&self.inner.credentials);
        tokio::task::spawn_blocking(move || f(store.as_ref()))
            .await
            .map_err(|_| AppError::Internal)?
            .map_err(AppError::from)
    }

    // ----- profiles -------------------------------------------------------

    /// Loads profiles, groups and saved workspaces.
    pub async fn load(&self) -> Result<Catalog, AppError> {
        self.blocking(|store| {
            let profiles = store.list_profiles()?;
            Ok(Catalog {
                unreadable_profiles: store.count_profiles()?.saturating_sub(profiles.len()),
                profiles,
                details: store.list_profile_details()?,
                groups: store.list_groups()?,
                workspaces: store.list_workspaces()?,
            })
        })
        .await
    }

    async fn profile(&self, id: ProfileId) -> Result<ConnectionProfile, AppError> {
        self.blocking(move |store| store.get_profile(id))
            .await?
            .ok_or(AppError::NotFound)
    }

    /// Creates (`id = None`) or updates a profile, and updates its saved
    /// secret in the OS credential store.
    pub async fn save_profile(
        &self,
        id: Option<ProfileId>,
        draft: ProfileDraft,
        secret: SecretUpdate,
    ) -> Result<ConnectionProfile, AppError> {
        self.save_profile_with_gateway(id, draft, secret, SecretUpdate::Keep)
            .await
    }

    /// As [`Services::save_profile`], and updates the saved password of the
    /// profile's RD Gateway (ADR 0024). That password is only kept while
    /// the gateway has its own credentials: it is deleted when the profile
    /// goes back to the session's credentials or drops its gateway, and
    /// `gateway_secret` is then ignored.
    pub async fn save_profile_with_gateway(
        &self,
        id: Option<ProfileId>,
        draft: ProfileDraft,
        secret: SecretUpdate,
        gateway_secret: SecretUpdate,
    ) -> Result<ConnectionProfile, AppError> {
        self.save_profile_with_details(id, draft, secret, gateway_secret, None)
            .await
    }

    /// Saves the profile and its local annotations in one database transaction.
    /// Passing `None` preserves existing annotations.
    pub async fn save_profile_with_details(
        &self,
        id: Option<ProfileId>,
        draft: ProfileDraft,
        secret: SecretUpdate,
        gateway_secret: SecretUpdate,
        details: Option<domain::ProfileDetails>,
    ) -> Result<ConnectionProfile, AppError> {
        if let Some(details) = &details {
            details.validate()?;
        }
        let now = OffsetDateTime::now_utc();
        let (mut profile, had_gateway_secret) = match id {
            Some(id) => {
                let mut profile = self.profile(id).await?;
                let had = gateway_has_own_credentials(&profile);
                draft.apply_to(&mut profile, now)?;
                (profile, had)
            }
            None => (draft.into_new_profile(now)?, false),
        };
        let key = secret_key(&profile);
        match secret {
            SecretUpdate::Keep => {}
            SecretUpdate::Set(secret) => {
                if let ConnectionOptions::Ftp(_) = &profile.options {
                    FtpOptions::validate_password(secret.expose())?;
                }
                self.credentials(move |c| c.set(key, &secret)).await?;
                profile.has_saved_secret = true;
            }
            SecretUpdate::Clear => {
                // The gateway's password is not the profile's secret.
                let id = profile.id;
                self.credentials(move |c| {
                    c.delete(CredentialKey::password(id))?;
                    c.delete(CredentialKey::key_passphrase(id))
                })
                .await?;
                profile.has_saved_secret = false;
            }
        }
        let gateway_key = CredentialKey::gateway_password(profile.id);
        if gateway_has_own_credentials(&profile) {
            match gateway_secret {
                SecretUpdate::Keep => {}
                SecretUpdate::Set(secret) => self.credentials(move |c| c.set(gateway_key, &secret)).await?,
                SecretUpdate::Clear => self.credentials(move |c| c.delete(gateway_key)).await?,
            }
        } else if had_gateway_secret {
            self.credentials(move |c| c.delete(gateway_key)).await?;
        }
        let saved = profile.clone();
        self.blocking(move |store| store.upsert_profile_with_details(&saved, details.as_ref()))
            .await?;
        info!(profile = %profile.id, "profile saved");
        Ok(profile)
    }

    /// Deletes every saved secret of a profile, its gateway's included.
    async fn forget_secrets(&self, id: ProfileId) -> Result<(), AppError> {
        self.credentials(move |c| {
            c.delete(CredentialKey::password(id))?;
            c.delete(CredentialKey::key_passphrase(id))?;
            c.delete(CredentialKey::gateway_password(id))
        })
        .await
    }

    /// Deletes a profile and its saved secrets. Open sessions keep running.
    pub async fn delete_profile(&self, id: ProfileId) -> Result<(), AppError> {
        if let Err(err) = self.forget_secrets(id).await {
            warn!(profile = %id, %err, "could not delete saved secrets");
        }
        self.blocking(move |store| store.delete_profile(id)).await
    }

    /// Creates or replaces a saved workspace (name and connections).
    /// Opening it later is an explicit action of the user; nothing connects
    /// when it is saved or when the application starts.
    pub async fn save_workspace(&self, workspace: SavedWorkspace) -> Result<(), AppError> {
        let id = workspace.id;
        self.blocking(move |store| store.upsert_workspace(&workspace))
            .await?;
        info!(workspace = %id, "workspace saved");
        Ok(())
    }

    /// Deletes a saved workspace (never its connections or sessions).
    pub async fn delete_workspace(&self, id: SavedWorkspaceId) -> Result<(), AppError> {
        self.blocking(move |store| store.delete_workspace(id)).await
    }

    /// Creates or renames a group.
    pub async fn save_group(&self, group: ConnectionGroup) -> Result<(), AppError> {
        self.blocking(move |store| store.upsert_group(&group)).await
    }

    /// Deletes a group (its profiles become ungrouped).
    pub async fn delete_group(&self, id: GroupId) -> Result<(), AppError> {
        self.blocking(move |store| store.delete_group(id)).await
    }

    /// Moves a profile to `group` (`None` = ungrouped). Open sessions are
    /// not affected. Fails with [`AppError::NotFound`] for an unknown
    /// profile or group.
    pub async fn move_profile_to_group(&self, id: ProfileId, group: Option<GroupId>) -> Result<(), AppError> {
        self.edit_profiles(
            vec![id],
            domain::ProfileBatchEdit {
                group_id: Some(group),
                ..Default::default()
            },
        )
        .await
    }

    // ----- connections ----------------------------------------------------

    /// Replaces the SSH agent used by agent profiles (the user's session
    /// agent, [`SystemAgent`], by default). Sessions created afterwards use
    /// it; meant for tests, which must not reach the user's real agent.
    pub fn set_ssh_agent(&self, agent: Arc<dyn AgentConnector>) {
        *self
            .inner
            .ssh_agent
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = agent;
    }

    /// Replaces the program of [`Services::open_local_terminal`] (the
    /// default shell by default); meant for tests, which must not start the
    /// user's login shell.
    pub fn set_quick_terminal_shell(&self, shell: LocalShell) {
        *self
            .inner
            .quick_shell
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = shell;
    }

    /// Shells found on this computer, for the profile editor (ADR 0025).
    /// Runs on a blocking thread (on Windows it runs `wsl.exe -l -q`, with
    /// a timeout).
    pub async fn detect_shells(&self) -> Vec<DetectedShell> {
        tokio::task::spawn_blocking(detect::detect_shells)
            .await
            .unwrap_or_default()
    }

    /// Opens a local terminal running the default shell, without saving
    /// anything (ADR 0025). The session's profile exists only in memory:
    /// it is not in the catalog, so it is never listed nor saved in a
    /// workspace. Never blocks: the program starts in the engine.
    pub fn open_local_terminal(&self) -> Result<SessionId, AppError> {
        let shell = self
            .inner
            .quick_shell
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        self.open_local_shell(shell)
    }

    /// Like [`Services::open_local_terminal`], with a shell picked by the
    /// user (one of [`Services::detect_shells`]).
    pub fn open_local_shell(&self, shell: LocalShell) -> Result<SessionId, AppError> {
        let mut draft = ProfileDraft::new(Protocol::Local);
        draft.name = "Local terminal".to_owned();
        draft.options = ConnectionOptions::Local(LocalTerminalOptions {
            shell,
            ..LocalTerminalOptions::default()
        });
        let profile = draft.into_new_profile(OffsetDateTime::now_utc())?;
        self.open_local(profile)
    }

    /// Opens a second local terminal like session `id` (same profile, so
    /// the same shell and working folder), saved or not. Fails with
    /// [`AppError::NotFound`] for an unknown session and
    /// [`AppError::Unsupported`] for a remote one.
    pub fn duplicate_local(&self, id: SessionId) -> Result<SessionId, AppError> {
        let profile = self
            .session_records()
            .get(&id)
            .map(|record| record.profile.clone())
            .ok_or(AppError::NotFound)?;
        if profile.protocol() != Protocol::Local {
            return Err(AppError::Unsupported("only local terminals are duplicated here"));
        }
        self.open_local(profile)
    }

    /// Opens the session of a local terminal profile (saved or not).
    fn open_local(&self, profile: ConnectionProfile) -> Result<SessionId, AppError> {
        let ConnectionOptions::Local(local) = &profile.options else {
            return Err(AppError::Internal);
        };
        let terminal = Arc::new(Mutex::new(TerminalEmulator::new(
            INITIAL_COLS,
            INITIAL_ROWS,
            local.scrollback_lines as usize,
        )));
        let signal = Arc::new(RenderSignal::default());
        let factory = LocalFactory {
            launch: LocalLaunch {
                shell: local.shell.clone(),
                working_dir: local.working_dir.as_ref().map(PathBuf::from),
            },
            terminal: Arc::clone(&terminal),
            signal: Arc::clone(&signal),
        };
        // Recorded before the first event of the session is handled.
        let mut records = self.session_records();
        let session = self.inner.sessions.open(OpenSession {
            profile_id: profile.id,
            title: profile.name.clone(),
            protocol: Protocol::Local,
            kind: SessionKind::Terminal,
            surface: SessionSurface::Terminal {
                terminal,
                signal,
                channels: None,
            },
            factory: Arc::new(factory),
        })?;
        records.insert(
            session,
            SessionRecord {
                profile,
                typed: Arc::default(),
                save_when_connected: false,
            },
        );
        Ok(session)
    }

    /// What must be asked before connecting to `id`.
    pub async fn credential_need(&self, id: ProfileId) -> Result<CredentialNeed, AppError> {
        let profile = self.profile(id).await?;
        let agent =
            matches!(&profile.options, ConnectionOptions::Ssh(ssh) if ssh.auth == SshAuthMethod::Agent);
        if agent || profile.protocol() == Protocol::Local {
            // The agent holds the keys, and a local terminal needs none:
            // nothing to ask, nothing to read from the credential store
            // (ADR 0020, ADR 0025).
            return Ok(CredentialNeed::None);
        }
        let saved = if profile.has_saved_secret {
            let key = secret_key(&profile);
            self.credentials(move |c| c.get(key))
                .await
                .ok()
                .flatten()
                .is_some()
        } else {
            false
        };
        Ok(match &profile.options {
            ConnectionOptions::Ssh(ssh) => match &ssh.auth {
                SshAuthMethod::Password if !saved => CredentialNeed::Password,
                SshAuthMethod::Password | SshAuthMethod::Agent => CredentialNeed::None,
                SshAuthMethod::PublicKey { key_path } => {
                    if saved {
                        CredentialNeed::None
                    } else {
                        let path = key_path.clone();
                        let encrypted = tokio::task::spawn_blocking(move || {
                            ssh_engine::private_key_needs_passphrase(&path)
                        })
                        .await
                        .map_err(|_| AppError::Internal)?;
                        // An unreadable key is reported by the engine with
                        // a precise message; do not ask for a passphrase.
                        if encrypted.unwrap_or(false) {
                            CredentialNeed::KeyPassphrase
                        } else {
                            CredentialNeed::None
                        }
                    }
                }
            },
            ConnectionOptions::Rdp(_) if profile.username.trim().is_empty() => {
                CredentialNeed::UsernameAndPassword
            }
            ConnectionOptions::Rdp(_) if !saved => CredentialNeed::Password,
            ConnectionOptions::Rdp(_) => CredentialNeed::None,
            // The user name is required by validation (ADR 0022).
            ConnectionOptions::Ftp(_) if !saved => CredentialNeed::Password,
            ConnectionOptions::Ftp(_) | ConnectionOptions::Local(_) => CredentialNeed::None,
        })
    }

    /// Opens a session for a profile: a terminal for SSH and local
    /// terminals, a remote desktop for RDP, a file explorer for FTP (its
    /// only session kind). Returns immediately once the session is created;
    /// progress arrives as session events.
    pub async fn connect(
        &self,
        id: ProfileId,
        credentials: ConnectCredentials,
    ) -> Result<SessionId, AppError> {
        self.open_session(id, credentials, false).await
    }

    /// Opens a file explorer session for a profile (ADR 0021): its own
    /// connection, with no shell, next to any terminal session of the same
    /// profile; closing one never touches the other. SSH (SFTP; the snapshot
    /// protocol stays SSH so host keys are shared with terminals) and FTP
    /// profiles. Credentials are asked exactly as for
    /// [`Services::connect`] ([`Services::credential_need`]).
    pub async fn open_files(
        &self,
        id: ProfileId,
        credentials: ConnectCredentials,
    ) -> Result<SessionId, AppError> {
        self.open_session(id, credentials, true).await
    }

    async fn open_session(
        &self,
        id: ProfileId,
        credentials: ConnectCredentials,
        files: bool,
    ) -> Result<SessionId, AppError> {
        let mut profile = self.profile(id).await?;
        if let ConnectionOptions::Local(_) = &profile.options {
            if files {
                return Err(AppError::Unsupported(
                    "the file explorer is not available for local terminals",
                ));
            }
            return self.open_local(profile);
        }
        let kind = match (&profile.options, files) {
            (ConnectionOptions::Ssh(_), false) => SessionKind::Terminal,
            (ConnectionOptions::Ssh(_), true) => SessionKind::Files,
            (ConnectionOptions::Rdp(_), false) => SessionKind::Desktop,
            (ConnectionOptions::Rdp(_), true) => {
                return Err(AppError::Unsupported(
                    "the file explorer is not available for remote desktop connections",
                ));
            }
            // FTP has no terminal: its only session is the explorer.
            (ConnectionOptions::Ftp(_), _) => SessionKind::Files,
            (ConnectionOptions::Local(_), _) => return Err(AppError::Internal),
        };
        if let (ConnectionOptions::Ftp(_), Some(secret)) = (&profile.options, &credentials.secret) {
            // Checked before anything is saved.
            FtpOptions::validate_password(secret.expose())?;
        }
        if let Some(secret) = credentials.secret.as_ref().filter(|_| credentials.remember) {
            let key = secret_key(&profile);
            let secret = secret.clone();
            self.credentials(move |c| c.set(key, &secret)).await?;
            if !profile.has_saved_secret {
                profile.has_saved_secret = true;
                self.blocking(move |store| store.set_has_saved_secret(id, true))
                    .await?;
            }
        }
        if let Some(username) = &credentials.username {
            let mut draft = profile.to_draft();
            draft.username.clone_from(username);
            draft.validate()?;
        }
        let typed = Arc::new(Mutex::new(TypedSecrets {
            username: credentials.username.filter(|u| !u.trim().is_empty()),
            secret: credentials.secret,
        }));
        let verifier = self.trust_verifier();
        let signal = Arc::new(RenderSignal::default());
        let (surface, factory): (SessionSurface, Arc<dyn protocol_api::EngineFactory>) =
            match &profile.options {
                ConnectionOptions::Ssh(ssh) => {
                    let (surface, ssh_surface) = if kind == SessionKind::Files {
                        let files = FileSlot::new();
                        (
                            SessionSurface::Files {
                                files: Arc::clone(&files),
                            },
                            SshSurface::Files { slot: files },
                        )
                    } else {
                        let terminal = Arc::new(Mutex::new(TerminalEmulator::new(
                            INITIAL_COLS,
                            INITIAL_ROWS,
                            ssh.scrollback_lines as usize,
                        )));
                        let channels = SshChannels::new();
                        (
                            SessionSurface::Terminal {
                                terminal: Arc::clone(&terminal),
                                signal: Arc::clone(&signal),
                                channels: Some(Arc::clone(&channels) as Arc<dyn protocol_api::ChannelOpener>),
                            },
                            SshSurface::Terminal {
                                terminal,
                                signal,
                                channels,
                            },
                        )
                    };
                    let factory = SshFactory {
                        profile_id: profile.id,
                        host: profile.host.clone(),
                        port: profile.port,
                        username: profile.username.clone(),
                        options: ssh.clone(),
                        use_saved_secret: profile.has_saved_secret,
                        typed: Arc::clone(&typed),
                        credentials: Arc::clone(&self.inner.credentials),
                        surface: Arc::new(ssh_surface),
                        verifier,
                        agent: Arc::clone(
                            &self
                                .inner
                                .ssh_agent
                                .lock()
                                .unwrap_or_else(PoisonError::into_inner),
                        ),
                    };
                    (surface, Arc::new(factory))
                }
                ConnectionOptions::Ftp(ftp) => {
                    let files = FileSlot::new();
                    let factory = FtpFactory {
                        profile_id: profile.id,
                        host: profile.host.clone(),
                        port: profile.port,
                        username: profile.username.clone(),
                        options: ftp.clone(),
                        use_saved_secret: profile.has_saved_secret,
                        typed: Arc::clone(&typed),
                        credentials: Arc::clone(&self.inner.credentials),
                        slot: Arc::clone(&files),
                        verifier,
                    };
                    (SessionSurface::Files { files }, Arc::new(factory))
                }
                ConnectionOptions::Local(_) => return Err(AppError::Internal),
                ConnectionOptions::Rdp(rdp) => {
                    if !rdp_engine::is_supported() {
                        return Err(AppError::Unsupported(
                            "this build does not include the RDP engine",
                        ));
                    }
                    let frame = Arc::new(Mutex::new(FrameBuffer::default()));
                    let factory = RdpFactory {
                        profile_id: profile.id,
                        host: profile.host.clone(),
                        port: profile.port,
                        username: profile.username.clone(),
                        options: rdp.clone(),
                        use_saved_secret: profile.has_saved_secret,
                        typed: Arc::clone(&typed),
                        credentials: Arc::clone(&self.inner.credentials),
                        frame: Arc::clone(&frame),
                        signal: Arc::clone(&signal),
                        verifier,
                        runtime: self.inner.runtime.clone(),
                        config_dir: self.inner.paths.freerdp_dir.clone(),
                    };
                    (SessionSurface::Frame { frame, signal }, Arc::new(factory))
                }
            };
        // Recorded before the first event of the session is handled.
        let mut records = self.session_records();
        let session = self.inner.sessions.open(OpenSession {
            profile_id: profile.id,
            title: profile.name.clone(),
            protocol: profile.protocol(),
            kind,
            surface,
            factory,
        })?;
        records.insert(
            session,
            SessionRecord {
                profile,
                typed,
                save_when_connected: false,
            },
        );
        Ok(session)
    }

    /// What to ask before connecting `session` again, when it failed and
    /// new credentials can help; `None` when an ordinary reconnection is
    /// the right action.
    ///
    /// * Password (RDP, SSH): the user name and the password. The server
    ///   does not tell a wrong password from an unknown user or a locked
    ///   account.
    /// * SSH key: the passphrase, only when the key could not be decrypted.
    ///   A key refused by the server stays refused whatever the passphrase.
    /// * SSH agent: nothing. There is nothing to type; the user fixes the
    ///   agent (or its keys) and reconnects.
    pub async fn credential_retry(&self, session: SessionId) -> Option<CredentialRetry> {
        let SessionStatus::Failed(failure) = self.inner.sessions.snapshot(session)?.status else {
            return None;
        };
        if !CredentialRetry::may_fix(failure.kind) {
            return None;
        }
        let (profile, username, can_use_saved) = {
            let records = self.session_records();
            let record = records.get(&session)?;
            let typed = record
                .typed
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .secret
                .is_some();
            let can_use_saved =
                failure.kind == FailureKind::Credentials && record.profile.has_saved_secret && !typed;
            (record.profile.clone(), record.username(), can_use_saved)
        };
        let key_path = match &profile.options {
            ConnectionOptions::Ssh(ssh) => match &ssh.auth {
                SshAuthMethod::PublicKey { key_path } => Some(key_path.clone()),
                SshAuthMethod::Password => None,
                SshAuthMethod::Agent => return None,
            },
            ConnectionOptions::Rdp(_) | ConnectionOptions::Ftp(_) => None,
            // Nothing to type for a local terminal.
            ConnectionOptions::Local(_) => return None,
        };
        let need = match key_path {
            None => CredentialNeed::UsernameAndPassword,
            Some(_) if failure.kind == FailureKind::Authentication => return None,
            Some(path) => {
                // Also `Credentials`: an unreadable or malformed key file.
                let encrypted =
                    tokio::task::spawn_blocking(move || ssh_engine::private_key_needs_passphrase(&path))
                        .await
                        .ok()?;
                if !encrypted.unwrap_or(false) {
                    return None;
                }
                CredentialNeed::KeyPassphrase
            }
        };
        Some(CredentialRetry {
            profile,
            need,
            username,
            failure,
            can_use_saved: can_use_saved && need == CredentialNeed::UsernameAndPassword,
        })
    }

    /// Reconnects a disconnected or failed session with the credentials the
    /// user just typed (explicit user action, ADR 0008). They replace those
    /// typed before and win over a saved secret for the rest of the
    /// session. With `remember`, the secret is saved in the OS credential
    /// store once the session is connected ([`AppEvent::SecretSaved`] or
    /// [`AppEvent::SecretNotSaved`]), never before.
    ///
    /// Never blocks. On error nothing is replaced nor saved.
    pub fn reconnect_with(
        &self,
        session: SessionId,
        credentials: ConnectCredentials,
    ) -> Result<(), AppError> {
        let mut records = self.session_records();
        let record = records.get_mut(&session).ok_or(AppError::NotFound)?;
        let Some(secret) = credentials.secret.filter(|s| !s.is_empty()) else {
            // Without a secret, the refused one would be sent again.
            return Err(AppError::NeedsCredentials(CredentialNeed::Password));
        };
        if let ConnectionOptions::Ftp(_) = &record.profile.options {
            FtpOptions::validate_password(secret.expose())?;
        }
        let username = credentials.username.filter(|u| !u.trim().is_empty());
        if let Some(username) = &username {
            let mut draft = record.profile.to_draft();
            draft.username.clone_from(username);
            draft.validate()?;
        }
        {
            // Held until the reconnection is accepted: the engine factory
            // cannot read the new credentials otherwise.
            let mut typed = record.typed.lock().unwrap_or_else(PoisonError::into_inner);
            let username = username.or_else(|| typed.username.clone());
            let previous = std::mem::replace(
                &mut *typed,
                TypedSecrets {
                    username,
                    secret: Some(secret),
                },
            );
            if let Err(err) = self.inner.sessions.reconnect(session) {
                *typed = previous;
                return Err(err.into());
            }
        }
        record.save_when_connected = credentials.remember;
        Ok(())
    }

    /// The trust verifier handed to engines: it checks the known hosts and
    /// asks the user through [`AppEvent::TrustPrompt`].
    pub fn trust_verifier(&self) -> Arc<dyn protocol_api::TrustVerifier> {
        Arc::new(TrustHandle(Arc::clone(&self.inner.trust)))
    }

    /// Answers a trust prompt.
    pub fn resolve_prompt(&self, id: PromptId, decision: TrustDecision) {
        self.inner.trust.resolve(id, decision);
    }

    /// Trusted server identities.
    pub async fn known_hosts(&self) -> Result<Vec<KnownHost>, AppError> {
        self.blocking(|store| store.list_known_hosts()).await
    }

    /// Forgets the trusted identities of a host.
    pub async fn forget_known_host(
        &self,
        protocol: Protocol,
        host: String,
        port: u16,
    ) -> Result<(), AppError> {
        self.blocking(move |store| store.delete_known_host(protocol, &host, port))
            .await
    }

    // ----- import / export --------------------------------------------------

    /// Validate selected external files without writing to the catalog or
    /// reading any saved credentials.
    pub async fn preview_bulk_import(&self, paths: Vec<PathBuf>) -> Result<BulkPreview, AppError> {
        let catalog = self.blocking(|store| store.list_profiles()).await?;
        tokio::task::spawn_blocking(move || bulk::preview(&paths, &catalog))
            .await
            .map_err(|_| AppError::Internal)?
            .map_err(AppError::from)
    }

    /// Insert the approved preview atomically. Returns the number inserted,
    /// excluding endpoints added by another window after the preview.
    pub async fn import_bulk(&self, preview: BulkPreview) -> Result<usize, AppError> {
        self.blocking(move |store| {
            let profiles = preview.into_profiles(&store.list_profiles()?);
            store.insert_profiles(&profiles)?;
            Ok(profiles.len())
        })
        .await
    }

    /// Writes every profile and group to `path` as an archive encrypted
    /// with `password` (ADR 0023). With `include_secrets`, the saved
    /// passwords and passphrases (RD Gateway passwords included, ADR 0024)
    /// are read from the credential store and included; otherwise the
    /// archive holds no secret.
    pub async fn export_archive(
        &self,
        path: PathBuf,
        password: SecretString,
        include_secrets: bool,
    ) -> Result<ExportReport, AppError> {
        let catalog = self.load().await?;
        let mut secrets = ArchiveSecrets::default();
        if include_secrets {
            let keys: Vec<_> = catalog
                .profiles
                .iter()
                .filter(|p| p.has_saved_secret)
                .map(|p| (p.id, secret_key(p)))
                .collect();
            let gateway_keys: Vec<_> = catalog
                .profiles
                .iter()
                .filter(|p| gateway_has_own_credentials(p))
                .map(|p| (p.id, CredentialKey::gateway_password(p.id)))
                .collect();
            secrets = self
                .credentials(move |c| {
                    let read = |keys: Vec<(ProfileId, CredentialKey)>| {
                        let mut found = Vec::new();
                        for (id, key) in keys {
                            if let Some(secret) = c.get(key)? {
                                found.push((id, secret));
                            }
                        }
                        Ok(found)
                    };
                    Ok(ArchiveSecrets {
                        profile: read(keys)?,
                        gateway: read(gateway_keys)?,
                    })
                })
                .await?;
        }
        let report = ExportReport {
            profiles: catalog.profiles.len(),
            secrets: secrets.len(),
        };
        // Key derivation takes a noticeable time and memory.
        let bytes = tokio::task::spawn_blocking(move || {
            archive::seal(&catalog.profiles, &catalog.groups, &secrets, &password)
        })
        .await
        .map_err(|_| AppError::Internal)??;
        tokio::fs::write(&path, bytes)
            .await
            .map_err(|e| AppError::Io(e.kind()))?;
        info!(
            profiles = report.profiles,
            secrets = report.secrets,
            "connections exported"
        );
        Ok(report)
    }

    /// Imports profiles from `path`: an encrypted archive (opened with
    /// `password`, its secrets saved in the credential store) or a JSON
    /// export without secrets.
    pub async fn import_from(
        &self,
        path: PathBuf,
        password: Option<SecretString>,
    ) -> Result<ImportReport, AppError> {
        let meta = tokio::fs::metadata(&path)
            .await
            .map_err(|e| AppError::Io(e.kind()))?;
        let limit = import_export::MAX_IMPORT_BYTES.max(archive::MAX_ARCHIVE_BYTES);
        if meta.len() > limit as u64 {
            return Err(ImportError::TooLarge.into());
        }
        let bytes = tokio::fs::read(&path).await.map_err(|e| AppError::Io(e.kind()))?;
        let catalog = self.load().await?;
        let existing_profiles: HashSet<_> = catalog.profiles.iter().map(|p| p.id).collect();
        let existing_groups: HashSet<_> = catalog.groups.iter().map(|g| g.id).collect();
        let now = OffsetDateTime::now_utc();
        let (
            mut plan,
            ArchiveSecrets {
                profile: secrets,
                gateway: gateway_secrets,
            },
        ) = if archive::is_archive(&bytes) {
            let password = password.ok_or(ImportError::PasswordRequired)?;
            tokio::task::spawn_blocking(move || {
                import_export::plan_archive(&bytes, &password, &existing_profiles, &existing_groups, now)
            })
            .await
            .map_err(|_| AppError::Internal)??
        } else {
            let plan = import_export::plan_import(&bytes, &existing_profiles, &existing_groups, now)?;
            (plan, ArchiveSecrets::default())
        };

        // Secrets go to the credential store before the profiles are
        // written, so that a profile is only marked as having one once it
        // is stored. A secret whose profile was not imported is dropped.
        let mut pending = Vec::new();
        let mut secrets_not_saved = 0;
        for (file_id, secret) in secrets {
            let Some(index) = plan.file_ids.iter().position(|id| *id == file_id) else {
                continue;
            };
            let profile = &plan.profiles[index];
            // A local terminal never has a secret (ADR 0025): a planted one
            // is dropped.
            if let ConnectionOptions::Local(_) = &profile.options {
                continue;
            }
            if let ConnectionOptions::Ftp(_) = &profile.options
                && FtpOptions::validate_password(secret.expose()).is_err()
            {
                secrets_not_saved += 1;
                continue;
            }
            pending.push((index, secret_key(profile), secret));
        }
        // A gateway password is kept only for a gateway with its own
        // credentials, as the file states them (ADR 0024).
        let mut pending_gateway = Vec::new();
        for (file_id, secret) in gateway_secrets {
            let Some(index) = plan.file_ids.iter().position(|id| *id == file_id) else {
                continue;
            };
            let profile = &plan.profiles[index];
            if gateway_has_own_credentials(profile) {
                pending_gateway.push((index, CredentialKey::gateway_password(profile.id), secret));
            }
        }
        let (outcomes, gateway_outcomes) = self
            .credentials(move |c| {
                let save = |pending: Vec<(usize, CredentialKey, SecretString)>| {
                    pending
                        .into_iter()
                        .map(|(index, key, secret)| (index, c.set(key, &secret).is_ok()))
                        .collect::<Vec<_>>()
                };
                Ok((save(pending), save(pending_gateway)))
            })
            .await?;
        let mut saved = 0;
        for (index, ok) in outcomes {
            if ok {
                plan.profiles[index].has_saved_secret = true;
                saved += 1;
            } else {
                secrets_not_saved += 1;
            }
        }
        let mut with_secret: HashSet<ProfileId> = HashSet::new();
        for (index, ok) in gateway_outcomes {
            if ok {
                with_secret.insert(plan.profiles[index].id);
                saved += 1;
            } else {
                secrets_not_saved += 1;
            }
        }
        let report = ImportReport {
            secrets: saved,
            secrets_not_saved,
            imported: plan.profiles.len(),
            groups: plan.groups.len(),
            renamed_ids: plan.renamed_ids,
            rejected: plan
                .rejected
                .iter()
                .map(|r| (r.index, r.reason.clone()))
                .collect(),
        };
        with_secret.extend(plan.profiles.iter().filter(|p| p.has_saved_secret).map(|p| p.id));
        let stored = self
            .blocking(move |store| {
                for group in &plan.groups {
                    store.upsert_group(group)?;
                }
                for profile in &plan.profiles {
                    store.upsert_profile(profile)?;
                }
                Ok(())
            })
            .await;
        if let Err(err) = stored {
            // No secret is left behind for a profile that was not stored;
            // the profiles stored before the failure keep theirs.
            let kept: HashSet<ProfileId> = match self.load().await {
                Ok(catalog) => catalog.profiles.iter().map(|p| p.id).collect(),
                Err(_) => HashSet::new(),
            };
            for id in with_secret.into_iter().filter(|id| !kept.contains(id)) {
                if let Err(err) = self.forget_secrets(id).await {
                    warn!(profile = %id, %err, "could not delete an imported secret");
                }
            }
            return Err(err);
        }
        info!(
            imported = report.imported,
            rejected = report.rejected.len(),
            secrets = report.secrets,
            "profiles imported"
        );
        Ok(report)
    }

    // ----- SFTP -------------------------------------------------------------

    async fn sftp_client(&self, session: SessionId) -> Result<Arc<SftpClient>, AppError> {
        let mut cache = self.inner.sftp.lock().await;
        if let Some(client) = cache.get(&session) {
            return Ok(Arc::clone(client));
        }
        let Some(SessionSurface::Terminal {
            channels: Some(channels),
            ..
        }) = self.inner.sessions.surface(session)
        else {
            return Err(AppError::Unsupported("SFTP is only available for SSH sessions"));
        };
        let stream = channels
            .open_subsystem("sftp")
            .await
            .map_err(|msg| AppError::Sftp(SftpError::Protocol(msg)))?;
        let client = Arc::new(SftpClient::connect(stream).await?);
        cache.insert(session, Arc::clone(&client));
        Ok(client)
    }

    async fn drop_sftp(&self, session: SessionId) {
        self.inner.sftp.lock().await.remove(&session);
    }

    fn progress_reporter(
        &self,
        session: SessionId,
        id: TransferId,
    ) -> impl FnMut(sftp_engine::Progress) + Send + use<> {
        let events = self.inner.app_events.clone();
        // Announces the end of the transfer when the reporter is dropped,
        // whatever the outcome, so that a failed transfer does not leave
        // its progress on screen.
        let ended = TransferEndGuard {
            events: events.clone(),
            id,
        };
        let mut last_report = 0u64;
        move |progress: sftp_engine::Progress| {
            let _ = &ended;
            // Throttle to one event per MiB (and the final one).
            // `done` goes back to zero when a file has to be sent again.
            if progress.done.abs_diff(last_report) >= 1024 * 1024 || Some(progress.done) == progress.total {
                last_report = progress.done;
                let _ = events.try_send(AppEvent::TransferProgress {
                    session,
                    id,
                    done: progress.done,
                    total: progress.total,
                });
            }
        }
    }

    /// Allocates a transfer identifier (for progress events).
    pub fn new_transfer_id(&self) -> TransferId {
        self.inner.transfers.new_id()
    }

    /// Downloads `remote_dir/name` into the downloads directory.
    pub async fn sftp_download(
        &self,
        session: SessionId,
        transfer: TransferId,
        remote_dir: String,
        name: String,
    ) -> Result<PathBuf, AppError> {
        let client = self.sftp_client(session).await?;
        let dir = self.inner.paths.downloads_dir.clone();
        tokio::fs::create_dir_all(&dir)
            .await
            .map_err(|e| AppError::Io(e.kind()))?;
        let cancel = self.inner.shutdown.child_token();
        Ok(client
            .download(
                &remote_dir,
                &name,
                &dir,
                &cancel,
                self.progress_reporter(session, transfer),
            )
            .await?)
    }

    /// Uploads a local file into `remote_dir`.
    pub async fn sftp_upload(
        &self,
        session: SessionId,
        transfer: TransferId,
        local: PathBuf,
        remote_dir: String,
    ) -> Result<String, AppError> {
        let client = self.sftp_client(session).await?;
        let cancel = self.inner.shutdown.child_token();
        Ok(client
            .upload(
                Path::new(&local),
                &remote_dir,
                &cancel,
                self.progress_reporter(session, transfer),
            )
            .await?)
    }

    /// Uploads several local files (for example dropped from the OS file
    /// explorer) into `remote_dir`, one after the other. Folders are
    /// skipped and existing remote names are never overwritten; see
    /// [`SftpClient::upload_many`]. Each file gets its own transfer
    /// identifier for progress events.
    pub async fn sftp_upload_files(
        &self,
        session: SessionId,
        locals: Vec<PathBuf>,
        remote_dir: String,
    ) -> Result<Vec<UploadOutcome>, AppError> {
        if locals.len() > MAX_UPLOAD_BATCH {
            return Err(SftpError::TooManyFiles.into());
        }
        let client = self.sftp_client(session).await?;
        let cancel = self.inner.shutdown.child_token();
        let mut reporters: Vec<_> = locals
            .iter()
            .map(|_| self.progress_reporter(session, self.new_transfer_id()))
            .collect();
        let result = client
            .upload_many(&locals, &remote_dir, &cancel, |index, progress| {
                if let Some(report) = reporters.get_mut(index) {
                    report(progress);
                }
            })
            .await;
        self.forget_broken_sftp(session, result).await
    }

    /// Drops the cached SFTP client after a protocol or connection error,
    /// so that the next operation opens a fresh SFTP channel.
    async fn forget_broken_sftp<T>(
        &self,
        session: SessionId,
        result: Result<T, SftpError>,
    ) -> Result<T, AppError> {
        if matches!(result, Err(SftpError::Protocol(_))) {
            self.drop_sftp(session).await;
        }
        Ok(result?)
    }

    // ----- files sessions (ADR 0021) ----------------------------------------

    /// The remote file system of a session: the slot of a files session,
    /// or the SFTP channel of a terminal session (side panel).
    async fn remote_fs(&self, session: SessionId) -> Result<Arc<dyn RemoteFs>, AppError> {
        match self.inner.sessions.surface(session) {
            Some(SessionSurface::Files { files, .. }) => files.get().ok_or(SftpError::NotConnected.into()),
            Some(SessionSurface::Terminal {
                channels: Some(_), ..
            }) => {
                let client: Arc<dyn RemoteFs> = self.sftp_client(session).await?;
                Ok(client)
            }
            Some(_) => Err(AppError::Unsupported("this session has no remote files")),
            None => Err(AppError::NotFound),
        }
    }

    /// Lists a remote directory (the home directory when `path` is `None`).
    pub async fn files_list(&self, session: SessionId, path: Option<String>) -> Result<Listing, AppError> {
        let fs = self.remote_fs(session).await?;
        let path = match path {
            Some(path) => path,
            None => {
                let result = fs.home().await;
                self.forget_broken_sftp(session, result).await?
            }
        };
        let result = fs.list(&path).await;
        self.forget_broken_sftp(session, result).await
    }

    /// Creates the folder `dir/name` (never replaces an existing entry).
    /// Returns the new remote path.
    pub async fn files_create_dir(
        &self,
        session: SessionId,
        dir: String,
        name: String,
    ) -> Result<String, AppError> {
        validate_new_name(&name).map_err(SftpError::InvalidName)?;
        let fs = self.remote_fs(session).await?;
        let result = fs.create_dir(&dir, &name).await;
        self.forget_broken_sftp(session, result).await
    }

    /// Renames `dir/from` to `dir/to` within the same directory (never
    /// replaces an existing entry). Returns the new remote path.
    pub async fn files_rename(
        &self,
        session: SessionId,
        dir: String,
        from: String,
        to: String,
    ) -> Result<String, AppError> {
        validate_new_name(&to).map_err(SftpError::InvalidName)?;
        if !is_safe_name(&from) {
            return Err(SftpError::UnsafeName.into());
        }
        let fs = self.remote_fs(session).await?;
        let result = fs.rename(&dir, &from, &to).await;
        self.forget_broken_sftp(session, result).await
    }

    /// Deletes the file `dir/name`, or the folder `dir/name` when `is_dir`
    /// is set. Only empty folders are deleted (no recursive delete).
    pub async fn files_remove(
        &self,
        session: SessionId,
        dir: String,
        name: String,
        is_dir: bool,
    ) -> Result<(), AppError> {
        if !is_safe_name(&name) {
            return Err(SftpError::UnsafeName.into());
        }
        let fs = self.remote_fs(session).await?;
        let result = if is_dir {
            fs.remove_empty_dir(&dir, &name).await
        } else {
            fs.remove_file(&dir, &name).await
        };
        self.forget_broken_sftp(session, result).await
    }

    // ----- transfer queue (ADR 0021) -----------------------------------------

    /// The file system of a connected session and how many transfers it
    /// runs at a time.
    async fn transfer_target(&self, session: SessionId) -> Result<(Arc<dyn RemoteFs>, usize), AppError> {
        let snapshot = self.inner.sessions.snapshot(session).ok_or(AppError::NotFound)?;
        if snapshot.status != SessionStatus::Connected {
            return Err(SftpError::NotConnected.into());
        }
        let fs = self.remote_fs(session).await?;
        Ok((fs, transfer_concurrency(snapshot.protocol)))
    }

    /// Queues transfers, then cancels them at once if the session stopped
    /// meanwhile (its stop may have been handled before they were queued).
    async fn enqueue(
        &self,
        session: SessionId,
        fs: Arc<dyn RemoteFs>,
        concurrency: usize,
        transfers: Vec<NewTransfer>,
    ) -> Result<Vec<TransferId>, AppError> {
        let ids = self
            .inner
            .transfers
            .enqueue(session, fs, concurrency, transfers)
            .await
            .map_err(|_| AppError::QueueFull)?;
        let active = self
            .inner
            .sessions
            .snapshot(session)
            .is_some_and(|s| s.status.is_active());
        if !active {
            self.inner.transfers.cancel_session(session).await;
        }
        Ok(ids)
    }

    /// Queues the upload of local files and folders (absolute paths) into
    /// the remote folder `remote_dir`, one transfer per path. Folders are
    /// uploaded with their content within the ADR 0021 limits; an existing
    /// remote name is never overwritten. Refused as a whole with
    /// [`AppError::QueueFull`] when the session would hold more than
    /// [`MAX_QUEUED_TRANSFERS`] unfinished transfers. Progress and outcome
    /// arrive as [`AppEvent`]s.
    pub async fn enqueue_upload(
        &self,
        session: SessionId,
        local_paths: Vec<PathBuf>,
        remote_dir: String,
    ) -> Result<Vec<TransferId>, AppError> {
        check_remote_dir(&remote_dir)?;
        if local_paths.is_empty() {
            return Ok(Vec::new());
        }
        if local_paths.len() > MAX_QUEUED_TRANSFERS {
            return Err(AppError::QueueFull);
        }
        if local_paths.iter().any(|path| !path.is_absolute()) {
            return Err(AppError::Io(std::io::ErrorKind::InvalidInput));
        }
        let (fs, concurrency) = self.transfer_target(session).await?;
        let mut transfers = Vec::with_capacity(local_paths.len());
        for local in local_paths {
            // Not followed: a link is uploaded as the file it points to,
            // never as a folder. A path that cannot be read fails when its
            // turn comes, without holding back the others.
            let metadata = tokio::fs::symlink_metadata(&local).await.ok();
            let is_dir = metadata.as_ref().is_some_and(std::fs::Metadata::is_dir);
            let total = metadata.filter(std::fs::Metadata::is_file).map(|m| m.len());
            transfers.push(NewTransfer {
                name: display_name(&local),
                is_dir,
                total,
                job: TransferJob::Upload {
                    local,
                    remote_dir: remote_dir.clone(),
                },
            });
        }
        self.enqueue(session, fs, concurrency, transfers).await
    }

    /// Queues the download of the entries `names` of the remote folder
    /// `remote_dir` into the local folder `local_dir` (absolute, existing),
    /// one transfer per name. The folder is listed first: an unknown name
    /// refuses the whole call ([`AppError::NotFound`]). Folders are
    /// downloaded with their content within the ADR 0021 limits; a local
    /// file is never overwritten (a free name is picked). Refused as a
    /// whole with [`AppError::QueueFull`] when the session would hold more
    /// than [`MAX_QUEUED_TRANSFERS`] unfinished transfers.
    pub async fn enqueue_download(
        &self,
        session: SessionId,
        remote_dir: String,
        names: Vec<String>,
        local_dir: PathBuf,
    ) -> Result<Vec<TransferId>, AppError> {
        check_remote_dir(&remote_dir)?;
        if names.is_empty() {
            return Ok(Vec::new());
        }
        if names.len() > MAX_QUEUED_TRANSFERS {
            return Err(AppError::QueueFull);
        }
        if !names.iter().all(|name| is_safe_name(name)) {
            return Err(SftpError::UnsafeName.into());
        }
        if !local_dir.is_absolute() {
            return Err(AppError::Io(std::io::ErrorKind::InvalidInput));
        }
        let metadata = tokio::fs::metadata(&local_dir)
            .await
            .map_err(|e| AppError::Io(e.kind()))?;
        if !metadata.is_dir() {
            return Err(SftpError::WrongType.into());
        }
        let (fs, concurrency) = self.transfer_target(session).await?;
        let result = fs.list(&remote_dir).await;
        let listing = self.forget_broken_sftp(session, result).await?;
        let mut transfers = Vec::with_capacity(names.len());
        for name in names {
            let entry = listing
                .entries
                .iter()
                .find(|entry| entry.name == name)
                .ok_or(AppError::NotFound)?;
            let is_dir = entry.is_dir && !entry.is_symlink;
            transfers.push(NewTransfer {
                name,
                is_dir,
                total: (!is_dir).then_some(entry.size),
                job: TransferJob::Download {
                    remote_dir: listing.path.clone(),
                    entry: entry.clone(),
                    local_dir: local_dir.clone(),
                },
            });
        }
        self.enqueue(session, fs, concurrency, transfers).await
    }

    /// Cancels a queued or running transfer. Returns `false` when it is
    /// unknown or already finished.
    pub async fn cancel_transfer(&self, id: TransferId) -> bool {
        self.inner.transfers.cancel(id).await
    }

    /// Unfinished transfers of a session: running ones first, then queued
    /// ones in queue order. Cheap; may be called from the UI thread.
    pub fn transfers_of(&self, session: SessionId) -> Vec<TransferInfo> {
        self.inner.transfers.of(session)
    }

    // ----- local pane (ADR 0021) ---------------------------------------------

    /// Starting folder of the explorer's local pane: the downloads folder,
    /// created when missing.
    pub async fn local_home(&self) -> Result<PathBuf, AppError> {
        let dir = self.inner.paths.downloads_dir.clone();
        tokio::fs::create_dir_all(&dir)
            .await
            .map_err(|e| AppError::Io(e.kind()))?;
        Ok(dir)
    }

    /// Lists a local folder (absolute path) on a blocking thread, bounded
    /// to [`MAX_LOCAL_ENTRIES`] entries.
    pub async fn list_local(&self, dir: PathBuf) -> Result<LocalListing, AppError> {
        tokio::task::spawn_blocking(move || local_fs::list_dir(&dir, MAX_LOCAL_ENTRIES))
            .await
            .map_err(|_| AppError::Internal)?
            .map_err(AppError::from)
    }

    /// Creates the local folder `dir/name` with the remote name rules;
    /// never replaces an existing entry. Returns its path.
    pub async fn create_local_dir(&self, dir: PathBuf, name: String) -> Result<PathBuf, AppError> {
        tokio::task::spawn_blocking(move || local_fs::create_dir(&dir, &name))
            .await
            .map_err(|_| AppError::Internal)?
            .map_err(AppError::from)
    }

    /// Default download directory.
    pub fn downloads_dir(&self) -> &Path {
        &self.inner.paths.downloads_dir
    }

    // ----- shutdown ---------------------------------------------------------

    /// Cancels transfers and closes every session (bounded wait).
    pub async fn shutdown(&self, timeout: Duration) -> bool {
        self.inner.shutdown.cancel();
        self.inner.sftp.lock().await.clear();
        self.inner.sessions.shutdown(timeout).await
    }
}

/// Whether a secret used by a session opened with `then`, for `username`,
/// fits the connection as it is `now`: same server, account and key file.
fn same_login(now: &ConnectionProfile, then: &ConnectionProfile, username: &str) -> bool {
    let same_account = match (&now.options, &then.options) {
        // Includes the key file: a passphrase belongs to it.
        (ConnectionOptions::Ssh(now), ConnectionOptions::Ssh(then)) => now.auth == then.auth,
        (ConnectionOptions::Rdp(now), ConnectionOptions::Rdp(then)) => now.domain == then.domain,
        // The account is the server and the user name; the TLS mode does
        // not change which account a password belongs to.
        (ConnectionOptions::Ftp(_), ConnectionOptions::Ftp(_)) => true,
        _ => false,
    };
    same_account
        && now.host == then.host
        && now.port == then.port
        // Without a user name, the profile asks for it each time.
        && (now.username.trim().is_empty() || now.username.trim() == username.trim())
}

/// Transfers a files session runs at a time (ADR 0021): two on SFTP, one
/// on FTP (a single control connection).
fn transfer_concurrency(protocol: Protocol) -> usize {
    match protocol {
        Protocol::Ssh => 2,
        // A single transfer connection (ADR 0022).
        Protocol::Ftp => 1,
        // No file system: never reached.
        Protocol::Rdp | Protocol::Local => 1,
    }
}

/// Name of a local file for display: its last component, control
/// characters replaced.
fn display_name(path: &Path) -> String {
    path.file_name()
        .map(|name| {
            name.to_string_lossy()
                .chars()
                .map(|c| if c.is_control() { '\u{fffd}' } else { c })
                .collect()
        })
        .unwrap_or_default()
}

/// Whether the profile's RD Gateway has its own credentials (a gateway
/// password may be saved for it).
fn gateway_has_own_credentials(profile: &ConnectionProfile) -> bool {
    matches!(&profile.options, ConnectionOptions::Rdp(rdp) if rdp.gateway_has_own_credentials())
}

/// Where the secret of a profile is stored: the key passphrase for SSH key
/// files, the password otherwise (FTP reuses `profile:<id>:password`).
fn secret_key(profile: &ConnectionProfile) -> CredentialKey {
    match &profile.options {
        ConnectionOptions::Ssh(ssh) => match ssh.auth {
            SshAuthMethod::PublicKey { .. } => CredentialKey::key_passphrase(profile.id),
            SshAuthMethod::Password | SshAuthMethod::Agent => CredentialKey::password(profile.id),
        },
        // A local terminal has no secret: never read.
        ConnectionOptions::Rdp(_) | ConnectionOptions::Ftp(_) | ConnectionOptions::Local(_) => {
            CredentialKey::password(profile.id)
        }
    }
}

#[cfg(test)]
mod tests;
