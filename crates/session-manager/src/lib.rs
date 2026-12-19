//! Session Manager: owns the lifecycle and state of every session.
//!
//! * Each session is supervised by exactly one Tokio task, the only code
//!   allowed to change its status. Status changes requested by engines are
//!   validated against the domain state machine; invalid ones are ignored
//!   and logged.
//! * Views (tabs, windows) only hold [`SessionId`]s. Nothing in this crate
//!   knows about views: hiding, moving or detaching a view cannot end a
//!   session. Only [`SessionManager::disconnect`] and
//!   [`SessionManager::close`] stop an engine.
//! * A failing or panicking engine only affects its own session.
//! * Every queue is bounded: engine commands are rejected when the engine
//!   cannot keep up, status events apply backpressure to the supervisor,
//!   and output notifications are coalesced by the engines.

#[cfg(any(test, feature = "testing"))]
pub mod testing;

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use domain::{
    FailureKind, ProfileId, Protocol, SessionFailure, SessionId, SessionKind, SessionSnapshot, SessionStatus,
};
use protocol_api::{
    ClipboardText, ENGINE_COMMAND_CAPACITY, ENGINE_EVENT_CAPACITY, EngineCommand, EngineContext, EngineEvent,
    EngineFactory, FileNotice, FileProgress, RemoteFilesSummary, SessionSurface,
};
use time::OffsetDateTime;
use tokio::runtime::Handle;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;
use tracing::{debug, info, warn};

/// Session manager limits.
#[derive(Debug, Clone)]
pub struct SessionManagerConfig {
    /// Maximum number of sessions (in any state but `Closed`).
    pub max_sessions: usize,
    /// Time allowed for an engine to stop after cancellation.
    pub stop_timeout: Duration,
}

impl Default for SessionManagerConfig {
    fn default() -> Self {
        Self {
            max_sessions: 32,
            stop_timeout: Duration::from_secs(5),
        }
    }
}

/// Event sent to the presentation layer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionEvent {
    /// A session was created.
    Opened(SessionSnapshot),
    /// A session changed status.
    StatusChanged {
        /// Session.
        id: SessionId,
        /// New status.
        status: SessionStatus,
    },
    /// A previously connected remote engine reported a disconnection or
    /// failure. Follows the status event, never an explicit disconnect.
    ConnectionLost {
        /// Session.
        id: SessionId,
    },
    /// New output is available on the session surface.
    OutputReady {
        /// Session.
        id: SessionId,
    },
    /// The remote title changed.
    TitleChanged {
        /// Session.
        id: SessionId,
        /// Sanitized title.
        title: String,
    },
    /// The terminal bell rang.
    Bell {
        /// Session.
        id: SessionId,
    },
    /// The session reached `Closed` and was removed.
    Removed {
        /// Session.
        id: SessionId,
    },
}

/// Recommended capacity of the session event channel.
pub const SESSION_EVENT_CAPACITY: usize = 1024;

/// Errors returned by the session manager.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ManagerError {
    /// The maximum number of sessions is reached.
    #[error("the maximum number of sessions ({0}) is reached")]
    LimitReached(usize),
    /// Unknown session.
    #[error("unknown session")]
    NotFound,
    /// The engine input queue is full; the input was dropped.
    #[error("the session is busy; input was dropped")]
    Busy,
    /// A worker of the previous connection still owns session resources.
    #[error("the previous connection is still stopping; try reconnecting later")]
    EngineStopping,
    /// The operation is not valid in the current state.
    #[error("operation not allowed while the session is {0}")]
    InvalidState(&'static str),
    /// The session is closing or the manager is shutting down.
    #[error("the session is closing")]
    Closing,
}

/// Parameters for [`SessionManager::open`].
pub struct OpenSession {
    /// Profile the session is opened from.
    pub profile_id: ProfileId,
    /// Display title.
    pub title: String,
    /// Protocol.
    pub protocol: Protocol,
    /// What the session is for. The manager records it in the snapshot and
    /// never looks inside the surface; the caller keeps them consistent
    /// (`Files` goes with [`SessionSurface::Files`]).
    pub kind: SessionKind,
    /// Shared surface rendered by the UI.
    pub surface: SessionSurface,
    /// Creates engines (initial connection and explicit reconnections).
    pub factory: Arc<dyn EngineFactory>,
}

