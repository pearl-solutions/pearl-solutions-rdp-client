//! Application services used by the presentation layer.
//!
//! Every method that touches storage, the credential store, the file system
//! or the network is `async` and must be run on the Tokio runtime (never on
//! the UI thread). Blocking work goes through `spawn_blocking`.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use credentials::{CredentialError, CredentialKey, CredentialStore};
use domain::{
    ConnectionGroup, ConnectionOptions, ConnectionProfile, FailureKind, GroupId, ProfileDraft, ProfileId,
    Protocol, SavedWorkspace, SavedWorkspaceId, SecretString, SessionFailure, SessionId, SessionStatus,
    SshAuthMethod, ValidationError,
};
use protocol_api::{FrameBuffer, RenderSignal, SessionSurface};
use session_manager::{
    ManagerError, OpenSession, SESSION_EVENT_CAPACITY, SessionEvent, SessionManager, SessionManagerConfig,
};
use sftp_engine::{
    Listing, MAX_UPLOAD_BATCH, SftpClient, SftpError, UploadOutcome, is_safe_name, validate_new_name,
};
use ssh_engine::SshChannels;
use storage::{KnownHost, StorageError, Store};
use terminal_engine::TerminalEmulator;
use time::OffsetDateTime;
use tokio::runtime::Handle;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};

