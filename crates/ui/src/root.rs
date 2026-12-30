//! Root view of a window: profile sidebar, session tabs, content area and
//! dialogs.
//!
//! The session content uses all the space below the tab bar. The status of
//! a session is shown on its tab and on its connection in the sidebar; its
//! actions are in a menu opened from the tab ("⋯" or right click). A
//! connection of the sidebar has its own menu (right click).

mod about;
mod bulk_import;
mod credentials;
mod dashboard;
mod dialogs;
mod full_screen;
mod notices;
mod profile_menu;
mod selection;
mod send_keys;
mod session_area;
mod shortcuts;
mod sidebar;
mod tabs;
mod transfer;
mod window;
mod workspaces;

use application::{AppError, ConnectCredentials, CredentialNeed, Services, TrustDecision, WindowId};
use std::collections::VecDeque;
use std::time::{Duration, Instant};

use domain::{
    ConnectionProfile, GroupId, LocalShell, ProfileId, Protocol, SavedWorkspace, SavedWorkspaceId, SessionId,
    SessionKind, SessionStatus,
};
use gpui::{
    AnyElement, App, AppContext, Context, Entity, FocusHandle, Focusable, FontWeight, KeyDownEvent,
    KeyUpEvent, Pixels, Point, SharedString, Subscription, WeakEntity, Window, div, prelude::*, px,
};
use storage::KnownHost;

pub use about::BuildInfo;

use crate::brand;
use crate::i18n::{t_key, tf};
use crate::profile_editor::{EditorEvent, ProfileEditor};
use crate::state::{AppState, NoticeLevel, SessionView};
use crate::text_input::{Submitted, TextInput};
use crate::theme;

pub(crate) enum Dialog {
    Dashboard {
        attention_only: bool,
    },
    BulkImport(Box<bulk_import::BulkImport>),
    Selection(Box<selection::Selection>),
    BatchEdit(Box<selection::BatchEdit>),
    Credentials {
        profile: Box<ConnectionProfile>,
        need: CredentialNeed,
        username: Entity<TextInput>,
        secret: Entity<TextInput>,
        remember: bool,
        /// Set when the credentials of a failed session are asked again.
        retry: Option<RetryPrompt>,
        /// Opens the profile's file explorer rather than its main session.
        files: bool,
        _submit: Vec<Subscription>,
    },
    CloseSession(SessionId),
    /// Export or import of the connections (archive).
    Transfer(Box<transfer::TransferDialog>),
    KnownHosts(Option<Vec<KnownHost>>),
    /// Version and build details.
    About {
        /// The details were copied (shown on the button).
        copied: bool,
    },
    Quit,
    /// Restart to finish an update while sessions are open.
    RestartForUpdate,
    /// Creates (`group: None`) or renames a group.
    GroupName {
        group: Option<GroupId>,
        name: Entity<TextInput>,
        error: Option<String>,
        _submit: Subscription,
    },
    DeleteGroup {
        id: GroupId,
        name: String,
        count: usize,
    },
    /// Saves the tabs of the window as a new workspace, or renames one
    /// (`workspace` holds the connections to save and the identifier).
    WorkspaceName {
        workspace: SavedWorkspace,
        name: Entity<TextInput>,
        error: Option<String>,
        _submit: Subscription,
    },
    /// Opening a subset needs confirmation before even moving a tab.
    WorkspaceCapacity {
        name: String,
        plan: workspaces::OpenPlan,
    },
    /// Confirms the deletion of a saved workspace.
    DeleteWorkspace {
        id: SavedWorkspaceId,
        name: String,
    },
    /// Confirms the deletion of a connection profile.
    DeleteProfile {
        id: ProfileId,
        name: String,
        /// Open sessions of the profile (they keep running).
        sessions: usize,
    },
}

/// Actions menu of a session, opened at `position` (window coordinates).
pub(crate) struct SessionMenu {
    pub(crate) session: SessionId,
    position: Point<Pixels>,
    /// The "Send keys" list is expanded.
    pub(crate) show_keys: bool,
}

/// Actions menu of a connection profile, opened at `position`.
pub(crate) struct ProfileMenu {
    pub(crate) profile: ProfileId,
    position: Point<Pixels>,
    /// The "Move to group" list is expanded.
    pub(crate) show_groups: bool,
}

/// A session tab being dragged to another place in the tab bar.
#[derive(Clone)]
pub(crate) struct DraggedTab {
    pub(crate) session: SessionId,
    label: String,
    status: SessionStatus,
}