enum Control {
    Forward(EngineCommand),
    Disconnect,
    Reconnect,
}

const CONTROL_CAPACITY: usize = ENGINE_COMMAND_CAPACITY;

struct SessionEntry {
    snapshot: SessionSnapshot,
    surface: SessionSurface,
    control: mpsc::Sender<Control>,
    close: CancellationToken,
    workers: TaskTracker,
    /// Latest text copied on the remote side, waiting for the view (latest
    /// wins: at most one bounded value per session).
    remote_clipboard: Option<ClipboardText>,
    /// The current engine shares clipboard text (reset when it stops).
    clipboard_sharing: bool,
    /// Number of connections that reported clipboard sharing; lets views
    /// detect a new connection (nothing exchanged with it yet).
    clipboard_connections: u64,
    /// The current engine copies files through the clipboard.
    file_clipboard: bool,
    /// Files on the remote clipboard (latest).
    remote_files: Option<RemoteFilesSummary>,
    /// Copy of remote files in progress (latest).
    file_progress: Option<FileProgress>,
    /// File operation outcomes not yet shown (oldest dropped beyond
    /// [`MAX_FILE_NOTICES`]).
    file_notices: VecDeque<FileNotice>,
}

/// File operation outcomes kept per session until the view takes them.
pub const MAX_FILE_NOTICES: usize = 8;

/// File copy-paste state of a connected session (RDP, opt-in per profile).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FileClipboardStatus {
    /// Files on the remote clipboard.
    pub remote: Option<RemoteFilesSummary>,
    /// Copy of remote files in progress.
    pub progress: Option<FileProgress>,
}

struct Inner {
    sessions: Mutex<HashMap<SessionId, SessionEntry>>,
    events: mpsc::Sender<SessionEvent>,
    config: SessionManagerConfig,
    runtime: Handle,
    tracker: TaskTracker,
    shutting_down: CancellationToken,
}

impl Inner {
    fn sessions(&self) -> MutexGuard<'_, HashMap<SessionId, SessionEntry>> {
        self.sessions.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn update_snapshot(&self, id: SessionId, update: impl FnOnce(&mut SessionSnapshot)) {
        if let Some(entry) = self.sessions().get_mut(&id) {
            update(&mut entry.snapshot);
        }
    }

    async fn emit(&self, event: SessionEvent) {
        // The UI may already be gone during shutdown; that is not an error.
        let _ = self.events.send(event).await;
    }
}

/// Owns all sessions. Cheap to clone.
#[derive(Clone)]
pub struct SessionManager {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for SessionManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionManager")
            .field("sessions", &self.inner.sessions().len())
            .finish()
    }
}

impl SessionManager {
    /// Creates a manager. Events are sent on `events`; `runtime` runs the
    /// supervisors and engines.
    pub fn new(config: SessionManagerConfig, events: mpsc::Sender<SessionEvent>, runtime: Handle) -> Self {
        Self {
            inner: Arc::new(Inner {
                sessions: Mutex::new(HashMap::new()),
                events,
                config,
                runtime,
                tracker: TaskTracker::new(),
                shutting_down: CancellationToken::new(),
            }),
        }
    }

