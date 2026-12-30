//! Application-wide UI state shared by every window.
//!
//! The state only keeps *references* to sessions (identifiers, snapshots,
//! views). Sessions live in the session manager; dropping a view or a
//! window never closes a session.

use std::collections::{HashMap, HashSet, VecDeque};
use std::future::Future;
use std::path::PathBuf;
use std::time::Duration;

use application::{
    AppEvent, Catalog, CredentialRetry, DetectedShell, Services, TransferId, TrustDecision, TrustPrompt,
    UiPrefs, WindowId, WindowPlacement, Workspace,
};
use domain::{
    ConnectionOptions, FtpSecurity, GroupId, ProfileId, Protocol, SessionId, SessionKind, SessionSnapshot,
    SessionStatus,
};
use gpui::{AnyWindowHandle, AppContext, Context, Entity};
use protocol_api::SessionSurface;
use session_manager::SessionEvent;

use crate::file_explorer::FileExplorer;
use crate::i18n::{t, tf, tn};
use crate::rdp_view::RdpView;
use crate::root::BuildInfo;
use crate::terminal_view::{PasteRefused, TerminalView};

/// Runs `fut` on the Tokio runtime, then applies `then` to the view on the
/// UI thread and redraws it; nothing happens once the view is gone. The UI
/// thread never blocks.
pub(crate) fn spawn_then<V: 'static, T: Send + 'static>(
    services: &Services,
    cx: &mut Context<V>,
    fut: impl Future<Output = T> + Send + 'static,
    then: impl FnOnce(&mut V, T, &mut Context<V>) + 'static,
) {
    let handle = services.runtime().spawn(fut);
    cx.spawn(async move |this, cx| {
        let Ok(result) = handle.await else {
            return;
        };
        let _ = this.update(cx, |view, cx| {
            then(view, result, cx);
            cx.notify();
        });
    })
    .detach();
}

/// Maximum number of notices kept.
const MAX_NOTICES: usize = 6;
/// How long an information notice stays visible.
const INFO_NOTICE_LIFETIME: Duration = Duration::from_secs(6);
/// Delay grouping layout changes (window moves, toggles) into one write.
const PREFS_SAVE_DELAY: Duration = Duration::from_millis(750);

/// Remembered layout and where it is saved.
pub struct LayoutPrefs {
    /// Current layout.
    pub prefs: UiPrefs,
    /// File written on change; `None` disables saving (tests).
    pub path: Option<PathBuf>,
}

/// Persistence state of the layout preferences.
struct PrefsStore {
    current: UiPrefs,
    path: Option<PathBuf>,
    /// Last value handed to a write, to skip identical writes.
    saved: UiPrefs,
    save_scheduled: bool,
}

/// Severity of a notice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoticeLevel {
    /// Information.
    Info,
    /// Error.
    Error,
}

/// Where an offered update stands (ADR 0018).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdatePhase {
    /// Offered; nothing downloaded.
    Offered,
    /// Downloading and installing.
    Installing {
        /// Bytes received.
        done: u64,
        /// Archive size when known.
        total: Option<u64>,
    },
    /// Installed; runs after a restart.
    Installed,
}

/// A newer version offered to the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateOffer {
    /// Version.
    pub version: String,
    /// Release page (notes).
    pub page_url: String,
    /// This copy can install it itself.
    pub installable: bool,
    /// (version, plain-text notes) of the versions it brings, newest first.
    pub notes: Vec<(String, String)>,
    /// Progress.
    pub phase: UpdatePhase,
    /// Why the last install failed.
    pub error: Option<String>,
    /// Window to restart from once installed ("Install and restart").
    pub restart_window: Option<WindowId>,
}

/// A message shown at the bottom of the window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notice {
    /// Identifier.
    pub id: u64,
    /// Severity.
    pub level: NoticeLevel,
    /// Text (never contains secrets).
    pub text: String,
    /// Connection-loss action, valid only until the next status change.
    pub lost_session: Option<SessionId>,
}

/// A session known to the UI.
#[derive(Debug, Clone)]
pub struct SessionInfo {
    /// Latest snapshot.
    pub snapshot: SessionSnapshot,
    /// Title set by the remote side (terminal).
    pub remote_title: Option<String>,
    /// One unread terminal bell, regardless of how often the bell rang.
    pub bell_pending: bool,
    /// Lost after connecting, independently of whether the notice was dismissed.
    pub connection_lost: bool,
    /// Opened from a plain FTP profile. Decided when the session opens:
    /// later edits or the deletion of the profile do not change how the
    /// running session connects.
    pub plain_ftp: bool,
}

