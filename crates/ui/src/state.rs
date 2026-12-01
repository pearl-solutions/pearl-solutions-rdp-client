//! Application-wide UI state shared by every window.
//!
//! The state only keeps *references* to sessions (identifiers, snapshots,
//! views). Sessions live in the session manager; dropping a view or a
//! window never closes a session.

use std::collections::{HashMap, HashSet, VecDeque};
use std::future::Future;
use std::time::Duration;

use application::{AppEvent, Catalog, Services, TransferId, TrustDecision, TrustPrompt, WindowId, Workspace};
use domain::{GroupId, ProfileId, SessionId, SessionSnapshot, SessionStatus};
use gpui::{AnyWindowHandle, App, AppContext, Context, Entity};
use protocol_api::SessionSurface;
use session_manager::SessionEvent;

use crate::rdp_view::RdpView;
use crate::terminal_view::TerminalView;

/// Maximum number of notices kept.
const MAX_NOTICES: usize = 6;
/// How long an information notice stays visible.
const INFO_NOTICE_LIFETIME: Duration = Duration::from_secs(6);

/// Severity of a notice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoticeLevel {
    /// Information.
    Info,
    /// Error.
    Error,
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
}

/// A session known to the UI.
#[derive(Debug, Clone)]
pub struct SessionInfo {
    /// Latest snapshot.
    pub snapshot: SessionSnapshot,
    /// Title set by the remote side (terminal).
    pub remote_title: Option<String>,
}

impl SessionInfo {
    /// Label for tabs.
    pub fn label(&self) -> String {
        match &self.remote_title {
            Some(title) if !title.is_empty() => format!("{} — {}", self.snapshot.title, title),
            _ => self.snapshot.title.clone(),
        }
    }
}

/// The view rendering a session.
#[derive(Clone)]
pub enum SessionView {
    /// Terminal.
    Terminal(Entity<TerminalView>),
    /// Remote desktop.
    Rdp(Entity<RdpView>),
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
    /// Set when the last window asks to close while sessions are open.
    pub pending_quit_request: Option<WindowId>,
    /// Collapsed sidebar groups (`None` = the "Ungrouped" section). Shared
    /// by every window; not persisted.
    pub collapsed_groups: HashSet<Option<GroupId>>,
    next_notice: u64,
}

impl AppState {
    /// Creates the state.
    pub fn new(services: Services) -> Self {
        Self {
            services,
            catalog: Catalog::default(),
            sessions: Vec::new(),
            workspace: Workspace::new(),
            windows: HashMap::new(),
            views: HashMap::new(),
            prompts: VecDeque::new(),
            notices: Vec::new(),
            transfers: HashMap::new(),
            pending_quit_request: None,
            collapsed_groups: HashSet::new(),
            next_notice: 1,
        }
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
        let handle = self.services.runtime().spawn(fut);
        cx.spawn(async move |this, cx| {
            let Ok(result) = handle.await else {
                return;
            };
            let _ = this.update(cx, |state, cx| {
                then(state, result, cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// Adds a notice.
    pub fn notify_user(&mut self, level: NoticeLevel, text: impl Into<String>, cx: &mut Context<Self>) {
        let id = self.next_notice;
        self.next_notice += 1;
        self.notices.push(Notice {
            id,
            level,
            text: text.into(),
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
                Ok(catalog) => state.catalog = catalog,
                Err(err) => {
                    state.notify_user(NoticeLevel::Error, format!("Could not load profiles: {err}"), cx)
                }
            },
        );
    }

    /// Session info.
    pub fn session(&self, id: SessionId) -> Option<&SessionInfo> {
        self.sessions.iter().find(|s| s.snapshot.id == id)
    }

    /// View of a session, created on first use.
    pub fn view(&mut self, id: SessionId, cx: &mut App) -> Option<SessionView> {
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
            } => SessionView::Terminal(
                cx.new(|cx| TerminalView::new(id, terminal, signal, channels.is_some(), services, cx)),
            ),
            SessionSurface::Frame { frame, signal } => {
                SessionView::Rdp(cx.new(|cx| RdpView::new(id, frame, signal, services, cx)))
            }
        };
        self.views.insert(id, view.clone());
        Some(view)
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

    /// Handles an event from the session manager.
    pub fn on_session_event(&mut self, event: SessionEvent, cx: &mut Context<Self>) {
        match event {
            SessionEvent::Opened(snapshot) => {
                let id = snapshot.id;
                if self.session(id).is_none() {
                    self.sessions.push(SessionInfo {
                        snapshot,
                        remote_title: None,
                    });
                }
                self.workspace.ensure_known(id);
            }
            SessionEvent::StatusChanged { id, status } => {
                if !status.is_active() {
                    self.drop_prompts_of(id);
                }
                if let Some(info) = self.sessions.iter_mut().find(|s| s.snapshot.id == id) {
                    info.snapshot.status = status;
                }
                if let Some(snapshot) = self.services.sessions().snapshot(id)
                    && let Some(info) = self.sessions.iter_mut().find(|s| s.snapshot.id == id)
                {
                    info.snapshot.started_at = snapshot.started_at;
                }
                self.refresh_view(id, cx);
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
            SessionEvent::Bell { .. } => return,
            SessionEvent::Removed { id } => {
                self.drop_prompts_of(id);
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
                    "A server identity prompt expired and the connection was refused.",
                    cx,
                );
            }
            AppEvent::TransferProgress { id, done, total } => {
                if total.is_some_and(|total| done >= total) {
                    self.transfers.remove(&id);
                } else {
                    let transfer = self.transfers.entry(id).or_insert_with(|| TransferInfo {
                        name: format!("Transfer {}", id.0),
                        done: 0,
                        total: None,
                    });
                    transfer.done = done;
                    transfer.total = total;
                }
            }
        }
        cx.notify();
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
                format!("Could not close the session: {err}"),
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
        cx.notify();
    }

    /// The most relevant open session of a profile: a connected one first,
    /// then one in progress, then any other.
    pub fn profile_session(&self, profile: ProfileId) -> Option<&SessionInfo> {
        let rank = |status: &SessionStatus| match status {
            SessionStatus::Connected => 0,
            status if status.is_active() => 1,
            _ => 2,
        };
        self.sessions
            .iter()
            .filter(|s| s.snapshot.profile_id == profile && !s.snapshot.status.is_terminal())
            .min_by_key(|s| rank(&s.snapshot.status))
    }
}