impl Render for DraggedTab {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .flex_row()
            .items_center()
            .gap_2()
            .px_3()
            .py_1()
            .max_w(px(260.0))
            .rounded_md()
            .bg(theme::surface())
            .border_1()
            .border_color(theme::accent())
            .shadow_lg()
            .text_sm()
            .text_color(theme::text())
            .child(status_dot(&self.status))
            .child(div().truncate().child(self.label.clone()))
    }
}

/// Width of the session and connection menus.
const MENU_WIDTH: f32 = 220.0;

pub(crate) use credentials::RetryPrompt;
#[cfg(test)]
pub(crate) use dialogs::{close_hint, prompt_content};
pub use shortcuts::bind_keys;
#[cfg(test)]
pub(crate) use shortcuts::keystroke_types_text;
pub(crate) use shortcuts::{
    CloseTab, FocusSearch, GoToTab, NewLocalTerminal, NextTab, PreviousTab, ReconnectTab, ToggleFullScreen,
    ToggleSidebar,
};
#[cfg(test)]
pub(crate) use transfer::TransferDialog;
pub use window::open_window;
use window::placement_of;

/// Root view of one window.
pub struct RootView {
    window_id: WindowId,
    state: Entity<AppState>,
    pub(crate) editor: Option<Entity<ProfileEditor>>,
    pub(crate) dialog: Option<Dialog>,
    pub(crate) session_menu: Option<SessionMenu>,
    pub(crate) profile_menu: Option<ProfileMenu>,
    /// Shell menu of the "+" button of the tabs, opened at this position.
    pub(crate) shell_menu: Option<Point<Pixels>>,
    /// Session whose "Send keys" menu is open (always the active tab, see
    /// `send_keys`).
    pub(crate) keys_menu: Option<SessionId>,
    /// The connections sidebar is shown (per window). Hiding it gives the
    /// whole window to the session; the tabs stay at the top.
    pub(crate) sidebar_open: bool,
    /// The bar over a remote desktop in full screen is shown (see
    /// `full_screen`).
    pub(crate) full_screen_bar: bool,
    /// Connection search field of the sidebar (per window).
    pub(crate) search: Entity<TextInput>,
    /// Connection picked with the arrow keys of the search field: the
    /// search text it was picked for, its position in the list and its
    /// identifier. Dropped when the field loses the focus.
    pub(crate) launcher: Option<(String, usize, ProfileId)>,
    focus_handle: FocusHandle,
    focus_active: bool,
    /// Give the focus to the secret field of the credentials dialog.
    focus_credentials: bool,
    /// The credentials dialog opened by itself, not on a click.
    credentials_unasked: bool,
    /// When Escape last closed something or was repeated, while it is held.
    escape_held: Option<Instant>,
    /// Ordered view moves and new connections of a saved workspace.
    pub(crate) connect_queue: VecDeque<workspaces::OpenStep>,
    /// A queued connection is being started.
    pub(crate) queue_busy: bool,
    _subscriptions: Vec<Subscription>,
}

/// Connects `profile` and opens its session in a tab of `window_id`; with
/// `files`, opens its file explorer session instead (ADR 0021).
///
/// Works on an `AppState` that is already being updated, so it can run from
/// a `run_async` callback; updating `AppState` again from there (for example
/// through `RootView::do_connect`) panics with a GPUI double lease.
fn start_connect(
    state: &mut AppState,
    root: WeakEntity<RootView>,
    window_id: WindowId,
    profile: ConnectionProfile,
    credentials: ConnectCredentials,
    files: bool,
    cx: &mut Context<AppState>,
) {
    let services = state.services.clone();
    let id = profile.id;
    state.run_async(
        cx,
        async move {
            if files {
                services.open_files(id, credentials).await
            } else {
                services.connect(id, credentials).await
            }
        },
        move |state, result, cx| {
            match result {
                Ok(session) => {
                    state.workspace.open_tab(window_id, session);
                    state.recheck_credentials(session, cx);
                    let _ = root.update(cx, |root, cx| {
                        root.editor = None;
                        root.focus_active = true;
                        cx.notify();
                    });
                }
                Err(err) => state.notify_user(
                    NoticeLevel::Error,
                    tf(
                        "Cannot connect to “{name}”: {err}",
                        &[("name", &profile.name), ("err", &err)],
                    ),
                    cx,
                ),
            }
            state.reload_catalog(cx);
            workspaces::connect_step_done_later(root, cx);
        },
    );
}