impl SessionInfo {
    /// Explicit disconnects and normal local terminal exits stay in All.
    pub fn needs_attention(&self) -> bool {
        self.connection_lost || self.bell_pending || matches!(self.snapshot.status, SessionStatus::Failed(_))
    }

    /// Distinguish a file explorer from the shell of the same profile.
    pub fn protocol_label(&self) -> &'static str {
        match self.snapshot.protocol {
            Protocol::Ssh if self.snapshot.kind == SessionKind::Files => "SFTP",
            Protocol::Ssh => "SSH",
            Protocol::Ftp if self.plain_ftp => "FTP",
            Protocol::Ftp => "FTPS",
            Protocol::Rdp => "RDP",
            Protocol::Local => t("Local"),
        }
    }

    /// Label for tabs.
    pub fn label(&self) -> String {
        match &self.remote_title {
            Some(title) if !title.is_empty() => format!("{} — {}", self.snapshot.title, title),
            _ => self.snapshot.title.clone(),
        }
    }

    /// Whether this is the session "Open" and "Connect" of its profile
    /// lead to: anything but the file explorer of an SSH profile, which is
    /// an extra session next to its terminal (ADR 0021).
    pub fn is_main(&self) -> bool {
        !(self.snapshot.kind == SessionKind::Files && self.snapshot.protocol == Protocol::Ssh)
    }
}

/// What reconnecting a session requires.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReconnectAction {
    /// Nothing: reconnect with the same credentials.
    Reconnect,
    /// New credentials: the previous ones were refused or unusable.
    AskCredentials(Box<CredentialRetry>),
}

/// Whether new credentials can fix a failed session.
enum CredentialCheck {
    /// Being checked (number of the check, to ignore outdated answers).
    Pending(u64),
    /// The answer.
    Done(ReconnectAction),
}

/// The view rendering a session.
#[derive(Clone)]
pub enum SessionView {
    /// Terminal.
    Terminal(Entity<TerminalView>),
    /// Remote desktop.
    Rdp(Entity<RdpView>),
    /// File explorer (ADR 0021).
    Files(Entity<FileExplorer>),
}

/// Progress of a transfer.
#[derive(Debug, Clone)]
pub struct TransferInfo {
    /// File name.
    pub name: String,
    /// Bytes done.
    pub done: u64,
    /// Total bytes.
    pub total: Option<u64>,
}

/// Global UI state.
pub struct AppState {
    /// Application services.
    pub services: Services,
    /// The running build ("About" dialog).
    pub build: BuildInfo,
    /// Profiles and groups.
    pub catalog: Catalog,
    /// Sessions, in opening order.
    pub sessions: Vec<SessionInfo>,
    /// Window/tab layout.
    pub workspace: Workspace,
    /// Open windows.
    pub windows: HashMap<WindowId, AnyWindowHandle>,
    views: HashMap<SessionId, SessionView>,
    /// Trust prompts waiting for an answer.
    pub prompts: VecDeque<TrustPrompt>,
    /// Notices.
    pub notices: Vec<Notice>,
    /// Transfers in progress.
    pub transfers: HashMap<TransferId, TransferInfo>,
    /// Checks of the sessions that failed because of their credentials,
    /// until they reconnect.
    credential_checks: HashMap<SessionId, CredentialCheck>,
    next_credential_check: u64,
    /// Set when a session that needs new credentials fails while it is the
    /// active tab of the window, which takes it (once per failure).
    pub pending_credentials: Option<(WindowId, SessionId)>,
    /// Set when the last window asks to close while sessions are open.
    pub pending_quit_request: Option<WindowId>,
    /// Newer version offered, if any.
    pub update: Option<UpdateOffer>,
    /// A check asked from the About dialog is running.
    pub checking_updates: bool,
    /// Set when an update is installed and the window should restart the
    /// application (after confirmation if sessions are open).
    pub pending_restart_request: Option<WindowId>,
    /// Collapsed sidebar groups (`None` = the "Ungrouped" section). Shared
    /// by every window and remembered across restarts; change it through
    /// [`AppState::toggle_group`] / [`AppState::expand_group`].
    pub collapsed_groups: HashSet<Option<GroupId>>,
    /// Shells offered by the "+" menu of the tabs, detected once off the
    /// UI thread (`None` until known).
    pub local_shells: Option<Vec<DetectedShell>>,
    detecting_shells: bool,
    prefs: PrefsStore,
    next_notice: u64,
}