use crate::config::AppConfig;
use crate::events::{APP_EVENT_CAPACITY, AppEvent, TransferId};
use crate::factories::{RdpFactory, SshFactory, TypedSecrets};
use crate::import_export::{self, ImportError};
use crate::trust::{PromptId, TrustDecision, TrustHandle, TrustService};
use crate::updates::UpdateService;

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
    /// SFTP error.
    #[error("{0}")]
    Sftp(#[from] SftpError),
    /// Feature not available.
    #[error("{0}")]
    Unsupported(&'static str),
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
    next_transfer: AtomicU64,
    shutdown: CancellationToken,
    updates: UpdateService,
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
                next_transfer: AtomicU64::new(1),
                shutdown: CancellationToken::new(),
                updates: UpdateService::new(config.updates.check_at_startup),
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
            SessionEvent::StatusChanged { id, status } if !status.is_active() => {
                self.inner.sftp.lock().await.remove(id);
            }
            SessionEvent::Removed { id } => {
                self.inner.sftp.lock().await.remove(id);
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
            Ok(Catalog {
                profiles: store.list_profiles()?,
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
        let now = OffsetDateTime::now_utc();
        let mut profile = match id {
            Some(id) => {
                let mut profile = self.profile(id).await?;
                draft.apply_to(&mut profile, now)?;
                profile
            }
            None => draft.into_new_profile(now)?,
        };
        let key = secret_key(&profile);
        match secret {
            SecretUpdate::Keep => {}
            SecretUpdate::Set(secret) => {
                self.credentials(move |c| c.set(key, &secret)).await?;
                profile.has_saved_secret = true;
            }
            SecretUpdate::Clear => {
                self.forget_secrets(profile.id).await?;
                profile.has_saved_secret = false;
            }
        }
        let saved = profile.clone();
        self.blocking(move |store| store.upsert_profile(&saved)).await?;
        info!(profile = %profile.id, "profile saved");
        Ok(profile)
    }

    async fn forget_secrets(&self, id: ProfileId) -> Result<(), AppError> {
        self.credentials(move |c| {
            c.delete(CredentialKey::password(id))?;
            c.delete(CredentialKey::key_passphrase(id))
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
        let mut profile = self.profile(id).await?;
        if profile.group_id == group {
            return Ok(());
        }
        profile.group_id = group;
        profile.updated_at = OffsetDateTime::now_utc();
        let moved = self
            .blocking(move |store| {
                if let Some(group) = group
                    && !store.list_groups()?.iter().any(|g| g.id == group)
                {
                    return Ok(false);
                }
                store.upsert_profile(&profile)?;
                Ok(true)
            })
            .await?;
        if moved { Ok(()) } else { Err(AppError::NotFound) }
    }

    // ----- connections ----------------------------------------------------

    /// What must be asked before connecting to `id`.
    pub async fn credential_need(&self, id: ProfileId) -> Result<CredentialNeed, AppError> {
        let profile = self.profile(id).await?;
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
                SshAuthMethod::Password => CredentialNeed::None,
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
        })
    }

    /// Opens a session for a profile. Returns immediately once the session
    /// is created; progress arrives as session events.
    pub async fn connect(
        &self,
        id: ProfileId,
        credentials: ConnectCredentials,
    ) -> Result<SessionId, AppError> {
        let mut profile = self.profile(id).await?;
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
        let verifier: Arc<dyn protocol_api::TrustVerifier> =
            Arc::new(TrustHandle(Arc::clone(&self.inner.trust)));
        let signal = Arc::new(RenderSignal::default());
        let (surface, factory): (SessionSurface, Arc<dyn protocol_api::EngineFactory>) =
            match &profile.options {
                ConnectionOptions::Ssh(ssh) => {
                    let terminal = Arc::new(Mutex::new(TerminalEmulator::new(
                        INITIAL_COLS,
                        INITIAL_ROWS,
                        ssh.scrollback_lines as usize,
                    )));
                    let channels = SshChannels::new();
                    let factory = SshFactory {
                        profile_id: profile.id,
                        host: profile.host.clone(),
                        port: profile.port,
                        username: profile.username.clone(),
                        options: ssh.clone(),
                        use_saved_secret: profile.has_saved_secret,
                        typed: Arc::clone(&typed),
                        credentials: Arc::clone(&self.inner.credentials),
                        terminal: Arc::clone(&terminal),
                        signal: Arc::clone(&signal),
                        verifier,
                        channels: Arc::clone(&channels),
                    };
                    (
                        SessionSurface::Terminal {
                            terminal,
                            signal,
                            channels: Some(channels),
                        },
                        Arc::new(factory),
                    )
                }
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
            },
            ConnectionOptions::Rdp(_) => None,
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

    /// Exports every profile and group (never secrets) to `path`.
    pub async fn export_to(&self, path: PathBuf) -> Result<usize, AppError> {
        let catalog = self.load().await?;
        let json =
            import_export::export(&catalog.profiles, &catalog.groups).map_err(|_| AppError::Internal)?;
        tokio::fs::write(&path, json)
            .await
            .map_err(|e| AppError::Io(e.kind()))?;
        Ok(catalog.profiles.len())
    }

    /// Imports profiles from `path`.
    pub async fn import_from(&self, path: PathBuf) -> Result<ImportReport, AppError> {
        let meta = tokio::fs::metadata(&path)
            .await
            .map_err(|e| AppError::Io(e.kind()))?;
        if meta.len() > import_export::MAX_IMPORT_BYTES as u64 {
            return Err(ImportError::TooLarge.into());
        }
        let bytes = tokio::fs::read(&path).await.map_err(|e| AppError::Io(e.kind()))?;
        let catalog = self.load().await?;
        let existing_profiles: HashSet<_> = catalog.profiles.iter().map(|p| p.id).collect();
        let existing_groups: HashSet<_> = catalog.groups.iter().map(|g| g.id).collect();
        let plan = import_export::plan_import(
            &bytes,
            &existing_profiles,
            &existing_groups,
            OffsetDateTime::now_utc(),
        )?;
        let report = ImportReport {
            imported: plan.profiles.len(),
            groups: plan.groups.len(),
            renamed_ids: plan.renamed_ids,
            rejected: plan
                .rejected
                .iter()
                .map(|r| (r.index, r.reason.clone()))
                .collect(),
        };
        self.blocking(move |store| {
            for group in &plan.groups {
                store.upsert_group(group)?;
            }
            for profile in &plan.profiles {
                store.upsert_profile(profile)?;
            }
            Ok(())
        })
        .await?;
        info!(
            imported = report.imported,
            rejected = report.rejected.len(),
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

    /// Lists a remote directory (home directory when `path` is `None`).
    pub async fn sftp_list(&self, session: SessionId, path: Option<String>) -> Result<Listing, AppError> {
        let client = self.sftp_client(session).await?;
        let path = match path {
            Some(path) => path,
            None => client.home().await?,
        };
        match client.list(&path).await {
            Err(SftpError::Protocol(msg)) => {
                self.drop_sftp(session).await;
                Err(SftpError::Protocol(msg).into())
            }
            other => Ok(other?),
        }
    }

    fn progress_reporter(&self, id: TransferId) -> impl FnMut(sftp_engine::Progress) + Send + use<> {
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
            if progress.done - last_report >= 1024 * 1024 || Some(progress.done) == progress.total {
                last_report = progress.done;
                let _ = events.try_send(AppEvent::TransferProgress {
                    id,
                    done: progress.done,
                    total: progress.total,
                });
            }
        }
    }

    /// Allocates a transfer identifier (for progress events).
    pub fn new_transfer_id(&self) -> TransferId {
        TransferId(self.inner.next_transfer.fetch_add(1, Ordering::Relaxed))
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
                self.progress_reporter(transfer),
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
                self.progress_reporter(transfer),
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
            .map(|_| self.progress_reporter(self.new_transfer_id()))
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

    /// Creates the folder `dir/name` (never replaces an existing entry).
    /// Returns the new remote path.
    pub async fn sftp_create_dir(
        &self,
        session: SessionId,
        dir: String,
        name: String,
    ) -> Result<String, AppError> {
        validate_new_name(&name).map_err(SftpError::InvalidName)?;
        let client = self.sftp_client(session).await?;
        let result = client.create_dir(&dir, &name).await;
        self.forget_broken_sftp(session, result).await
    }

    /// Renames `dir/from` to `dir/to` within the same directory (never
    /// replaces an existing entry). Returns the new remote path.
    pub async fn sftp_rename(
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
        let client = self.sftp_client(session).await?;
        let result = client.rename(&dir, &from, &to).await;
        self.forget_broken_sftp(session, result).await
    }

    /// Deletes the file `dir/name`, or the folder `dir/name` when `is_dir`
    /// is set. Only empty folders are deleted (no recursive delete).
    pub async fn sftp_delete(
        &self,
        session: SessionId,
        dir: String,
        name: String,
        is_dir: bool,
    ) -> Result<(), AppError> {
        if !is_safe_name(&name) {
            return Err(SftpError::UnsafeName.into());
        }
        let client = self.sftp_client(session).await?;
        let result = if is_dir {
            client.remove_empty_dir(&dir, &name).await
        } else {
            client.remove_file(&dir, &name).await
        };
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
        _ => false,
    };
    same_account
        && now.host == then.host
        && now.port == then.port
        // Without a user name, the profile asks for it each time.
        && (now.username.trim().is_empty() || now.username.trim() == username.trim())
}

fn secret_key(profile: &ConnectionProfile) -> CredentialKey {
    match &profile.options {
        ConnectionOptions::Ssh(ssh) if matches!(ssh.auth, SshAuthMethod::PublicKey { .. }) => {
            CredentialKey::key_passphrase(profile.id)
        }
        _ => CredentialKey::password(profile.id),
    }
}

#[cfg(test)]
mod tests;