impl RootView {
    pub(crate) fn new(window_id: WindowId, state: Entity<AppState>, cx: &mut Context<Self>) -> Self {
        let observe = cx.observe(&state, |this: &mut Self, state, cx| {
            if state.read(cx).pending_quit_request == Some(this.window_id) {
                state.update(cx, |s, _| s.pending_quit_request = None);
                this.dialog = Some(Dialog::Quit);
            }
            if state.read(cx).pending_restart_request == Some(this.window_id) {
                state.update(cx, |s, _| s.pending_restart_request = None);
                this.restart_for_update(cx);
            }
            this.follow_credentials(cx);
            cx.notify();
        });
        let search = cx.new(|cx| TextInput::new(cx, t_key("Search connections (Ctrl+K)")));
        let observe_search = cx.observe(&search, |_, _, cx| cx.notify());
        let launch = cx.subscribe(&search, |this: &mut Self, _, _: &Submitted, cx| {
            this.launch_selected(cx);
        });
        let sidebar_open = state.read(cx).layout_prefs().sidebar_open;
        Self {
            window_id,
            state,
            editor: None,
            dialog: None,
            session_menu: None,
            profile_menu: None,
            shell_menu: None,
            keys_menu: None,
            sidebar_open,
            full_screen_bar: false,
            search,
            launcher: None,
            focus_handle: cx.focus_handle(),
            focus_active: false,
            focus_credentials: false,
            credentials_unasked: false,
            escape_held: None,
            connect_queue: VecDeque::new(),
            queue_busy: false,
            _subscriptions: vec![observe, observe_search, launch],
        }
    }

    /// Remembers the placement of this window when it moves, is resized,
    /// maximized or enters full screen (only the main window is kept).
    pub(crate) fn observe_window_layout(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let sub = cx.observe_window_bounds(window, |this, window, cx| {
            let placement = placement_of(window.window_bounds());
            let window_id = this.window_id;
            this.state
                .update(cx, |s, cx| s.remember_window(window_id, placement, cx));
        });
        self._subscriptions.push(sub);
    }

    fn open_editor(&mut self, editor: Entity<ProfileEditor>, cx: &mut Context<Self>) {
        let sub = cx.subscribe(
            &editor,
            |this: &mut Self, _, event: &EditorEvent, cx| match event {
                EditorEvent::Close => {
                    this.editor = None;
                    this.focus_active = true;
                    cx.notify();
                }
            },
        );
        self._subscriptions.push(sub);
        self.editor = Some(editor);
        cx.notify();
    }

    pub(crate) fn new_profile(&mut self, protocol: Protocol, group: Option<GroupId>, cx: &mut Context<Self>) {
        let state = self.state.clone();
        let editor = cx.new(|cx| ProfileEditor::new_profile(state, protocol, group, cx));
        self.open_editor(editor, cx);
    }

    pub(crate) fn edit_profile(&mut self, profile: ConnectionProfile, cx: &mut Context<Self>) {
        let state = self.state.clone();
        let editor = cx.new(|cx| ProfileEditor::edit(state, profile, cx));
        self.open_editor(editor, cx);
    }

    /// Starts the connection flow (asks for credentials when needed).
    pub(crate) fn connect(&mut self, profile: ConnectionProfile, cx: &mut Context<Self>) {
        self.start_flow(profile, false, cx);
    }

    /// Shows the file explorer of an SSH profile (ADR 0021): its open files
    /// session, or a new one with its own connection.
    pub(crate) fn open_file_explorer(&mut self, profile: ConnectionProfile, cx: &mut Context<Self>) {
        let open = self.state.read(cx).sessions.iter().find(|s| {
            s.snapshot.profile_id == profile.id
                && s.snapshot.kind == SessionKind::Files
                && !s.snapshot.status.is_terminal()
        });
        match open.map(|s| s.snapshot.id) {
            Some(session) => self.activate(session, cx),
            None => self.start_flow(profile, true, cx),
        }
    }

    fn start_flow(&mut self, profile: ConnectionProfile, files: bool, cx: &mut Context<Self>) {
        let window_id = self.window_id;
        let root = cx.entity().downgrade();
        self.state.update(cx, |state, cx| {
            let services = state.services.clone();
            let id = profile.id;
            state.run_async(
                cx,
                async move { services.credential_need(id).await },
                move |state, result, cx| match result {
                    // `AppState` is already being updated here: start the
                    // connection on it directly, not through
                    // `RootView::do_connect`, which updates it again.
                    Ok(CredentialNeed::None) => {
                        let credentials = ConnectCredentials::default();
                        start_connect(state, root, window_id, profile, credentials, files, cx);
                    }
                    Ok(need) => {
                        let _ = root.update(cx, |root, cx| root.ask_credentials(profile, need, files, cx));
                    }
                    Err(err) => {
                        state.notify_user(
                            NoticeLevel::Error,
                            tf("Cannot connect: {err}", &[("err", &err)]),
                            cx,
                        );
                        workspaces::connect_step_done_later(root, cx);
                    }
                },
            );
        });
    }