impl AppState {
    /// Creates the state.
    pub fn new(services: Services) -> Self {
        Self {
            services,
            build: BuildInfo::default(),
            catalog: Catalog::default(),
            sessions: Vec::new(),
            workspace: Workspace::new(),
            windows: HashMap::new(),
            views: HashMap::new(),
            prompts: VecDeque::new(),
            notices: Vec::new(),
            transfers: HashMap::new(),
            credential_checks: HashMap::new(),
            next_credential_check: 0,
            pending_credentials: None,
            pending_quit_request: None,
            update: None,
            checking_updates: false,
            pending_restart_request: None,
            collapsed_groups: HashSet::new(),
            local_shells: None,
            detecting_shells: false,
            prefs: PrefsStore {
                current: UiPrefs::default(),
                path: None,
                saved: UiPrefs::default(),
                save_scheduled: false,
            },
            next_notice: 1,
        }
    }

    /// Sets the description of the running build.
    pub fn with_build(mut self, build: BuildInfo) -> Self {
        self.build = build;
        self
    }

    /// Applies the remembered layout loaded at start-up and saves later
    /// changes to `layout.path`.
    pub fn with_layout(mut self, layout: LayoutPrefs) -> Self {
        let prefs = layout.prefs;
        self.collapsed_groups = prefs.collapsed_groups.iter().copied().map(Some).collect();
        if prefs.ungrouped_collapsed {
            self.collapsed_groups.insert(None);
        }
        self.prefs = PrefsStore {
            current: prefs.clone(),
            path: layout.path,
            saved: prefs,
            save_scheduled: false,
        };
        self
    }

    /// The remembered layout, as it would be saved now.
    pub fn layout_prefs(&self) -> &UiPrefs {
        &self.prefs.current
    }

    /// Remembers whether the sidebar is shown (used by new windows and the
    /// next start).
    pub fn remember_sidebar(&mut self, open: bool, cx: &mut Context<Self>) {
        if self.prefs.current.sidebar_open != open {
            self.prefs.current.sidebar_open = open;
            self.schedule_prefs_save(cx);
        }
    }

    /// Sets the interface language (`None` follows the operating system),
    /// remembers it and redraws every window.
    pub fn set_language(&mut self, code: Option<&str>, cx: &mut Context<Self>) {
        crate::i18n::set_language(code);
        let code = code.map(str::to_owned);
        if self.prefs.current.language != code {
            self.prefs.current.language = code;
            self.schedule_prefs_save(cx);
        }
        cx.refresh_windows();
    }

    /// Remembers the terminal font size (zoom shortcuts).
    pub fn remember_terminal_font_size(&mut self, size: f32, cx: &mut Context<Self>) {
        if self.prefs.current.terminal_font_size != size {
            self.prefs.current.terminal_font_size = size;
            self.schedule_prefs_save(cx);
        }
    }

    /// The main window: the oldest window still open.
    pub fn primary_window(&self) -> Option<WindowId> {
        self.windows.keys().min().copied()
    }

    /// Remembers the placement of `window` when it is the main window.
    pub fn remember_window(&mut self, window: WindowId, placement: WindowPlacement, cx: &mut Context<Self>) {
        if self.primary_window() != Some(window) || self.prefs.current.window == Some(placement) {
            return;
        }
        self.prefs.current.window = Some(placement);
        self.schedule_prefs_save(cx);
    }

    /// Copies the collapsed groups into the remembered layout.
    fn collapsed_groups_changed(&mut self, cx: &mut Context<Self>) {
        let mut ids: Vec<GroupId> = self.collapsed_groups.iter().filter_map(|g| *g).collect();
        ids.sort();
        ids.truncate(application::ui_prefs::MAX_COLLAPSED_GROUPS);
        let ungrouped = self.collapsed_groups.contains(&None);
        if self.prefs.current.collapsed_groups != ids || self.prefs.current.ungrouped_collapsed != ungrouped {
            self.prefs.current.collapsed_groups = ids;
            self.prefs.current.ungrouped_collapsed = ungrouped;
            self.schedule_prefs_save(cx);
        }
    }