    /// Creates a session and starts connecting it. Never blocks.
    pub fn open(&self, request: OpenSession) -> Result<SessionId, ManagerError> {
        if self.inner.shutting_down.is_cancelled() {
            return Err(ManagerError::Closing);
        }
        let id = SessionId::new();
        let (control_tx, control_rx) = mpsc::channel(CONTROL_CAPACITY);
        let close = CancellationToken::new();
        let workers = TaskTracker::new();
        let snapshot = SessionSnapshot {
            id,
            profile_id: request.profile_id,
            title: request.title,
            protocol: request.protocol,
            kind: request.kind,
            status: SessionStatus::Created,
            started_at: None,
            last_activity: None,
        };
        {
            let mut sessions = self.inner.sessions();
            if sessions.len() >= self.inner.config.max_sessions {
                return Err(ManagerError::LimitReached(self.inner.config.max_sessions));
            }
            sessions.insert(
                id,
                SessionEntry {
                    snapshot: snapshot.clone(),
                    surface: request.surface,
                    control: control_tx,
                    close: close.clone(),
                    workers: workers.clone(),
                    remote_clipboard: None,
                    clipboard_sharing: false,
                    clipboard_connections: 0,
                    file_clipboard: false,
                    remote_files: None,
                    file_progress: None,
                    file_notices: VecDeque::new(),
                },
            );
        }
        info!(session = %id, protocol = %request.protocol, kind = %request.kind, "session opened");
        let supervisor = Supervisor {
            id,
            remote: request.protocol != Protocol::Local,
            inner: Arc::clone(&self.inner),
            factory: request.factory,
            status: SessionStatus::Created,
            engine: None,
            workers,
        };
        let inner = Arc::clone(&self.inner);
        self.inner.tracker.spawn_on(
            async move {
                inner.emit(SessionEvent::Opened(snapshot)).await;
                supervisor.run(control_rx, close).await;
            },
            &self.inner.runtime,
        );
        Ok(id)
    }

    /// Snapshot of a session.
    pub fn snapshot(&self, id: SessionId) -> Option<SessionSnapshot> {
        self.inner.sessions().get(&id).map(|e| e.snapshot.clone())
    }

    /// Snapshots of every session.
    pub fn list(&self) -> Vec<SessionSnapshot> {
        let mut list: Vec<_> = self
            .inner
            .sessions()
            .values()
            .map(|e| e.snapshot.clone())
            .collect();
        list.sort_by_key(|s| (s.started_at, s.id));
        list
    }

    /// Number of sessions.
    pub fn len(&self) -> usize {
        self.inner.sessions().len()
    }

    /// Maximum number of sessions, including those still closing.
    pub fn max_sessions(&self) -> usize {
        self.inner.config.max_sessions
    }

    /// Whether there is no session.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Surface of a session.
    pub fn surface(&self, id: SessionId) -> Option<SessionSurface> {
        self.inner.sessions().get(&id).map(|e| e.surface.clone())
    }

    /// Takes the latest text copied on the remote side of a session (RDP
    /// clipboard sharing), if any arrived since the last call. The view that
    /// shows the session applies it to the local clipboard.
    pub fn take_remote_clipboard(&self, id: SessionId) -> Option<ClipboardText> {
        self.inner
            .sessions()
            .get_mut(&id)
            .and_then(|e| e.remote_clipboard.take())
    }

    /// Whether the session's running engine shares clipboard text with the
    /// remote side (opt-in per profile): `Some(connection number)` while it
    /// is connected and does, `None` otherwise. The number changes with each
    /// new connection. Views must not read the local clipboard for a session
    /// that does not share it.
    pub fn clipboard_sharing(&self, id: SessionId) -> Option<u64> {
        self.inner
            .sessions()
            .get(&id)
            .filter(|e| e.clipboard_sharing && e.snapshot.status == SessionStatus::Connected)
            .map(|e| e.clipboard_connections)
    }

    /// File copy-paste state of a session that is connected with file
    /// copy-paste enabled; `None` otherwise. Views must not read local
    /// file lists for other sessions.
    pub fn file_clipboard(&self, id: SessionId) -> Option<FileClipboardStatus> {
        self.inner
            .sessions()
            .get(&id)
            .filter(|e| e.file_clipboard && e.snapshot.status == SessionStatus::Connected)
            .map(|e| FileClipboardStatus {
                remote: e.remote_files.clone(),
                progress: e.file_progress,
            })
    }