    fn do_connect(
        &mut self,
        profile: ConnectionProfile,
        credentials: ConnectCredentials,
        files: bool,
        cx: &mut Context<Self>,
    ) {
        let window_id = self.window_id;
        let root = cx.entity().downgrade();
        self.state.update(cx, |state, cx| {
            start_connect(state, root, window_id, profile, credentials, files, cx);
        });
    }

    pub(crate) fn activate(&mut self, session: SessionId, cx: &mut Context<Self>) {
        let window_id = self.window_id;
        self.state.update(cx, |s, cx| {
            if s.workspace.window_of(session) == Some(window_id) {
                s.workspace.activate(window_id, session);
            } else {
                s.workspace.open_tab(window_id, session);
            }
            cx.notify();
        });
        self.editor = None;
        self.focus_active = true;
        cx.notify();
    }

    fn disconnect_session(&mut self, id: SessionId, cx: &mut Context<Self>) {
        let result = self.state.read(cx).services.sessions().disconnect(id);
        if let Err(err) = result {
            self.state
                .update(cx, |s, cx| s.notify_user(NoticeLevel::Error, err.to_string(), cx));
        }
    }

    pub(crate) fn detach(&mut self, session: SessionId, cx: &mut Context<Self>) {
        self.state.update(cx, |s, cx| {
            s.workspace.detach(session);
            cx.notify();
        });
    }

    fn move_to_new_window(&mut self, session: SessionId, cx: &mut Context<Self>) {
        let state = self.state.clone();
        if let Some(window) = open_window(state, cx) {
            self.state.update(cx, |s, cx| {
                s.workspace.move_tab(session, window);
                cx.notify();
            });
        }
    }

    /// Restarts on the installed update: at once without open sessions,
    /// otherwise after confirmation (it closes them).
    pub(crate) fn restart_for_update(&mut self, cx: &mut Context<Self>) {
        if self.state.read(cx).open_session_count() > 0 {
            self.dialog = Some(Dialog::RestartForUpdate);
            cx.notify();
        } else {
            self.restart_now(cx);
        }
    }

    fn restart_now(&mut self, cx: &mut Context<Self>) {
        self.dialog = None;
        if self.state.read(cx).services.request_update_restart() {
            self.quit_all(cx);
        } else {
            cx.notify();
        }
    }

    pub(crate) fn quit_all(&mut self, cx: &mut Context<Self>) {
        self.dialog = None;
        // Explicit decision: close every session, then quit.
        let ids: Vec<SessionId> = self
            .state
            .read(cx)
            .sessions
            .iter()
            .map(|s| s.snapshot.id)
            .collect();
        self.state.update(cx, |state, cx| {
            for id in ids {
                state.close_session(id, cx);
            }
            state.flush_prefs();
            state.windows.clear();
        });
        cx.quit();
    }

    /// Activates the next (`forward`) or previous tab of this window. Does
    /// nothing while a dialog, a trust prompt or the connection form is
    /// open, so it never discards a form in progress.
    pub(crate) fn cycle_tab(&mut self, forward: bool, cx: &mut Context<Self>) {
        if self.dialog.is_some() || self.editor.is_some() || !self.state.read(cx).prompts.is_empty() {
            return;
        }
        let Some(tabs) = self.state.read(cx).workspace.window(self.window_id).cloned() else {
            return;
        };
        let active = tabs.active.and_then(|id| tabs.tabs.iter().position(|t| *t == id));
        let Some(next) = shortcuts::cycle_index(active, tabs.tabs.len(), forward) else {
            return;
        };
        let target = tabs.tabs[next];
        if Some(target) != tabs.active {
            self.session_menu = None;
            self.profile_menu = None;
            self.activate(target, cx);
        }
    }

    /// Opens a local terminal with the default shell in a new tab of this
    /// window, without saving a connection (ADR 0025). Like tab cycling, it
    /// does nothing while a dialog, a trust prompt or the connection form
    /// is open.
    pub(crate) fn open_local_terminal(&mut self, cx: &mut Context<Self>) {
        self.open_local_with(Services::open_local_terminal, cx);
    }

    /// Like [`RootView::open_local_terminal`], with a shell picked in the
    /// menu of the "+" button.
    pub(crate) fn open_local_shell(&mut self, shell: LocalShell, cx: &mut Context<Self>) {
        self.open_local_with(move |services| services.open_local_shell(shell), cx);
    }