    /// Saves the layout after a short delay, grouping close changes.
    fn schedule_prefs_save(&mut self, cx: &mut Context<Self>) {
        if self.prefs.path.is_none() || self.prefs.save_scheduled {
            return;
        }
        self.prefs.save_scheduled = true;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(PREFS_SAVE_DELAY).await;
            let _ = this.update(cx, |state, _| state.flush_prefs());
        })
        .detach();
    }

    /// Writes the layout now if it changed, on Tokio's blocking pool. Never
    /// blocks the UI thread.
    pub fn flush_prefs(&mut self) {
        self.prefs.save_scheduled = false;
        let Some(path) = self.prefs.path.clone() else {
            return;
        };
        if self.prefs.current == self.prefs.saved {
            return;
        }
        let prefs = self.prefs.current.clone();
        self.prefs.saved = prefs.clone();
        self.services.runtime().spawn_blocking(move || {
            if let Err(err) = prefs.save_blocking(&path) {
                tracing::warn!(%err, "could not save the window layout");
            }
        });
    }

    /// Runs `fut` on the Tokio runtime, then applies `then` on the UI
    /// thread. The UI thread never blocks.
    pub fn run_async<T, F>(
        &mut self,
        cx: &mut Context<Self>,
        fut: F,
        then: impl FnOnce(&mut Self, T, &mut Context<Self>) + 'static,
    ) where
        T: Send + 'static,
        F: Future<Output = T> + Send + 'static,
    {
        spawn_then(&self.services, cx, fut, then);
    }

    /// Detects the local shells once, off the UI thread, for the "+" menu
    /// of the tabs ([`AppState::local_shells`]).
    pub fn detect_local_shells(&mut self, cx: &mut Context<Self>) {
        if self.local_shells.is_some() || self.detecting_shells {
            return;
        }
        self.detecting_shells = true;
        let services = self.services.clone();
        self.run_async(
            cx,
            async move { services.detect_shells().await },
            |state, shells, cx| {
                state.detecting_shells = false;
                state.local_shells = Some(shells);
                cx.notify();
            },
        );
    }

    /// Adds a notice.
    pub fn notify_user(&mut self, level: NoticeLevel, text: impl Into<String>, cx: &mut Context<Self>) {
        self.push_notice(level, text.into(), None, cx);
    }

    fn push_notice(
        &mut self,
        level: NoticeLevel,
        text: String,
        lost_session: Option<SessionId>,
        cx: &mut Context<Self>,
    ) {
        let id = self.next_notice;
        self.next_notice += 1;
        self.notices.push(Notice {
            id,
            level,
            text,
            lost_session,
        });
        if self.notices.len() > MAX_NOTICES {
            self.notices.remove(0);
        }
        // Information disappears by itself; errors stay until dismissed.
        if level == NoticeLevel::Info {
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(INFO_NOTICE_LIFETIME).await;
                let _ = this.update(cx, |state, cx| state.dismiss_notice(id, cx));
            })
            .detach();
        }
        cx.notify();
    }

    /// Removes a notice.
    pub fn dismiss_notice(&mut self, id: u64, cx: &mut Context<Self>) {
        self.notices.retain(|n| n.id != id);
        cx.notify();
    }

    /// Reloads profiles and groups.
    pub fn reload_catalog(&mut self, cx: &mut Context<Self>) {
        let services = self.services.clone();
        self.run_async(
            cx,
            async move { services.load().await },
            |state, result, cx| match result {
                Ok(mut catalog) => {
                    // A load that raced with a connection may predate the
                    // stored time of its use: keep the latest one seen.
                    for profile in &mut catalog.profiles {
                        if let Some(known) = state.catalog.profiles.iter().find(|p| p.id == profile.id) {
                            profile.last_connected_at =
                                profile.last_connected_at.max(known.last_connected_at);
                        }
                    }
                    // Forget collapsed groups that no longer exist.
                    let before = state.collapsed_groups.len();
                    state
                        .collapsed_groups
                        .retain(|g| g.is_none_or(|id| catalog.groups.iter().any(|x| x.id == id)));
                    state.report_unreadable_profiles(catalog.unreadable_profiles, cx);
                    state.catalog = catalog;
                    if state.collapsed_groups.len() != before {
                        state.collapsed_groups_changed(cx);
                    }
                }
                Err(err) => state.notify_user(
                    NoticeLevel::Error,
                    tf("Could not load profiles: {err}", &[("err", &err)]),
                    cx,
                ),
            },
        );
    }

    /// Tells the user about stored profiles that cannot be read: once, not
    /// at every reload.
    pub(crate) fn report_unreadable_profiles(&mut self, count: usize, cx: &mut Context<Self>) {
        if count > self.catalog.unreadable_profiles {
            let text = tn(
                "{count} saved connection cannot be read and is not shown. It was not deleted. A newer version of the application may have saved it.",
                "{count} saved connections cannot be read and are not shown. They were not deleted. A newer version of the application may have saved them.",
                count,
                &[],
            );
            self.notify_user(NoticeLevel::Error, text, cx);
        }
    }

    /// Session info.
    pub fn session(&self, id: SessionId) -> Option<&SessionInfo> {
        self.sessions.iter().find(|s| s.snapshot.id == id)
    }

    /// View of the active session, created on first use. Presenting the
    /// session acknowledges a pending bell across all windows.
    pub fn view(&mut self, id: SessionId, cx: &mut Context<Self>) -> Option<SessionView> {
        if let Some(info) = self.sessions.iter_mut().find(|s| s.snapshot.id == id)
            && std::mem::take(&mut info.bell_pending)
        {
            cx.notify();
        }
        if let Some(view) = self.views.get(&id) {
            return Some(view.clone());
        }
        let surface = self.services.sessions().surface(id)?;
        let services = self.services.clone();
        let view = match surface {
            SessionSurface::Terminal {
                terminal,
                signal,
                channels,
            } => {
                let view =
                    cx.new(|cx| TerminalView::new(id, terminal, signal, channels.is_some(), services, cx));
                cx.subscribe(&view, |state, _, error: &PasteRefused, cx| {
                    state.notify_user(NoticeLevel::Error, error.0, cx);
                })
                .detach();
                SessionView::Terminal(view)
            }
            SessionSurface::Frame { frame, signal } => {
                SessionView::Rdp(cx.new(|cx| RdpView::new(id, frame, signal, services, cx)))
            }
            SessionSurface::Files { .. } => {
                let info = self.session(id);
                let status = info.map(|i| i.snapshot.status.clone());
                let plain_ftp = info.is_some_and(|i| i.plain_ftp);
                SessionView::Files(cx.new(|cx| FileExplorer::new(id, services, plain_ftp, status, cx)))
            }
        };
        self.views.insert(id, view.clone());
        Some(view)
    }

    fn files_view(&self, id: SessionId) -> Option<Entity<FileExplorer>> {
        match self.views.get(&id) {
            Some(SessionView::Files(view)) => Some(view.clone()),
            _ => None,
        }
    }

    /// Existing view of a session (without creating one).
    pub fn existing_view(&self, id: SessionId) -> Option<SessionView> {
        self.views.get(&id).cloned()
    }

    fn visible(&self, id: SessionId) -> bool {
        self.workspace
            .windows()
            .filter_map(|w| self.workspace.window(w))
            .any(|tabs| tabs.active == Some(id))
    }

    /// The session shown by `window`.
    pub fn active_session(&self, window: WindowId) -> Option<SessionId> {
        self.workspace.window(window).and_then(|tabs| tabs.active)
    }

    /// Finds out whether new credentials can fix the failed session `id`.
    /// If so, the window showing it may ask for them.
    fn check_credentials(&mut self, id: SessionId, cx: &mut Context<Self>) {
        let number = self.next_credential_check;
        self.next_credential_check += 1;
        self.credential_checks
            .insert(id, CredentialCheck::Pending(number));
        let services = self.services.clone();
        self.run_async(
            cx,
            async move { services.credential_retry(id).await },
            move |state, retry, _| {
                let Some(check) = state.credential_checks.get_mut(&id) else {
                    return;
                };
                if !matches!(check, CredentialCheck::Pending(n) if *n == number) {
                    return;
                }
                let Some(retry) = retry else {
                    *check = CredentialCheck::Done(ReconnectAction::Reconnect);
                    return;
                };
                *check = CredentialCheck::Done(ReconnectAction::AskCredentials(Box::new(retry)));
                if let Some(window) = state.workspace.window_of(id)
                    && state.active_session(window) == Some(id)
                {
                    state.pending_credentials = Some((window, id));
                }
            },
        );
    }

    /// Checks `id` again if it already failed: call once its tab is open,
    /// in case it failed before.
    pub(crate) fn recheck_credentials(&mut self, id: SessionId, cx: &mut Context<Self>) {
        if self.credential_checks.contains_key(&id) {
            self.check_credentials(id, cx);
        }
    }

    /// What reconnecting session `id` requires; `None` when it cannot be
    /// reconnected, or for an instant after a failure, until it is known
    /// (refused credentials must not be sent again).
    pub fn reconnect_action(&self, id: SessionId) -> Option<ReconnectAction> {
        if !self.session(id)?.snapshot.status.can_reconnect() {
            return None;
        }
        match self.credential_checks.get(&id) {
            None => Some(ReconnectAction::Reconnect),
            Some(CredentialCheck::Pending(_)) => None,
            Some(CredentialCheck::Done(action)) => Some(action.clone()),
        }
    }

    /// Handles an event from the session manager.
    pub fn on_session_event(&mut self, event: SessionEvent, cx: &mut Context<Self>) {
        match event {
            SessionEvent::Opened(snapshot) => {
                let id = snapshot.id;
                if self.session(id).is_none() {
                    let plain_ftp = self
                        .catalog
                        .profiles
                        .iter()
                        .find(|p| p.id == snapshot.profile_id)
                        .is_some_and(|p| {
                            matches!(&p.options, ConnectionOptions::Ftp(ftp) if ftp.security == FtpSecurity::Plain)
                        });
                    self.sessions.push(SessionInfo {
                        snapshot,
                        remote_title: None,
                        bell_pending: false,
                        connection_lost: false,
                        plain_ftp,
                    });
                }
                self.workspace.ensure_known(id);
            }
            SessionEvent::StatusChanged { id, status } => {
                self.notices.retain(|n| n.lost_session != Some(id));
                if !status.is_active() {
                    self.drop_prompts_of(id);
                    if let Some(SessionView::Terminal(view)) = self.views.get(&id) {
                        view.read(cx).forget_size();
                    }
                }
                self.credential_checks.remove(&id);
                let check_credentials =
                    matches!(&status, SessionStatus::Failed(f) if CredentialRetry::may_fix(f.kind));
                if let Some(info) = self.sessions.iter_mut().find(|s| s.snapshot.id == id) {
                    info.connection_lost = false;
                    if !status.is_active() {
                        info.bell_pending = false;
                    }
                    info.snapshot.status = status;
                }
                if let Some(snapshot) = self.services.sessions().snapshot(id)
                    && let Some(info) = self.sessions.iter_mut().find(|s| s.snapshot.id == id)
                {
                    info.snapshot.started_at = snapshot.started_at;
                }
                // The services record the time in storage; mirror it so the
                // recent connections follow without a reload.
                if let Some((profile_id, Some(at))) = self
                    .session(id)
                    .filter(|s| s.snapshot.status == SessionStatus::Connected)
                    .map(|s| (s.snapshot.profile_id, s.snapshot.started_at))
                    && let Some(profile) = self.catalog.profiles.iter_mut().find(|p| p.id == profile_id)
                {
                    profile.last_connected_at = Some(at);
                }
                if check_credentials {
                    self.check_credentials(id, cx);
                }
                self.refresh_view(id, cx);
            }
            SessionEvent::ConnectionLost { id } => {
                if let Some(info) = self.sessions.iter_mut().find(|s| s.snapshot.id == id)
                    && info.snapshot.protocol != Protocol::Local
                    && info.snapshot.status.can_reconnect()
                    && !info.connection_lost
                {
                    info.connection_lost = true;
                    let text = tf(
                        "{protocol} connection ended",
                        &[("protocol", &info.protocol_label())],
                    );
                    self.push_notice(NoticeLevel::Error, text, Some(id), cx);
                }
                return;
            }
            SessionEvent::OutputReady { id } => {
                // Hidden sessions keep running; only visible views redraw.
                if self.visible(id) {
                    self.refresh_view(id, cx);
                }
                return;
            }
            SessionEvent::TitleChanged { id, title } => {
                if let Some(info) = self.sessions.iter_mut().find(|s| s.snapshot.id == id) {
                    info.remote_title = Some(title);
                }
            }
            SessionEvent::Bell { id } => {
                if self.visible(id) {
                    return;
                }
                let Some(info) = self.sessions.iter_mut().find(|s| s.snapshot.id == id) else {
                    return;
                };
                if info.bell_pending {
                    return;
                }
                info.bell_pending = true;
            }
            SessionEvent::Removed { id } => {
                self.notices.retain(|n| n.lost_session != Some(id));
                self.drop_prompts_of(id);
                self.credential_checks.remove(&id);
                self.sessions.retain(|s| s.snapshot.id != id);
                self.views.remove(&id);
                self.workspace.remove_session(id);
            }
        }
        cx.notify();
    }

    /// Removes trust prompts of a session that is no longer connecting
    /// (closed, failed or disconnected) and rejects them.
    fn drop_prompts_of(&mut self, id: SessionId) {
        let services = self.services.clone();
        self.prompts.retain(|prompt| {
            let keep = prompt.session != id;
            if !keep {
                services.resolve_prompt(prompt.id, TrustDecision::Reject);
            }
            keep
        });
    }

    fn refresh_view(&self, id: SessionId, cx: &mut Context<Self>) {
        match self.views.get(&id) {
            Some(SessionView::Terminal(view)) => view.update(cx, |_, cx| cx.notify()),
            Some(SessionView::Rdp(view)) => view.update(cx, |_, cx| cx.notify()),
            Some(SessionView::Files(view)) => {
                let status = self.session(id).map(|s| s.snapshot.status.clone());
                view.update(cx, |v, cx| v.set_status(status, cx));
            }
            None => {}
        }
    }

    /// Handles an application event.
    pub fn on_app_event(&mut self, event: AppEvent, cx: &mut Context<Self>) {
        match event {
            AppEvent::TrustPrompt(prompt) => self.prompts.push_back(prompt),
            AppEvent::TrustPromptExpired(id) => {
                self.prompts.retain(|p| p.id != id);
                self.notify_user(
                    NoticeLevel::Error,
                    t("A server identity prompt expired and the connection was refused."),
                    cx,
                );
            }
            // Transfers of a files session are shown by its explorer
            // (ADR 0021), not by the global overlay.
            AppEvent::TransferQueued { session, transfers } => {
                if let Some(view) = self.files_view(session) {
                    view.update(cx, |v, cx| v.transfers_queued(transfers, cx));
                }
            }
            AppEvent::TransferProgress { session, .. } if self.files_view(session).is_some() => {
                if self.visible(session)
                    && let Some(view) = self.files_view(session)
                {
                    view.update(cx, |_, cx| cx.notify());
                }
            }
            AppEvent::TransferProgress { id, done, total, .. } => {
                if total.is_some_and(|total| done >= total) {
                    self.transfers.remove(&id);
                } else {
                    let transfer = self.transfers.entry(id).or_insert_with(|| TransferInfo {
                        name: tf("Transfer {id}", &[("id", &id.0)]),
                        done: 0,
                        total: None,
                    });
                    transfer.done = done;
                    transfer.total = total;
                }
            }
            AppEvent::TransferEnded(id) => {
                self.transfers.remove(&id);
            }
            AppEvent::TransferFinished { session, id, outcome } => {
                self.transfers.remove(&id);
                if let Some(view) = self.files_view(session) {
                    view.update(cx, |v, cx| v.transfer_finished(id, outcome, cx));
                }
            }
            AppEvent::SecretSaved => self.reload_catalog(cx),
            AppEvent::SecretNotSaved { message } => self.notify_user(
                NoticeLevel::Error,
                tf(
                    "Connected, but the password or passphrase was not saved: {message}",
                    &[("message", &message)],
                ),
                cx,
            ),
            AppEvent::UpdateAvailable {
                version,
                page_url,
                installable,
                notes,
            } => {
                self.update = Some(UpdateOffer {
                    version,
                    page_url,
                    installable,
                    notes,
                    phase: UpdatePhase::Offered,
                    error: None,
                    restart_window: None,
                });
            }
            AppEvent::UpdateProgress { done, total } => {
                if let Some(offer) = &mut self.update
                    && matches!(offer.phase, UpdatePhase::Installing { .. })
                {
                    offer.phase = UpdatePhase::Installing { done, total };
                }
            }
            AppEvent::UpdateInstalled { version } => {
                let offer = self.update.get_or_insert_with(|| UpdateOffer {
                    version: version.clone(),
                    page_url: String::new(),
                    installable: true,
                    notes: Vec::new(),
                    phase: UpdatePhase::Installed,
                    error: None,
                    restart_window: None,
                });
                offer.phase = UpdatePhase::Installed;
                // "Install and restart": restart from the window that asked,
                // or any window if it was closed meanwhile.
                if let Some(window) = offer.restart_window.take() {
                    let window = if self.windows.contains_key(&window) {
                        Some(window)
                    } else {
                        self.windows.keys().next().copied()
                    };
                    self.pending_restart_request = window;
                }
            }
            AppEvent::UpdateFailed { message } => {
                if let Some(offer) = &mut self.update {
                    offer.phase = UpdatePhase::Offered;
                    offer.error = Some(message);
                    offer.restart_window = None;
                }
            }
        }
        cx.notify();
    }

    /// Installs the offered update in the background; `window` restarts
    /// the application once it is installed.
    pub fn install_update(&mut self, window: WindowId, cx: &mut Context<Self>) {
        let Some(offer) = &mut self.update else {
            return;
        };
        if !offer.installable || offer.phase != UpdatePhase::Offered {
            return;
        }
        offer.phase = UpdatePhase::Installing { done: 0, total: None };
        offer.error = None;
        offer.restart_window = Some(window);
        self.services.install_update();
        cx.notify();
    }

    /// Checks for a newer version now (About dialog). A newer one shows the
    /// update card; otherwise the outcome is a notice.
    pub fn check_for_updates(&mut self, cx: &mut Context<Self>) {
        if self.checking_updates {
            return;
        }
        self.checking_updates = true;
        cx.notify();
        let services = self.services.clone();
        self.run_async(
            cx,
            async move { services.check_for_updates().await },
            |state, result, cx| {
                state.checking_updates = false;
                match result {
                    // The update card announces it.
                    Ok(true) => {}
                    Ok(false) => state.notify_user(
                        NoticeLevel::Info,
                        tf(
                            "You have the latest version ({version}).",
                            &[("version", &state.build.version)],
                        ),
                        cx,
                    ),
                    Err(err) => state.notify_user(NoticeLevel::Error, err.to_string(), cx),
                }
                cx.notify();
            },
        );
    }

    /// Hides the update card ("Later"). An installed update still runs at
    /// the next start; an install in progress keeps its card.
    pub fn dismiss_update(&mut self, cx: &mut Context<Self>) {
        if self
            .update
            .as_ref()
            .is_some_and(|offer| !matches!(offer.phase, UpdatePhase::Installing { .. }))
        {
            self.update = None;
            cx.notify();
        }
    }

    /// Answers the current trust prompt.
    pub fn answer_prompt(&mut self, decision: TrustDecision, cx: &mut Context<Self>) {
        if let Some(prompt) = self.prompts.pop_front() {
            self.services.resolve_prompt(prompt.id, decision);
        }
        cx.notify();
    }

    /// Explicitly closes a session (stops the connection).
    pub fn close_session(&mut self, id: SessionId, cx: &mut Context<Self>) {
        if let Err(err) = self.services.sessions().close(id) {
            self.notify_user(
                NoticeLevel::Error,
                tf("Could not close the session: {err}", &[("err", &err)]),
                cx,
            );
        }
    }

    /// Number of sessions that are not closed.
    pub fn open_session_count(&self) -> usize {
        self.sessions.len()
    }

    /// Whether a sidebar group is collapsed.
    pub fn is_group_collapsed(&self, group: Option<GroupId>) -> bool {
        self.collapsed_groups.contains(&group)
    }

    /// Expands or collapses a sidebar group.
    pub fn toggle_group(&mut self, group: Option<GroupId>, cx: &mut Context<Self>) {
        if !self.collapsed_groups.remove(&group) {
            self.collapsed_groups.insert(group);
        }
        self.collapsed_groups_changed(cx);
        cx.notify();
    }

    /// Expands a sidebar group (no-op when already expanded).
    pub fn expand_group(&mut self, group: Option<GroupId>, cx: &mut Context<Self>) {
        if self.collapsed_groups.remove(&group) {
            self.collapsed_groups_changed(cx);
            cx.notify();
        }
    }

    /// The most relevant open session of a profile ([`SessionInfo::is_main`]):
    /// a connected one first, then one in progress, then any other.
    pub fn profile_session(&self, profile: ProfileId) -> Option<&SessionInfo> {
        let rank = |status: &SessionStatus| match status {
            SessionStatus::Connected => 0,
            status if status.is_active() => 1,
            _ => 2,
        };
        self.sessions
            .iter()
            .filter(|s| s.snapshot.profile_id == profile && !s.snapshot.status.is_terminal() && s.is_main())
            .min_by_key(|s| rank(&s.snapshot.status))
    }
}