    /// Takes the file operation outcomes not yet shown, oldest first.
    pub fn take_file_notices(&self, id: SessionId) -> Vec<FileNotice> {
        self.inner
            .sessions()
            .get_mut(&id)
            .map(|e| e.file_notices.drain(..).collect())
            .unwrap_or_default()
    }

    fn control(&self, id: SessionId, command: Control) -> Result<(), ManagerError> {
        let sessions = self.inner.sessions();
        let entry = sessions.get(&id).ok_or(ManagerError::NotFound)?;
        if entry.close.is_cancelled() {
            return Err(ManagerError::Closing);
        }
        let status = &entry.snapshot.status;
        if matches!(command, Control::Reconnect) {
            if !status.can_reconnect() {
                return Err(ManagerError::InvalidState(status.name()));
            }
            if !entry.workers.is_empty() {
                return Err(ManagerError::EngineStopping);
            }
        } else if !status.is_active() {
            return Err(ManagerError::InvalidState(status.name()));
        }
        entry.control.try_send(command).map_err(|err| match err {
            mpsc::error::TrySendError::Full(_) => ManagerError::Busy,
            mpsc::error::TrySendError::Closed(_) => ManagerError::Closing,
        })
    }

    /// Sends a command to the session engine. Fails with
    /// [`ManagerError::Busy`] instead of buffering without bound.
    pub fn send(&self, id: SessionId, command: EngineCommand) -> Result<(), ManagerError> {
        self.control(id, Control::Forward(command))
    }

    /// Disconnects the transport but keeps the session (and its surface)
    /// so that it can be reconnected explicitly.
    pub fn disconnect(&self, id: SessionId) -> Result<(), ManagerError> {
        self.control(id, Control::Disconnect)
    }

    /// Reconnects a disconnected or failed session (explicit user action).
    /// Returns [`ManagerError::EngineStopping`] while the previous connection
    /// is releasing its resources. No retry is queued in that case.
    pub fn reconnect(&self, id: SessionId) -> Result<(), ManagerError> {
        self.control(id, Control::Reconnect)
    }

    /// Closes a session: stops its engine, releases its resources and
    /// removes it. Idempotent.
    pub fn close(&self, id: SessionId) -> Result<(), ManagerError> {
        let sessions = self.inner.sessions();
        let entry = sessions.get(&id).ok_or(ManagerError::NotFound)?;
        entry.close.cancel();
        Ok(())
    }

    /// Closes every session and waits (up to `timeout`) for all supervisors
    /// to finish. Returns `true` when everything stopped in time.
    pub async fn shutdown(&self, timeout: Duration) -> bool {
        self.inner.shutting_down.cancel();
        for entry in self.inner.sessions().values() {
            entry.close.cancel();
        }
        self.inner.tracker.close();
        tokio::time::timeout(timeout, self.inner.tracker.wait())
            .await
            .is_ok()
    }
}

struct RunningEngine {
    commands: mpsc::Sender<EngineCommand>,
    events: mpsc::Receiver<EngineEvent>,
    cancel: CancellationToken,
    join: JoinHandle<()>,
}

enum Wake {
    Close,
    Control(Option<Control>),
    Engine(Option<EngineEvent>),
}

struct Supervisor {
    id: SessionId,
    remote: bool,
    inner: Arc<Inner>,
    factory: Arc<dyn EngineFactory>,
    status: SessionStatus,
    engine: Option<RunningEngine>,
    workers: TaskTracker,
}