    fn open_local_with(
        &mut self,
        open: impl FnOnce(&Services) -> Result<SessionId, AppError>,
        cx: &mut Context<Self>,
    ) {
        self.shell_menu = None;
        if self.overlay_open(cx) {
            cx.notify();
            return;
        }
        let window_id = self.window_id;
        let opened = self.state.update(cx, |state, cx| {
            // Never blocks: the program starts in the session's engine.
            match open(&state.services) {
                Ok(session) => {
                    state.workspace.open_tab(window_id, session);
                    cx.notify();
                    true
                }
                Err(err) => {
                    state.notify_user(
                        NoticeLevel::Error,
                        tf("Cannot open a local terminal: {err}", &[("err", &err)]),
                        cx,
                    );
                    false
                }
            }
        });
        if opened {
            self.session_menu = None;
            self.profile_menu = None;
            self.focus_active = true;
            cx.notify();
        }
    }

    /// Opens the shell menu of the "+" button at `position`; the shells are
    /// detected once, off the UI thread.
    pub(crate) fn open_shell_menu(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        self.session_menu = None;
        self.profile_menu = None;
        self.shell_menu = Some(position);
        self.state.update(cx, |s, cx| s.detect_local_shells(cx));
        cx.notify();
    }

    /// Opens another session for the profile of session `id`, even when
    /// connecting would show the open one: same connection (or the same
    /// local shell), same kind (terminal or file explorer).
    pub(crate) fn duplicate_session(&mut self, id: SessionId, cx: &mut Context<Self>) {
        self.session_menu = None;
        let state = self.state.read(cx);
        let Some(info) = state.session(id) else {
            return;
        };
        if info.snapshot.protocol == Protocol::Local {
            self.open_local_with(move |services| services.duplicate_local(id), cx);
            return;
        }
        let files = info.snapshot.kind == SessionKind::Files;
        let profile = state
            .catalog
            .profiles
            .iter()
            .find(|p| p.id == info.snapshot.profile_id);
        if let Some(profile) = profile.cloned() {
            self.start_flow(profile, files, cx);
        }
    }

    /// Whether [`RootView::duplicate_session`] can open another session
    /// like `id` (a remote profile must still exist).
    pub(crate) fn can_duplicate(&self, id: SessionId, cx: &App) -> bool {
        let state = self.state.read(cx);
        state.session(id).is_some_and(|info| {
            info.snapshot.protocol == Protocol::Local
                || state
                    .catalog
                    .profiles
                    .iter()
                    .any(|p| p.id == info.snapshot.profile_id)
        })
    }

    /// Close button, middle click and shortcut of a tab: a session that has
    /// already ended (disconnected, failed, exited) closes at once; a live
    /// one asks first, offering to send it to the background instead.
    pub(crate) fn request_close(&mut self, id: SessionId, cx: &mut Context<Self>) {
        self.session_menu = None;
        let ended = self
            .state
            .read(cx)
            .session(id)
            .is_some_and(|s| s.snapshot.status.can_reconnect());
        if ended {
            self.state.update(cx, |s, cx| s.close_session(id, cx));
        } else {
            self.dialog = Some(Dialog::CloseSession(id));
        }
        cx.notify();
    }

    /// Closes the active tab of this window like its close button. Does
    /// nothing while a dialog, a trust prompt or the connection form is
    /// open.
    pub(crate) fn close_active_tab(&mut self, cx: &mut Context<Self>) {
        if self.overlay_open(cx) {
            return;
        }
        if let Some(id) = self.state.read(cx).active_session(self.window_id) {
            self.request_close(id, cx);
        }
    }

    /// Activates the tab at `position` (1-based). `false` when there is no
    /// such tab, or something covers the window: the keystroke then goes
    /// on to the session.
    pub(crate) fn go_to_tab(&mut self, position: usize, cx: &mut Context<Self>) -> bool {
        if self.overlay_open(cx) {
            return false;
        }
        let tab = self
            .state
            .read(cx)
            .workspace
            .window(self.window_id)
            .and_then(|w| w.tabs.get(position.wrapping_sub(1)).copied());
        let Some(tab) = tab else {
            return false;
        };
        self.session_menu = None;
        self.profile_menu = None;
        self.activate(tab, cx);
        true
    }

    /// Reconnects (restarts, for a local terminal) the active session once
    /// it has ended. `false` when it has not: the keystroke then goes on to
    /// the session, which may use it.
    pub(crate) fn reconnect_active(&mut self, cx: &mut Context<Self>) -> bool {
        if self.overlay_open(cx) {
            return false;
        }
        let state = self.state.read(cx);
        let Some(id) = state.active_session(self.window_id) else {
            return false;
        };
        if state.reconnect_action(id).is_none() {
            return false;
        }
        self.reconnect_session(id, cx);
        true
    }

    /// Enters or leaves full screen. Sessions are not affected; the RDP
    /// view reports its new size.
    pub(crate) fn toggle_full_screen(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.session_menu = None;
        // The ⛶ button or the sidebar may hold the keyboard: give it back
        // to a remote desktop, which fills the window in full screen.
        if self.active_rdp(cx).is_some() {
            self.focus_active = true;
        }
        window.toggle_fullscreen();
        cx.notify();
    }

    /// Shows or hides the connections sidebar of this window. Sessions are
    /// not affected; the RDP view reports its new size.
    /// A dialog, the connection form or a trust prompt covers the window.
    pub(crate) fn overlay_open(&self, cx: &App) -> bool {
        self.dialog.is_some() || self.editor.is_some() || !self.state.read(cx).prompts.is_empty()
    }

    /// Escape: does what the Reject button of the trust prompt, or the
    /// Cancel, Close or Later button of the dialog, does. `false` when there
    /// is neither: the keystroke then goes on to the focused element.
    pub(crate) fn cancel_dialog(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.state.read(cx).prompts.is_empty() {
            self.state
                .update(cx, |s, cx| s.answer_prompt(TrustDecision::Reject, cx));
            return true;
        }
        match &self.dialog {
            None => return false,
            Some(Dialog::Credentials { .. }) => self.close_credentials(cx),
            Some(Dialog::WorkspaceCapacity { .. }) => {
                self.dialog = None;
                self.advance_connect_queue(cx);
            }
            Some(_) => self.dialog = None,
        }
        cx.notify();
        true
    }

    /// Escape was pressed: [`Self::cancel_dialog`], once per press. The
    /// repeats of a held key must not refuse the next trust prompts, nor
    /// reach the session behind.
    pub(crate) fn escape(&mut self, cx: &mut Context<Self>) -> bool {
        // Another window may get the release of the key. The first repeat
        // comes within two seconds with any system setting.
        let held = self
            .escape_held
            .is_some_and(|at| at.elapsed() < Duration::from_secs(2));
        let handled = held || self.cancel_dialog(cx);
        self.escape_held = handled.then(Instant::now);
        handled
    }

    /// Ctrl+K: shows the sidebar and puts the cursor in the search field,
    /// unless a dialog, the connection form or a trust prompt is open.
    pub(crate) fn focus_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.overlay_open(cx) {
            return;
        }
        self.launcher = None;
        if !self.sidebar_open {
            self.toggle_sidebar(cx);
        }
        self.profile_menu = None;
        self.session_menu = None;
        window.focus(&self.search.focus_handle(cx));
        cx.notify();
    }

    pub(crate) fn toggle_sidebar(&mut self, cx: &mut Context<Self>) {
        self.sidebar_open = !self.sidebar_open;
        if !self.sidebar_open {
            // The connection menu belongs to the sidebar.
            self.profile_menu = None;
        }
        let open = self.sidebar_open;
        self.state.update(cx, |s, cx| s.remember_sidebar(open, cx));
        cx.notify();
    }
}

/// A dialog. No coloured strip on top (owner rule, see AGENTS.md §6).
pub(crate) fn plain_modal(title: &str, body: AnyElement) -> AnyElement {
    div()
        .absolute()
        .top_0()
        .left_0()
        .size_full()
        // Nothing behind a dialog reacts to the mouse.
        .occlude()
        .flex()
        .items_center()
        .justify_center()
        .bg(theme::backdrop())
        .child(
            div()
                .id("modal")
                .occlude()
                .flex()
                .flex_col()
                .w(px(540.0))
                .rounded_lg()
                .overflow_hidden()
                .bg(theme::panel())
                .border_1()
                .border_color(theme::border())
                .shadow_lg()
                .text_color(theme::text())
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_4()
                        .px_6()
                        .pt_5()
                        .pb_6()
                        .child(
                            div()
                                .text_lg()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_center()
                                .child(title.to_owned()),
                        )
                        .child(body),
                ),
        )
        .into_any_element()
}

/// Item of the session and connection menus.
pub(crate) fn menu_item(
    id: impl Into<gpui::ElementId>,
    label: impl Into<SharedString>,
    danger: bool,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id.into())
        .flex()
        .flex_row()
        .items_center()
        .h(px(28.0))
        .px_2()
        .rounded_md()
        .text_sm()
        .text_color(if danger { theme::danger() } else { theme::text() })
        .cursor_pointer()
        .hover(|s| s.bg(theme::surface_hover()))
        .child(label.into())
}