impl Supervisor {
    async fn run(mut self, mut control: mpsc::Receiver<Control>, close: CancellationToken) {
        self.start_engine().await;
        loop {
            let wake = tokio::select! {
                biased;
                () = close.cancelled() => Wake::Close,
                ctrl = control.recv() => Wake::Control(ctrl),
                event = next_event(&mut self.engine) => Wake::Engine(event),
            };
            match wake {
                Wake::Close | Wake::Control(None) => break,
                Wake::Control(Some(ctrl)) => self.handle_control(ctrl).await,
                Wake::Engine(event) => {
                    // A user disconnect is handled above, even when stopping
                    // the engine also causes it to drop its event sender.
                    let connected = self.remote && self.status == SessionStatus::Connected;
                    match event {
                        Some(event) => self.handle_event(event).await,
                        None => self.engine_finished().await,
                    }
                    if connected && self.status.can_reconnect() {
                        self.inner
                            .emit(SessionEvent::ConnectionLost { id: self.id })
                            .await;
                    }
                }
            }
        }
        self.set_status(SessionStatus::Closing).await;
        self.stop_engine().await;
        // A task abort cannot stop an independent worker. Keep the slot
        // reserved until its resources are released, even after a timeout.
        self.workers.close();
        self.workers.wait().await;
        self.set_status(SessionStatus::Closed).await;
        self.inner.sessions().remove(&self.id);
        self.inner.emit(SessionEvent::Removed { id: self.id }).await;
        info!(session = %self.id, "session closed");
    }

    async fn start_engine(&mut self) {
        // A new engine starts without clipboard state from the previous one.
        if let Some(entry) = self.inner.sessions().get_mut(&self.id) {
            entry.clipboard_sharing = false;
            entry.remote_clipboard = None;
            entry.file_clipboard = false;
            entry.remote_files = None;
            entry.file_progress = None;
            entry.file_notices.clear();
        }
        let engine = match self.factory.create().await {
            Ok(engine) => engine,
            Err(failure) => {
                warn!(session = %self.id, kind = ?failure.kind, "engine creation failed");
                self.set_status(SessionStatus::Failed(failure)).await;
                return;
            }
        };
        let (cmd_tx, cmd_rx) = mpsc::channel(ENGINE_COMMAND_CAPACITY);
        let (event_tx, event_rx) = mpsc::channel(ENGINE_EVENT_CAPACITY);
        let cancel = CancellationToken::new();
        let ctx = EngineContext {
            session_id: self.id,
            events: event_tx,
            commands: cmd_rx,
            cancel: cancel.clone(),
        };
        let join = self
            .inner
            .runtime
            .spawn(engine.run_tracked(ctx, self.workers.token()));
        self.engine = Some(RunningEngine {
            commands: cmd_tx,
            events: event_rx,
            cancel,
            join,
        });
    }

    async fn stop_engine(&mut self) {
        let Some(engine) = self.engine.take() else {
            return;
        };
        engine.cancel.cancel();
        drop(engine.commands);
        drop(engine.events);
        let mut join = engine.join;
        if tokio::time::timeout(self.inner.config.stop_timeout, &mut join)
            .await
            .is_err()
        {
            warn!(session = %self.id, "engine did not stop in time; aborting its task");
            join.abort();
        }
    }

    async fn handle_control(&mut self, ctrl: Control) {
        match ctrl {
            Control::Forward(command) => {
                if let Some(engine) = &self.engine
                    && engine.commands.try_send(command).is_err()
                {
                    debug!(session = %self.id, "engine command dropped (queue full or engine stopped)");
                }
            }
            Control::Disconnect => {
                if self.status.is_active() {
                    self.stop_engine().await;
                    self.set_status(SessionStatus::Disconnected).await;
                }
            }
            Control::Reconnect => {
                if self.status.can_reconnect() && self.workers.is_empty() {
                    self.stop_engine().await;
                    self.set_status(SessionStatus::Reconnecting).await;
                    self.start_engine().await;
                }
            }
        }
    }