/// A menu item that cannot be chosen (shown for information).
pub(crate) fn menu_item_disabled(
    id: impl Into<gpui::ElementId>,
    label: impl Into<SharedString>,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id.into())
        .flex()
        .flex_row()
        .items_center()
        .h(px(28.0))
        .px_2()
        .rounded_md()
        .text_sm()
        .text_color(theme::muted())
        .child(label.into())
}

fn menu_separator() -> gpui::Div {
    div().h(px(1.0)).my_1().mx_1().bg(theme::border())
}

/// A centred, wrapping row of dialog buttons.
pub(crate) fn actions_row() -> gpui::Div {
    div()
        .flex()
        .flex_row()
        .flex_wrap()
        .justify_center()
        .gap_2()
        .pt_2()
}

/// Small uppercase heading of a sidebar section.
fn section_label(text: impl Into<SharedString>) -> gpui::Div {
    div()
        .px_4()
        .pt_3()
        .pb_1()
        .text_xs()
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(theme::muted())
        .child(text.into())
}

/// Coloured dot showing a session status.
fn status_dot(status: &SessionStatus) -> gpui::Div {
    div()
        .flex_none()
        .w(px(8.0))
        .h(px(8.0))
        .rounded_full()
        .bg(theme::status_color(status))
}

/// Square protocol badge shown before a profile name.
fn protocol_badge(protocol: Protocol) -> gpui::Div {
    let label = match protocol {
        Protocol::Ssh => "SSH",
        Protocol::Rdp => "RDP",
        Protocol::Ftp => "FTP",
        Protocol::Local => ">_",
    };
    div()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .w(px(34.0))
        .h(px(22.0))
        .rounded_sm()
        .bg(theme::surface())
        .border_1()
        .border_color(theme::border())
        .text_xs()
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(theme::muted())
        .child(label)
}

impl Focusable for RootView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for RootView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let active = self
            .state
            .read(cx)
            .workspace
            .window(self.window_id)
            .and_then(|t| t.active);
        let active_view =
            active.and_then(|id| self.state.update(cx, |s, cx| s.view(id, cx)).map(|v| (id, v)));

        self.close_stale_keys_menu(cx);

        // Update the window title.
        let title = match &active {
            Some(id) => self
                .state
                .read(cx)
                .session(*id)
                .map(|s| format!("{} — {}", s.label(), brand::PRODUCT))
                .unwrap_or_else(|| brand::PRODUCT.into()),
            None => brand::PRODUCT.into(),
        };
        window.set_window_title(&title);

        // Window shortcuts are dispatched along the focus path: when the
        // focused element is not part of the drawn frame (start-up, closed
        // dialog, hidden sidebar or session), give the focus back to the
        // root so they keep working. Checked once this frame is drawn.
        cx.defer_in(window, |this, window, cx| {
            if !this.focus_handle.contains_focused(window, cx) {
                window.focus(&this.focus_handle);
            }
        });

        // The connection form opens in front of the session, which keeps
        // its size (no RDP resolution change).
        let content: AnyElement = if let Some((id, view)) = &active_view {
            if self.focus_active {
                self.focus_active = false;
                match view {
                    SessionView::Terminal(v) => window.focus(&v.focus_handle(cx)),
                    SessionView::Rdp(v) => window.focus(&v.focus_handle(cx)),
                    SessionView::Files(v) => window.focus(&v.focus_handle(cx)),
                }
            }
            let body: AnyElement = match view {
                SessionView::Terminal(v) => v.clone().into_any_element(),
                SessionView::Rdp(v) => v.clone().into_any_element(),
                SessionView::Files(v) => v.clone().into_any_element(),
            };
            let mut column = div().flex().flex_col().size_full();
            if let Some(banner) = self.render_status_banner(*id, cx) {
                column = column.child(banner);
            }
            // The session context keeps shortcuts that remote applications
            // use (Ctrl+Tab, F11) for the session.
            column
                .child(
                    div()
                        .key_context(shortcuts::SESSION_CONTEXT)
                        .relative()
                        .flex_1()
                        .overflow_hidden()
                        .child(body)
                        .children(self.render_connecting(*id, cx)),
                )
                .into_any_element()
        } else {
            self.render_welcome()
        };

        // A remote desktop in full screen takes the whole window (see
        // `full_screen`).
        let full_screen = self.full_screen_session(window, cx);
        if full_screen.is_none() {
            self.full_screen_bar = false;
        }

        // A pick of the launcher lasts while the search field has the focus.
        if self.launcher.is_some() && !self.search.focus_handle(cx).is_focused(window) {
            self.launcher = None;
        }
        let prompt = self.state.read(cx).prompts.front().cloned();
        if let Some(Dialog::Credentials { secret, .. }) = &self.dialog {
            let secret = secret.focus_handle(cx);
            if prompt.is_some() {
                // The prompt covers the dialog, whose field loses the focus.
                self.focus_credentials = true;
            } else if std::mem::take(&mut self.focus_credentials) {
                // Opened by itself while the user types in the search field:
                // that text must not end up in a password.
                let typing = std::mem::take(&mut self.credentials_unasked)
                    && self.search.focus_handle(cx).is_focused(window);
                if !typing {
                    window.focus(&secret);
                }
            }
        }
        let overlay: Option<AnyElement> = match (&prompt, &self.dialog) {
            (Some(prompt), _) => Some(self.render_prompt(prompt, cx)),
            (None, Some(dialog)) => Some(self.render_dialog(dialog, cx)),
            (None, None) => self.editor.clone().map(|editor| {
                div()
                    .id("editor-backdrop")
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full()
                    .occlude()
                    .bg(theme::backdrop())
                    .child(editor)
                    .into_any_element()
            }),
        };

        let mut root = div()
            .relative()
            .flex()
            .flex_row()
            .size_full()
            .bg(theme::background())
            .text_color(theme::text())
            .key_context(shortcuts::ROOT_CONTEXT)
            .track_focus(&self.focus_handle)
            // Before the focused element: a session behind the dialog may
            // still have the keyboard.
            .capture_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                let key = &event.keystroke;
                if key.key == "escape" && !key.modifiers.modified() && this.escape(cx) {
                    cx.stop_propagation();
                }
            }))
            .capture_key_up(cx.listener(|this, event: &KeyUpEvent, _, _| {
                if event.keystroke.key == "escape" {
                    this.escape_held = None;
                }
            }))
            .on_action(cx.listener(|this, _: &NextTab, _, cx| this.cycle_tab(true, cx)))
            .on_action(cx.listener(|this, _: &PreviousTab, _, cx| this.cycle_tab(false, cx)))
            // Neither the sidebar nor its search field is drawn over a
            // remote desktop in full screen.
            .on_action(cx.listener(|this, _: &ToggleSidebar, window, cx| {
                if this.full_screen_session(window, cx).is_none() {
                    this.toggle_sidebar(cx);
                }
            }))
            .on_action(cx.listener(|this, _: &NewLocalTerminal, _, cx| this.open_local_terminal(cx)))
            .on_action(cx.listener(|this, _: &FocusSearch, window, cx| {
                if this.full_screen_session(window, cx).is_none() {
                    this.focus_search(window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &CloseTab, _, cx| this.close_active_tab(cx)))
            .on_action(cx.listener(|this, tab: &GoToTab, _, cx| {
                if shortcuts::keystroke_types_text() || !this.go_to_tab(tab.0, cx) {
                    cx.propagate();
                }
            }))
            .on_action(cx.listener(|this, _: &ReconnectTab, _, cx| {
                if !this.reconnect_active(cx) {
                    cx.propagate();
                }
            }))
            .on_action(
                cx.listener(|this, _: &ToggleFullScreen, window, cx| this.toggle_full_screen(window, cx)),
            )
            .when(self.sidebar_open && full_screen.is_none(), |root| {
                root.child(self.render_sidebar(cx))
            })
            .when(full_screen.is_some(), |root| {
                root.on_mouse_move(cx.listener(Self::track_full_screen_pointer))
            })
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    // Many tabs scroll instead of widening the content
                    // past the window.
                    .min_w(px(0.0))
                    .h_full()
                    .when(full_screen.is_none(), |column| {
                        column.child(self.render_tabs(window, cx))
                    })
                    .child(div().flex_1().overflow_hidden().child(content)),
            );
        if let Some(bar) = full_screen.and_then(|session| self.render_full_screen_bar(session, cx)) {
            root = root.child(bar);
        }
        // Notices float over the content instead of taking a row of the
        // layout: showing or hiding one never resizes the session.
        if let Some(notices) = self.render_notices(cx) {
            root = root.child(notices);
        }
        if let Some(overlay) = overlay {
            root = root.child(overlay);
        } else if let Some(menu) = self.render_session_menu(window, cx) {
            root = root.child(menu);
        } else if let Some(menu) = self.render_profile_menu(cx) {
            root = root.child(menu);
        } else if let Some(menu) = self.render_shell_menu(cx) {
            root = root.child(menu);
        }
        root
    }
}