    async fn handle_event(&mut self, event: EngineEvent) {
        match event {
            EngineEvent::Status(status) => self.set_status(status).await,
            EngineEvent::OutputReady => {
                let now = OffsetDateTime::now_utc();
                self.inner
                    .update_snapshot(self.id, |s| s.last_activity = Some(now));
                self.inner.emit(SessionEvent::OutputReady { id: self.id }).await;
            }
            EngineEvent::TitleChanged(title) => {
                self.inner
                    .emit(SessionEvent::TitleChanged { id: self.id, title })
                    .await;
            }
            EngineEvent::Bell => self.inner.emit(SessionEvent::Bell { id: self.id }).await,
            EngineEvent::RemoteClipboard(text) => {
                if let Some(entry) = self.inner.sessions().get_mut(&self.id) {
                    entry.remote_clipboard = Some(text);
                }
                // The view picks the text up when it redraws.
                self.inner.emit(SessionEvent::OutputReady { id: self.id }).await;
            }
            EngineEvent::ClipboardSharing(enabled) => {
                if let Some(entry) = self.inner.sessions().get_mut(&self.id) {
                    if enabled && !entry.clipboard_sharing {
                        entry.clipboard_connections = entry.clipboard_connections.wrapping_add(1);
                    }
                    entry.clipboard_sharing = enabled;
                }
            }
            EngineEvent::FileClipboard(enabled) => {
                if let Some(entry) = self.inner.sessions().get_mut(&self.id) {
                    entry.file_clipboard = enabled;
                }
            }
            EngineEvent::RemoteFiles(files) => {
                if let Some(entry) = self.inner.sessions().get_mut(&self.id) {
                    entry.remote_files = files;
                }
                self.inner.emit(SessionEvent::OutputReady { id: self.id }).await;
            }
            EngineEvent::FileProgress(progress) => {
                if let Some(entry) = self.inner.sessions().get_mut(&self.id) {
                    entry.file_progress = progress;
                }
                self.inner.emit(SessionEvent::OutputReady { id: self.id }).await;
            }
            EngineEvent::FileNotice(notice) => {
                if let Some(entry) = self.inner.sessions().get_mut(&self.id) {
                    if entry.file_notices.len() >= MAX_FILE_NOTICES {
                        entry.file_notices.pop_front();
                    }
                    entry.file_notices.push_back(notice);
                }
                self.inner.emit(SessionEvent::OutputReady { id: self.id }).await;
            }
        }
    }

    /// The engine dropped its event sender: it returned or panicked.
    async fn engine_finished(&mut self) {
        let Some(engine) = self.engine.take() else {
            return;
        };
        let outcome = tokio::time::timeout(self.inner.config.stop_timeout, engine.join).await;
        let panicked = matches!(&outcome, Ok(Err(err)) if err.is_panic());
        if panicked {
            warn!(session = %self.id, "engine panicked");
            self.set_status(SessionStatus::Failed(SessionFailure::new(
                FailureKind::Internal,
                "the protocol engine stopped unexpectedly (the log file has the details)",
            )))
            .await;
            return;
        }
        match self.status {
            SessionStatus::Connected => self.set_status(SessionStatus::Disconnected).await,
            ref status if status.is_active() || *status == SessionStatus::Created => {
                self.set_status(SessionStatus::Failed(SessionFailure::new(
                    FailureKind::Protocol,
                    "the connection ended before it was established",
                )))
                .await;
            }
            _ => {}
        }
    }

    async fn set_status(&mut self, next: SessionStatus) {
        if self.status == next {
            return;
        }
        match self.status.transition(next) {
            Ok(next) => {
                debug!(session = %self.id, from = self.status.name(), to = next.name(), "status");
                if let SessionStatus::Failed(failure) = &next {
                    info!(session = %self.id, kind = ?failure.kind, "session failed");
                }
                let connected_now = next == SessionStatus::Connected;
                self.status = next.clone();
                let now = OffsetDateTime::now_utc();
                self.inner.update_snapshot(self.id, |s| {
                    s.status = next.clone();
                    if connected_now {
                        s.started_at = Some(now);
                        s.last_activity = Some(now);
                    }
                });
                self.inner
                    .emit(SessionEvent::StatusChanged {
                        id: self.id,
                        status: next,
                    })
                    .await;
            }
            Err(err) => warn!(session = %self.id, %err, "ignored invalid status transition"),
        }
    }
}

async fn next_event(engine: &mut Option<RunningEngine>) -> Option<EngineEvent> {
    match engine {
        Some(engine) => engine.events.recv().await,
        None => std::future::pending().await,
    }
}

#[cfg(test)]
mod tests;
