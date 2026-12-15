//! Root view of a window: profile sidebar, session tabs, content area and
//! dialogs.
//!
//! The session content uses all the space below the tab bar. The status of
//! a session is shown on its tab and on its connection in the sidebar; its
//! actions are in a menu opened from the tab ("⋯" or right click). A
//! connection of the sidebar has its own menu (right click).

mod about;
mod credentials;
mod profile_menu;
mod send_keys;
mod shortcuts;
mod sidebar;
mod workspaces;

use application::{
    ConnectCredentials, CredentialNeed, TrustDecision, TrustPrompt, TrustReason, TrustSubject, WindowId,
    WindowMode, WindowPlacement,
};
use std::collections::VecDeque;

use domain::{
    ConnectionProfile, GroupId, ProfileId, Protocol, SavedWorkspace, SavedWorkspaceId, SessionId,
    SessionKind, SessionStatus,
};
use gpui::{
    AnyElement, App, AppContext, Bounds, Context, Entity, FocusHandle, Focusable, FontWeight, MouseButton,
    MouseDownEvent, Pixels, Point, SharedString, Size, Subscription, WeakEntity, Window, WindowBounds,
    WindowOptions, anchored, deferred, div, point, prelude::*, px, size,
};
use storage::KnownHost;

pub use about::BuildInfo;

use crate::brand;
use crate::profile_editor::{EditorEvent, ProfileEditor};
use crate::state::{AppState, NoticeLevel, ReconnectAction, SessionView, UpdatePhase};
use crate::text_input::{Submitted, TextInput};
use crate::theme;
use crate::widgets::{button, danger_button, small_button, tooltip};

pub(crate) enum Dialog {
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
    Transfer {
        export: bool,
        path: Entity<TextInput>,
        _submit: Subscription,
    },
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
/// Default size of a new window.
const DEFAULT_WINDOW_SIZE: Size<Pixels> = size(px(1280.0), px(820.0));
/// Minimum size of a window.
const MIN_WINDOW_SIZE: Size<Pixels> = size(px(720.0), px(480.0));
/// Largest remembered window size accepted (logical pixels).
const MAX_WINDOW_EXTENT: f32 = 16_384.0;
/// Part of a restored window that must lie on a display so it can be
/// grabbed and moved.
const MIN_VISIBLE_PART: Size<Pixels> = size(px(120.0), px(60.0));

pub(crate) use credentials::RetryPrompt;
pub use shortcuts::bind_keys;
pub(crate) use shortcuts::{NextTab, PreviousTab, ToggleFullScreen, ToggleSidebar};

/// Root view of one window.
pub struct RootView {
    window_id: WindowId,
    state: Entity<AppState>,
    pub(crate) editor: Option<Entity<ProfileEditor>>,
    pub(crate) dialog: Option<Dialog>,
    pub(crate) session_menu: Option<SessionMenu>,
    pub(crate) profile_menu: Option<ProfileMenu>,
    /// Session whose "Send keys" menu is open (always the active tab, see
    /// `send_keys`).
    pub(crate) keys_menu: Option<SessionId>,
    /// The connections sidebar is shown (per window). Hiding it gives the
    /// whole window to the session; the tabs stay at the top.
    pub(crate) sidebar_open: bool,
    /// Connection search field of the sidebar (per window).
    pub(crate) search: Entity<TextInput>,
    focus_handle: FocusHandle,
    focus_active: bool,
    /// Give the focus to the secret field of the credentials dialog.
    focus_credentials: bool,
    /// The credentials dialog opened by itself, not on a click.
    credentials_unasked: bool,
    /// Connections waiting to be started, one after the other (opening a
    /// saved workspace).
    pub(crate) connect_queue: VecDeque<ConnectionProfile>,
    /// A queued connection is being started.
    pub(crate) queue_busy: bool,
    _subscriptions: Vec<Subscription>,
}

/// Opens a new window. Returns its identifier.
///
/// The first window takes the remembered placement when it is still sane;
/// other windows open centred.
pub fn open_window(state: Entity<AppState>, cx: &mut App) -> Option<WindowId> {
    let (window_id, remembered) = state.update(cx, |s, _| {
        let remembered = s.windows.is_empty().then(|| s.layout_prefs().window).flatten();
        (s.workspace.add_window(), remembered)
    });
    let displays: Vec<Bounds<Pixels>> = cx.displays().iter().map(|d| d.bounds()).collect();
    let window_bounds = remembered
        .and_then(|placement| restored_bounds(&placement, &displays))
        .unwrap_or_else(|| WindowBounds::Windowed(Bounds::centered(None, DEFAULT_WINDOW_SIZE, cx)));
    let handle = cx
        .open_window(
            WindowOptions {
                window_bounds: Some(window_bounds),
                titlebar: Some(gpui::TitlebarOptions {
                    title: Some(brand::PRODUCT.into()),
                    ..Default::default()
                }),
                window_min_size: Some(MIN_WINDOW_SIZE),
                app_id: Some(brand::APP_ID.into()),
                ..Default::default()
            },
            |window, cx| {
                let view = cx.new(|cx| {
                    let mut root = RootView::new(window_id, state.clone(), cx);
                    root.observe_window_layout(window, cx);
                    root
                });
                let close_state = state.clone();
                window.on_window_should_close(cx, move |window, cx| {
                    let placement = placement_of(window.window_bounds());
                    close_state.update(cx, |s, cx| {
                        s.remember_window(window_id, placement, cx);
                        should_close_window(s, window_id, cx)
                    })
                });
                view
            },
        )
        .ok()?;
    state.update(cx, |s, _| {
        s.windows.insert(window_id, handle.into());
    });
    Some(window_id)
}

/// Decides whether a window may close. Sessions shown by a closing window
/// are moved to the background list, never terminated implicitly. The last
/// window asks for explicit confirmation when sessions are open.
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
                    format!("Cannot connect to “{}”: {err}", profile.name),
                    cx,
                ),
            }
            state.reload_catalog(cx);
            workspaces::connect_step_done_later(root, cx);
        },
    );
}

fn should_close_window(state: &mut AppState, window_id: WindowId, cx: &mut Context<AppState>) -> bool {
    let other_windows = state.windows.keys().filter(|w| **w != window_id).count();
    if other_windows == 0 && state.open_session_count() > 0 {
        // Show the quit confirmation in this window instead of closing.
        state.pending_quit_request = Some(window_id);
        cx.notify();
        return false;
    }
    let moved = state.workspace.close_window(window_id);
    state.windows.remove(&window_id);
    if !moved.is_empty() {
        state.notify_user(
            NoticeLevel::Info,
            format!("{} session(s) moved to the background.", moved.len()),
            cx,
        );
    }
    if state.windows.is_empty() {
        state.flush_prefs();
        cx.quit();
    }
    true
}

/// Remembered form of GPUI window bounds.
fn placement_of(bounds: WindowBounds) -> WindowPlacement {
    let (rect, mode) = match bounds {
        WindowBounds::Windowed(rect) => (rect, WindowMode::Windowed),
        WindowBounds::Maximized(rect) => (rect, WindowMode::Maximized),
        WindowBounds::Fullscreen(rect) => (rect, WindowMode::FullScreen),
    };
    WindowPlacement {
        x: f32::from(rect.origin.x),
        y: f32::from(rect.origin.y),
        width: f32::from(rect.size.width),
        height: f32::from(rect.size.height),
        mode,
    }
}

/// Window bounds for a remembered placement, or `None` when it is not
/// sane: a size below the minimum or absurdly large, non-finite values, or
/// a window that would not be visible on any of `displays`.
fn restored_bounds(placement: &WindowPlacement, displays: &[Bounds<Pixels>]) -> Option<WindowBounds> {
    let values = [placement.x, placement.y, placement.width, placement.height];
    if values
        .iter()
        .any(|v| !v.is_finite() || v.abs() > MAX_WINDOW_EXTENT * 8.0)
    {
        return None;
    }
    let min_width = f32::from(MIN_WINDOW_SIZE.width);
    let min_height = f32::from(MIN_WINDOW_SIZE.height);
    if !(min_width..=MAX_WINDOW_EXTENT).contains(&placement.width)
        || !(min_height..=MAX_WINDOW_EXTENT).contains(&placement.height)
    {
        return None;
    }
    let rect = Bounds {
        origin: point(px(placement.x), px(placement.y)),
        size: size(px(placement.width), px(placement.height)),
    };
    let visible = displays.iter().any(|display| {
        let common = rect.intersect(display);
        common.size.width >= MIN_VISIBLE_PART.width && common.size.height >= MIN_VISIBLE_PART.height
    });
    if !visible {
        return None;
    }
    Some(match placement.mode {
        WindowMode::Windowed => WindowBounds::Windowed(rect),
        WindowMode::Maximized => WindowBounds::Maximized(rect),
        WindowMode::FullScreen => WindowBounds::Fullscreen(rect),
    })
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
        let search = cx.new(|cx| TextInput::new(cx, "Search connections"));
        let observe_search = cx.observe(&search, |_, _, cx| cx.notify());
        let sidebar_open = state.read(cx).layout_prefs().sidebar_open;
        Self {
            window_id,
            state,
            editor: None,
            dialog: None,
            session_menu: None,
            profile_menu: None,
            keys_menu: None,
            sidebar_open,
            search,
            focus_handle: cx.focus_handle(),
            focus_active: false,
            focus_credentials: false,
            credentials_unasked: false,
            connect_queue: VecDeque::new(),
            queue_busy: false,
            _subscriptions: vec![observe, observe_search],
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
                        state.notify_user(NoticeLevel::Error, format!("Cannot connect: {err}"), cx);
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

    fn open_transfer(&mut self, export: bool, cx: &mut Context<Self>) {
        let default = self
            .state
            .read(cx)
            .services
            .downloads_dir()
            .join(format!("{}-profiles.json", brand::APP_ID))
            .display()
            .to_string();
        let path = cx.new(|cx| TextInput::new(cx, "File path").with_text(default));
        let submit = cx.subscribe(&path, |this: &mut Self, _, _: &Submitted, cx| {
            this.run_transfer(cx)
        });
        self.dialog = Some(Dialog::Transfer {
            export,
            path,
            _submit: submit,
        });
        cx.notify();
    }

    fn run_transfer(&mut self, cx: &mut Context<Self>) {
        let Some(Dialog::Transfer { export, path, .. }) = self.dialog.take() else {
            return;
        };
        let path = std::path::PathBuf::from(path.read(cx).text().trim());
        self.state.update(cx, |state, cx| {
            let services = state.services.clone();
            if export {
                state.run_async(
                    cx,
                    async move { services.export_to(path).await },
                    |state, result, cx| match result {
                        Ok(n) => state.notify_user(
                            NoticeLevel::Info,
                            format!("{n} profile(s) exported (without any password)."),
                            cx,
                        ),
                        Err(err) => {
                            state.notify_user(NoticeLevel::Error, format!("Export failed: {err}"), cx)
                        }
                    },
                );
            } else {
                state.run_async(
                    cx,
                    async move { services.import_from(path).await },
                    |state, result, cx| match result {
                        Ok(report) => {
                            let mut text = format!("{} profile(s) imported", report.imported);
                            if !report.rejected.is_empty() {
                                text.push_str(&format!(
                                    ", {} invalid entr(y/ies) skipped",
                                    report.rejected.len()
                                ));
                            }
                            text.push('.');
                            state.notify_user(NoticeLevel::Info, text, cx);
                            state.reload_catalog(cx);
                        }
                        Err(err) => {
                            state.notify_user(NoticeLevel::Error, format!("Import failed: {err}"), cx)
                        }
                    },
                );
            }
        });
        cx.notify();
    }

    pub(crate) fn open_known_hosts(&mut self, cx: &mut Context<Self>) {
        self.dialog = Some(Dialog::KnownHosts(None));
        let root = cx.entity().downgrade();
        self.state.update(cx, |state, cx| {
            let services = state.services.clone();
            state.run_async(
                cx,
                async move { services.known_hosts().await },
                move |state, result, cx| match result {
                    Ok(hosts) => {
                        let _ = root.update(cx, |root, cx| {
                            if let Some(Dialog::KnownHosts(slot)) = &mut root.dialog {
                                *slot = Some(hosts);
                            }
                            cx.notify();
                        });
                    }
                    Err(err) => state.notify_user(NoticeLevel::Error, format!("{err}"), cx),
                },
            );
        });
        cx.notify();
    }

    fn forget_host(&mut self, host: KnownHost, cx: &mut Context<Self>) {
        let root = cx.entity().downgrade();
        self.state.update(cx, |state, cx| {
            let services = state.services.clone();
            state.run_async(
                cx,
                async move {
                    services
                        .forget_known_host(host.protocol, host.host.clone(), host.port)
                        .await?;
                    services.known_hosts().await
                },
                move |state, result, cx| match result {
                    Ok(hosts) => {
                        let _ = root.update(cx, |root, cx| {
                            root.dialog = Some(Dialog::KnownHosts(Some(hosts)));
                            cx.notify();
                        });
                    }
                    Err(err) => state.notify_user(NoticeLevel::Error, format!("{err}"), cx),
                },
            );
        });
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

    /// Enters or leaves full screen. Sessions are not affected; the RDP
    /// view reports its new size.
    pub(crate) fn toggle_full_screen(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.session_menu = None;
        window.toggle_fullscreen();
        cx.notify();
    }

    // ----- rendering --------------------------------------------------------

    fn render_tabs(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let state = self.state.read(cx);
        let tabs = state
            .workspace
            .window(self.window_id)
            .cloned()
            .unwrap_or_default();
        let sidebar_open = self.sidebar_open;
        let full_screen = window.is_fullscreen();
        let toggle = div()
            .flex()
            .flex_row()
            .flex_none()
            .items_center()
            .justify_center()
            .gap_1()
            .px(px(5.0))
            .h_full()
            .border_r_1()
            .border_color(theme::border())
            .child(
                tab_icon("sidebar-toggle", if sidebar_open { "«" } else { "»" })
                    .w(px(26.0))
                    .h(px(26.0))
                    .tooltip(tooltip(if sidebar_open {
                        "Hide the connections (Ctrl+Alt+B)"
                    } else {
                        "Show the connections (Ctrl+Alt+B)"
                    }))
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_sidebar(cx))),
            )
            .child(
                tab_icon("full-screen-toggle", "⛶")
                    .w(px(26.0))
                    .h(px(26.0))
                    .when(full_screen, |s| s.text_color(theme::accent()))
                    .tooltip(tooltip(if full_screen {
                        "Exit full screen (F11 or Ctrl+Alt+Enter)"
                    } else {
                        "Full screen (F11 or Ctrl+Alt+Enter)"
                    }))
                    .on_click(cx.listener(|this, _, window, cx| this.toggle_full_screen(window, cx))),
            );
        let mut bar = div()
            .id("tab-bar")
            .flex()
            .flex_row()
            .flex_1()
            .h_full()
            .overflow_x_scroll();
        for (index, id) in tabs.tabs.iter().copied().enumerate() {
            let Some(info) = state.session(id) else {
                continue;
            };
            let active = tabs.active == Some(id);
            let dragged = DraggedTab {
                session: id,
                label: info.label(),
                status: info.snapshot.status.clone(),
            };
            bar = bar.child(
                div()
                    .id(SharedString::from(format!("tab-{id}")))
                    .on_drag(dragged, |dragged: &DraggedTab, _, _, cx: &mut App| {
                        cx.new(|_| dragged.clone())
                    })
                    .drag_over::<DraggedTab>(move |s, dragged: &DraggedTab, _, _| {
                        if dragged.session == id {
                            s
                        } else {
                            s.bg(theme::accent_soft())
                        }
                    })
                    .on_drop(cx.listener(move |this, dragged: &DraggedTab, _, cx| {
                        this.place_tab(dragged.session, index, cx);
                    }))
                    .flex()
                    .flex_row()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .gap_2()
                    .h_full()
                    .pl_3()
                    .pr_1()
                    .min_w(px(120.0))
                    .max_w(px(260.0))
                    .bg(if active {
                        theme::background()
                    } else {
                        theme::panel()
                    })
                    .when(active, |s| s.border_b_2().border_color(theme::accent()))
                    .when(!active, |s| s.border_b_2().border_color(theme::panel()))
                    .hover(|s| s.bg(theme::background()))
                    .cursor_pointer()
                    .tooltip(tooltip(info.snapshot.status.to_string()))
                    .on_click(cx.listener(move |this, _, _, cx| this.activate(id, cx)))
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                            this.open_session_menu(id, event.position, cx);
                        }),
                    )
                    .child(status_dot(&info.snapshot.status))
                    .when(info.snapshot.kind == SessionKind::Files, |tab| {
                        tab.child(
                            div()
                                .flex_none()
                                .px_1()
                                .rounded_sm()
                                .border_1()
                                .border_color(theme::border())
                                .text_xs()
                                .text_color(theme::muted())
                                .child("Files"),
                        )
                    })
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.0))
                            .text_sm()
                            .text_color(if active { theme::text() } else { theme::muted() })
                            .truncate()
                            .child(info.label()),
                    )
                    .child(
                        tab_icon(SharedString::from(format!("tab-menu-{id}")), "⋯")
                            .tooltip(tooltip("Session actions"))
                            .on_click(cx.listener(move |this, event: &gpui::ClickEvent, _, cx| {
                                cx.stop_propagation();
                                this.open_session_menu(id, event.position(), cx);
                            })),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("tab-close-{id}")))
                            .flex()
                            .flex_none()
                            .items_center()
                            .justify_center()
                            .w(px(20.0))
                            .h(px(20.0))
                            .rounded_sm()
                            .text_color(theme::muted())
                            .hover(|s| s.bg(theme::surface_hover()).text_color(theme::text()))
                            .child("×")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.dialog = Some(Dialog::CloseSession(id));
                                cx.notify();
                            })),
                    ),
            );
        }
        // Dropping a tab after the last one moves it to the end.
        bar = bar.child(
            div()
                .id("tab-bar-end")
                .flex_1()
                .min_w(px(24.0))
                .h_full()
                .drag_over::<DraggedTab>(|s, _, _, _| s.bg(theme::accent_soft()))
                .on_drop(cx.listener(|this, dragged: &DraggedTab, _, cx| {
                    this.place_tab(dragged.session, usize::MAX, cx);
                })),
        );
        div()
            .flex()
            .flex_row()
            .flex_none()
            .h(px(36.0))
            .bg(theme::panel())
            .border_b_1()
            .border_color(theme::border())
            .child(toggle)
            .child(bar)
            .children(self.render_keys_button(cx))
            .into_any_element()
    }

    /// Moves a dragged tab to `index` in this window's tab bar (see
    /// [`application::Workspace::place_tab`]). Only the view moves.
    pub(crate) fn place_tab(&mut self, session: SessionId, index: usize, cx: &mut Context<Self>) {
        let window_id = self.window_id;
        self.state.update(cx, |s, cx| {
            if s.workspace.place_tab(window_id, session, index) {
                cx.notify();
            }
        });
        cx.notify();
    }

    /// Shows or hides the connections sidebar of this window. Sessions are
    /// not affected; the RDP view reports its new size.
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

    /// Banner shown only when a session is not connected (failure or
    /// disconnection), with the actions to recover. Connected sessions use
    /// the whole area.
    fn render_status_banner(&self, id: SessionId, cx: &mut Context<Self>) -> Option<AnyElement> {
        let state = self.state.read(cx);
        let status = state.session(id)?.snapshot.status.clone();
        let (text, failed) = match &status {
            SessionStatus::Failed(failure) => (failure.to_string(), true),
            SessionStatus::Disconnected => ("Disconnected.".to_owned(), false),
            _ => return None,
        };
        let reconnect = state.reconnect_action(id).map(|action| match action {
            ReconnectAction::Reconnect => "Reconnect",
            ReconnectAction::AskCredentials(retry) => credentials::ask_label(retry.need),
        });
        Some(
            div()
                .flex()
                .flex_row()
                .flex_none()
                .items_center()
                .justify_center()
                .gap_3()
                .px_4()
                .py_2()
                .bg(if failed {
                    theme::danger_soft()
                } else {
                    theme::panel()
                })
                .border_b_1()
                .border_color(if failed { theme::danger() } else { theme::border() })
                .text_sm()
                .text_color(theme::text())
                .child(div().min_w(px(0.0)).text_center().child(text))
                .when_some(reconnect, |row, label| {
                    row.child(
                        small_button("banner-reconnect", label)
                            .debug_selector(|| "banner-reconnect".into())
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.reconnect_session(id, cx);
                            })),
                    )
                })
                .child(
                    small_button("banner-close", "Close").on_click(cx.listener(move |this, _, _, cx| {
                        this.dialog = Some(Dialog::CloseSession(id));
                        cx.notify();
                    })),
                )
                .into_any_element(),
        )
    }

    /// The actions menu of a session, with a transparent backdrop that
    /// closes it on any click outside.
    fn render_session_menu(&self, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let menu = self.session_menu.as_ref()?;
        let id = menu.session;
        let state = self.state.read(cx);
        let info = state.session(id)?;
        let status = info.snapshot.status.clone();
        let label = info.label();
        let terminal = match state.existing_view(id) {
            Some(SessionView::Terminal(t)) => Some(t),
            _ => None,
        };
        let explorer_profile = state
            .catalog
            .profiles
            .iter()
            .find(|p| p.id == info.snapshot.profile_id)
            .filter(|p| terminal.is_some() && p.protocol() == Protocol::Ssh)
            .cloned();

        let mut items = div()
            .id("session-menu")
            .debug_selector(|| "session-menu".into())
            .occlude()
            .flex()
            .flex_col()
            .w(px(MENU_WIDTH))
            .p_1()
            .rounded_lg()
            .bg(theme::panel())
            .border_1()
            .border_color(theme::border())
            .shadow_lg()
            .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                this.session_menu = None;
                cx.notify();
            }))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .px_2()
                    .pt_1()
                    .pb_2()
                    .mb_1()
                    .border_b_1()
                    .border_color(theme::border())
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme::text())
                            .truncate()
                            .child(label),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_2()
                            .text_xs()
                            .text_color(theme::status_color(&status))
                            .child(status_dot(&status))
                            .child(status.to_string()),
                    ),
            );

        if status.is_active() {
            items = items.child(
                menu_item("menu-disconnect", "Disconnect", false).on_click(cx.listener(
                    move |this, _, _, cx| {
                        this.session_menu = None;
                        this.disconnect_session(id, cx);
                        cx.notify();
                    },
                )),
            );
        }
        if state.reconnect_action(id).is_some() {
            items = items.child(
                menu_item("menu-reconnect", "Reconnect", false).on_click(cx.listener(
                    move |this, _, _, cx| {
                        this.session_menu = None;
                        this.reconnect_session(id, cx);
                        cx.notify();
                    },
                )),
            );
        }
        if let Some(terminal) = terminal {
            let copy = terminal.clone();
            let paste = terminal.clone();
            items = items
                .child(
                    menu_item("menu-copy", "Copy  (Ctrl+Shift+C)", false).on_click(cx.listener(
                        move |this, _, _, cx| {
                            this.session_menu = None;
                            copy.update(cx, |v, cx| v.copy_selection(cx));
                            cx.notify();
                        },
                    )),
                )
                .child(
                    menu_item("menu-paste", "Paste  (Ctrl+Shift+V)", false).on_click(cx.listener(
                        move |this, _, _, cx| {
                            this.session_menu = None;
                            paste.update(cx, |v, cx| v.paste(cx));
                            cx.notify();
                        },
                    )),
                );
            if terminal.read(cx).sftp_available() && status == SessionStatus::Connected {
                let label = if terminal.read(cx).sftp_open() {
                    "Hide files"
                } else {
                    "Files (SFTP)"
                };
                items = items.child(menu_item("menu-files", label, false).on_click(cx.listener(
                    move |this, _, _, cx| {
                        this.session_menu = None;
                        terminal.update(cx, |v, cx| v.toggle_sftp(cx));
                        cx.notify();
                    },
                )));
            }
        }
        if let Some(profile) = explorer_profile {
            items = items.child(
                menu_item("menu-file-explorer", "Open file explorer", false).on_click(cx.listener(
                    move |this, _, _, cx| {
                        this.session_menu = None;
                        this.open_file_explorer(profile.clone(), cx);
                        cx.notify();
                    },
                )),
            );
        }
        if self.keys_target(cx) == Some(id) {
            items = self.render_session_keys(items, id, menu.show_keys, cx);
        }
        let full_screen_label = if window.is_fullscreen() {
            "Exit full screen"
        } else {
            "Full screen"
        };
        items = items
            .child(menu_separator())
            .child(
                menu_item("menu-full-screen", full_screen_label, false).on_click(cx.listener(
                    |this, _, window, cx| {
                        this.toggle_full_screen(window, cx);
                    },
                )),
            )
            .child(
                menu_item("menu-detach", "Send to background", false).on_click(cx.listener(
                    move |this, _, _, cx| {
                        this.session_menu = None;
                        this.detach(id, cx);
                        cx.notify();
                    },
                )),
            )
            .child(
                menu_item("menu-window", "Move to a new window", false).on_click(cx.listener(
                    move |this, _, _, cx| {
                        this.session_menu = None;
                        this.move_to_new_window(id, cx);
                        cx.notify();
                    },
                )),
            )
            .child(menu_separator())
            .child(
                menu_item("menu-close", "Close session…", true).on_click(cx.listener(
                    move |this, _, _, cx| {
                        this.session_menu = None;
                        this.dialog = Some(Dialog::CloseSession(id));
                        cx.notify();
                    },
                )),
            );

        Some(
            deferred(
                anchored()
                    .position(menu.position)
                    .snap_to_window_with_margin(px(8.0))
                    .child(items),
            )
            .with_priority(1)
            .into_any_element(),
        )
    }

    fn render_welcome(&self) -> AnyElement {
        div()
            .flex()
            .flex_col()
            .size_full()
            .items_center()
            .justify_center()
            .p_6()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap_3()
                    .max_w(px(460.0))
                    .px_8()
                    .py_8()
                    .rounded_lg()
                    .bg(theme::panel())
                    .border_1()
                    .border_color(theme::border())
                    .text_center()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .items_center()
                            .gap_1()
                            .child(
                                div()
                                    .text_xl()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme::text())
                                    .child(brand::PRODUCT_SHORT),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme::muted())
                                    .child(format!("by {}", brand::COMPANY)),
                            ),
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(theme::muted())
                            .child("Select a connection and press Connect, or create a new one."),
                    )
                    .child(
                        div().text_xs().text_color(theme::muted()).child(
                            "Sessions keep running when you switch tabs or send them to the background.",
                        ),
                    ),
            )
            .into_any_element()
    }

    fn render_prompt(&self, prompt: &TrustPrompt, cx: &mut Context<Self>) -> AnyElement {
        let (title, lines, changed) = prompt_content(prompt);
        let mut body = div()
            .flex()
            .flex_col()
            .gap_1()
            .p_3()
            .rounded_md()
            .bg(theme::background())
            .border_1()
            .border_color(theme::border());
        for line in lines {
            body = body.child(div().text_sm().child(line));
        }
        let mut actions = actions_row().child(
            button("trust-reject", "Reject (do not connect)", !changed).on_click(cx.listener(
                |this, _, _, cx| {
                    this.state
                        .update(cx, |s, cx| s.answer_prompt(TrustDecision::Reject, cx));
                },
            )),
        );
        if changed {
            actions = actions.child(
                danger_button("trust-replace", "Replace the trusted key and connect").on_click(cx.listener(
                    |this, _, _, cx| {
                        this.state
                            .update(cx, |s, cx| s.answer_prompt(TrustDecision::AcceptAndRemember, cx));
                    },
                )),
            );
        } else {
            actions = actions
                .child(
                    button("trust-once", "Accept once", false).on_click(cx.listener(|this, _, _, cx| {
                        this.state
                            .update(cx, |s, cx| s.answer_prompt(TrustDecision::AcceptOnce, cx));
                    })),
                )
                .child(
                    button("trust-save", "Accept and remember", false).on_click(cx.listener(
                        |this, _, _, cx| {
                            this.state
                                .update(cx, |s, cx| s.answer_prompt(TrustDecision::AcceptAndRemember, cx));
                        },
                    )),
                );
        }
        // Red strip only for a changed key (possible interception); a
        // first-seen key gets a plain dialog.
        modal_frame(
            title,
            div()
                .flex()
                .flex_col()
                .gap_2()
                .child(body)
                .child(actions)
                .into_any_element(),
            changed.then(theme::danger),
        )
    }

    fn render_dialog(&self, dialog: &Dialog, cx: &mut Context<Self>) -> AnyElement {
        match dialog {
            Dialog::Credentials { .. } => self.render_credentials(dialog, cx),
            Dialog::CloseSession(id) => {
                let id = *id;
                let label = self
                    .state
                    .read(cx)
                    .session(id)
                    .map(|s| s.label())
                    .unwrap_or_default();
                let body = div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(div().text_sm().text_center().child(format!("Close “{label}”?")))
                    .child(div().text_xs().text_center().text_color(theme::muted()).child(
                        "Closing ends the remote session. Sending it to the background keeps it connected.",
                    ))
                    .child(
                        actions_row()
                            .child(
                                danger_button("close-confirm", "Close session").on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        this.dialog = None;
                                        this.state.update(cx, |s, cx| s.close_session(id, cx));
                                        cx.notify();
                                    },
                                )),
                            )
                            .child(
                                button("close-bg", "Send to background", false).on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        this.dialog = None;
                                        this.detach(id, cx);
                                        cx.notify();
                                    },
                                )),
                            )
                            .child(button("close-cancel", "Cancel", false).on_click(cx.listener(
                                |this, _, _, cx| {
                                    this.dialog = None;
                                    cx.notify();
                                },
                            ))),
                    );
                plain_modal("Close session", body.into_any_element())
            }
            Dialog::Transfer { export, path, .. } => {
                let (title, hint, action) = if *export {
                    (
                        "Export profiles",
                        "Profiles and groups are written as JSON. Passwords and passphrases are never exported.",
                        "Export",
                    )
                } else {
                    (
                        "Import profiles",
                        "Only Pearl Solutions Remote Client JSON exports (including those of its former name, Remote Manager) are accepted. Invalid entries are skipped; existing profiles are never overwritten.",
                        "Import",
                    )
                };
                let body = div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .text_xs()
                            .text_center()
                            .text_color(theme::muted())
                            .child(hint),
                    )
                    .child(path.clone())
                    .child(
                        actions_row()
                            .child(button("transfer-run", action, true).on_click(cx.listener(
                                |this, _, _, cx| {
                                    this.run_transfer(cx);
                                },
                            )))
                            .child(button("transfer-cancel", "Cancel", false).on_click(cx.listener(
                                |this, _, _, cx| {
                                    this.dialog = None;
                                    cx.notify();
                                },
                            ))),
                    );
                modal(title, body.into_any_element(), theme::accent())
            }
            Dialog::About { copied } => self.render_about(*copied, cx),
            Dialog::KnownHosts(hosts) => {
                let mut body = div()
                    .id("known-hosts")
                    .flex()
                    .flex_col()
                    .gap_1()
                    .max_h(px(420.0))
                    .overflow_y_scroll();
                match hosts {
                    None => {
                        body = body.child(
                            div()
                                .py_4()
                                .text_sm()
                                .text_center()
                                .text_color(theme::muted())
                                .child("Loading…"),
                        )
                    }
                    Some(hosts) if hosts.is_empty() => {
                        body = body.child(
                            div()
                                .py_4()
                                .text_sm()
                                .text_center()
                                .text_color(theme::muted())
                                .child("No trusted server yet."),
                        );
                    }
                    Some(hosts) => {
                        for (index, host) in hosts.iter().enumerate() {
                            let forget = host.clone();
                            body = body.child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .justify_between()
                                    .gap_2()
                                    .child(
                                        div()
                                            .flex()
                                            .flex_col()
                                            .child(div().text_sm().child(format!(
                                                "{} {}:{} ({})",
                                                host.protocol, host.host, host.port, host.key_type
                                            )))
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .text_color(theme::muted())
                                                    .child(host.fingerprint.clone()),
                                            ),
                                    )
                                    .child(small_button(("forget", index), "Forget").on_click(cx.listener(
                                        move |this, _, _, cx| this.forget_host(forget.clone(), cx),
                                    ))),
                            );
                        }
                    }
                }
                let content = div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(body)
                    .child(
                        actions_row().child(button("hosts-close", "Close", false).on_click(cx.listener(
                            |this, _, _, cx| {
                                this.dialog = None;
                                cx.notify();
                            },
                        ))),
                    );
                modal("Trusted servers", content.into_any_element(), theme::accent())
            }
            Dialog::GroupName {
                group, name, error, ..
            } => {
                let title = if group.is_some() {
                    "Rename group"
                } else {
                    "New group"
                };
                let mut body = div().flex().flex_col().gap_2().child(name.clone());
                if let Some(error) = error {
                    body = body.child(
                        div()
                            .text_xs()
                            .text_center()
                            .text_color(theme::danger())
                            .child(error.clone()),
                    );
                }
                body = body.child(
                    actions_row()
                        .child(
                            button(
                                "group-save",
                                if group.is_some() { "Rename" } else { "Create" },
                                true,
                            )
                            .on_click(cx.listener(|this, _, _, cx| this.submit_group_dialog(cx))),
                        )
                        .child(button("group-cancel", "Cancel", false).on_click(cx.listener(
                            |this, _, _, cx| {
                                this.dialog = None;
                                cx.notify();
                            },
                        ))),
                );
                modal(title, body.into_any_element(), theme::accent())
            }
            Dialog::DeleteGroup { id, name, count } => {
                let id = *id;
                let detail = match count {
                    0 => "The group is empty.".to_owned(),
                    1 => "Its connection is kept and becomes ungrouped.".to_owned(),
                    n => format!("Its {n} connections are kept and become ungrouped."),
                };
                let body = div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .text_sm()
                            .text_center()
                            .child(format!("Delete the group “{name}”?")),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_center()
                            .text_color(theme::muted())
                            .child(detail),
                    )
                    .child(
                        actions_row()
                            .child(
                                danger_button("group-delete-confirm", "Delete group")
                                    .on_click(cx.listener(move |this, _, _, cx| this.delete_group(id, cx))),
                            )
                            .child(
                                button("group-delete-cancel", "Cancel", false).on_click(cx.listener(
                                    |this, _, _, cx| {
                                        this.dialog = None;
                                        cx.notify();
                                    },
                                )),
                            ),
                    );
                plain_modal("Delete group", body.into_any_element())
            }
            Dialog::WorkspaceName {
                workspace,
                name,
                error,
                ..
            } => {
                let renaming = self
                    .state
                    .read(cx)
                    .catalog
                    .workspaces
                    .iter()
                    .any(|w| w.id == workspace.id);
                let title = if renaming {
                    "Rename workspace"
                } else {
                    "Save tabs as a workspace"
                };
                let count = workspace.profiles.len();
                let mut body = div().flex().flex_col().gap_2();
                if !renaming {
                    body = body.child(
                        div()
                            .text_xs()
                            .text_center()
                            .text_color(theme::muted())
                            .child(format!(
                                "{count} connection(s), in tab order. Opening the workspace connects them all."
                            )),
                    );
                }
                body = body.child(name.clone());
                if let Some(error) = error {
                    body = body.child(
                        div()
                            .text_xs()
                            .text_center()
                            .text_color(theme::danger())
                            .child(error.clone()),
                    );
                }
                body = body.child(
                    actions_row()
                        .child(
                            button("workspace-save", if renaming { "Rename" } else { "Save" }, true)
                                .on_click(cx.listener(|this, _, _, cx| this.submit_workspace_dialog(cx))),
                        )
                        .child(button("workspace-cancel", "Cancel", false).on_click(cx.listener(
                            |this, _, _, cx| {
                                this.dialog = None;
                                cx.notify();
                            },
                        ))),
                );
                modal(title, body.into_any_element(), theme::accent())
            }
            Dialog::DeleteWorkspace { id, name } => {
                let id = *id;
                let body =
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(
                            div()
                                .text_sm()
                                .text_center()
                                .child(format!("Delete the workspace “{name}”?")),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_center()
                                .text_color(theme::muted())
                                .child("Its connections and open sessions are kept."),
                        )
                        .child(
                            actions_row()
                                .child(
                                    danger_button("workspace-delete-confirm", "Delete workspace").on_click(
                                        cx.listener(move |this, _, _, cx| this.delete_workspace(id, cx)),
                                    ),
                                )
                                .child(button("workspace-delete-cancel", "Cancel", false).on_click(
                                    cx.listener(|this, _, _, cx| {
                                        this.dialog = None;
                                        cx.notify();
                                    }),
                                )),
                        );
                plain_modal("Delete workspace", body.into_any_element())
            }
            Dialog::DeleteProfile { id, name, sessions } => {
                let id = *id;
                let sessions_text = match sessions {
                    0 => "It has no open session.".to_owned(),
                    1 => "Its open session keeps running until you close it.".to_owned(),
                    n => format!("Its {n} open sessions keep running until you close them."),
                };
                let body =
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(
                            div()
                                .text_sm()
                                .text_center()
                                .child(format!("Delete the connection “{name}”?")),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_center()
                                .text_color(theme::muted())
                                .child(sessions_text),
                        )
                        .child(
                            div().text_xs().text_center().text_color(theme::muted()).child(
                                "Its saved password or passphrase is removed from the system keychain.",
                            ),
                        )
                        .child(
                            actions_row()
                                .child(
                                    danger_button("profile-delete-confirm", "Delete connection").on_click(
                                        cx.listener(move |this, _, _, cx| this.delete_profile(id, cx)),
                                    ),
                                )
                                .child(button("profile-delete-cancel", "Cancel", false).on_click(
                                    cx.listener(|this, _, _, cx| {
                                        this.dialog = None;
                                        cx.notify();
                                    }),
                                )),
                        );
                plain_modal("Delete connection", body.into_any_element())
            }
            Dialog::Quit => {
                let count = self.state.read(cx).open_session_count();
                let body = div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(div().text_sm().text_center().child(format!(
                        "{count} session(s) are open. Quitting closes all of them."
                    )))
                    .child(
                        actions_row()
                            .child(
                                danger_button("quit-confirm", "Close all sessions and quit")
                                    .on_click(cx.listener(|this, _, _, cx| this.quit_all(cx))),
                            )
                            .child(button("quit-cancel", "Cancel", false).on_click(cx.listener(
                                |this, _, _, cx| {
                                    this.dialog = None;
                                    cx.notify();
                                },
                            ))),
                    );
                plain_modal("Quit Pearl Solutions Remote Client", body.into_any_element())
            }
            Dialog::RestartForUpdate => {
                let count = self.state.read(cx).open_session_count();
                let body = div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(div().text_sm().text_center().child(format!(
                        "{count} session(s) are open. Restarting to finish the update closes all of them."
                    )))
                    .child(
                        actions_row()
                            .child(
                                danger_button("restart-confirm", "Close all sessions and restart")
                                    .on_click(cx.listener(|this, _, _, cx| this.restart_now(cx))),
                            )
                            .child(button("restart-later", "Later", false).on_click(cx.listener(
                                |this, _, _, cx| {
                                    this.dialog = None;
                                    cx.notify();
                                },
                            ))),
                    );
                plain_modal("Restart to update", body.into_any_element())
            }
        }
    }

    fn render_notices(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let state = self.state.read(cx);
        let transfers: Vec<_> = state.transfers.values().cloned().collect();
        let notices = state.notices.clone();
        let update = self.render_update(cx);
        if transfers.is_empty() && notices.is_empty() && update.is_none() {
            return None;
        }
        let mut column = div()
            .absolute()
            .bottom_3()
            .right_3()
            .w(px(380.0))
            .flex()
            .flex_col()
            .gap_1()
            .children(update);
        for transfer in transfers {
            column = column.child(
                div()
                    .text_xs()
                    .text_center()
                    .text_color(theme::muted())
                    .child(format!(
                        "{}: {} / {} bytes",
                        transfer.name,
                        transfer.done,
                        transfer
                            .total
                            .map(|t| t.to_string())
                            .unwrap_or_else(|| "?".into())
                    )),
            );
        }
        for notice in notices {
            let id = notice.id;
            let (bg, edge) = match notice.level {
                NoticeLevel::Info => (theme::surface(), theme::border()),
                NoticeLevel::Error => (theme::danger_soft(), theme::danger()),
            };
            column = column.child(
                div()
                    .id(SharedString::from(format!("notice-{id}")))
                    // The remote desktop below neither gets the clicks nor
                    // shows its cursor.
                    .occlude()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .min_h(px(36.0))
                    .pl_4()
                    .pr_2()
                    .py_1()
                    .rounded_md()
                    .bg(bg)
                    .border_1()
                    .border_color(edge)
                    .text_sm()
                    .text_color(theme::text())
                    .child(div().flex_1().min_w(px(0.0)).text_center().child(notice.text))
                    .child(
                        div()
                            .id(SharedString::from(format!("notice-close-{id}")))
                            .flex()
                            .flex_none()
                            .items_center()
                            .justify_center()
                            .w(px(22.0))
                            .h(px(22.0))
                            .rounded_sm()
                            .cursor_pointer()
                            .text_color(theme::muted())
                            .hover(|s| s.bg(theme::surface_hover()).text_color(theme::text()))
                            .child("×")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.state.update(cx, |s, cx| s.dismiss_notice(id, cx));
                            })),
                    ),
            );
        }
        Some(column.into_any_element())
    }
}

impl RootView {
    /// Card offering a newer version (ADR 0018).
    fn render_update(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let offer = self.state.read(cx).update.clone()?;
        let (title, detail) = match offer.phase {
            UpdatePhase::Offered => (
                format!("Version {} is available.", offer.version),
                offer.error.clone(),
            ),
            UpdatePhase::Installing { done, total } => (
                format!("Downloading version {}…", offer.version),
                Some(match total {
                    Some(total) if total > 0 => format!("{}%", done.saturating_mul(100) / total),
                    _ => format!("{} MiB", done / (1024 * 1024)),
                }),
            ),
            UpdatePhase::Installed => (
                format!("Version {} is installed.", offer.version),
                Some("Restart to use it.".to_owned()),
            ),
        };
        let mut actions = div().flex().flex_row().flex_wrap().justify_center().gap_2();
        match offer.phase {
            UpdatePhase::Offered => {
                if offer.installable {
                    let window = self.window_id;
                    let label = if offer.error.is_some() {
                        "Retry"
                    } else {
                        "Install and restart"
                    };
                    actions = actions.child(button("update-install", label, true).on_click(cx.listener(
                        move |this, _, _, cx| {
                            this.state.update(cx, |s, cx| s.install_update(window, cx));
                        },
                    )));
                }
            }
            UpdatePhase::Installing { .. } => {}
            UpdatePhase::Installed => {
                actions = actions.child(
                    button("update-restart", "Restart now", true)
                        .on_click(cx.listener(|this, _, _, cx| this.restart_for_update(cx))),
                );
            }
        }
        if !offer.page_url.is_empty() {
            let url = offer.page_url.clone();
            actions = actions.child(
                button("update-notes", "Release notes", false).on_click(move |_, _, cx| cx.open_url(&url)),
            );
        }
        if !matches!(offer.phase, UpdatePhase::Installing { .. }) {
            actions = actions.child(button("update-later", "Later", false).on_click(cx.listener(
                |this, _, _, cx| {
                    this.state.update(cx, |s, cx| s.dismiss_update(cx));
                },
            )));
        }
        let failed = offer.error.is_some() && offer.phase == UpdatePhase::Offered;
        Some(
            div()
                .id("update-card")
                .occlude()
                .flex()
                .flex_col()
                .gap_2()
                .p_3()
                .rounded_md()
                .bg(theme::surface())
                .border_1()
                .border_color(if failed { theme::danger() } else { theme::border() })
                .text_sm()
                .text_color(theme::text())
                .child(
                    div()
                        .text_center()
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .child(title),
                )
                .children(detail.map(|detail| {
                    div()
                        .text_xs()
                        .text_center()
                        .text_color(if failed { theme::danger() } else { theme::muted() })
                        .child(detail)
                }))
                .child(actions)
                .into_any_element(),
        )
    }
}

/// A dialog with a thin coloured strip at the top (accent colour, or
/// danger for a changed SSH host key).
fn modal(title: &str, body: AnyElement, accent: gpui::Rgba) -> AnyElement {
    modal_frame(title, body, Some(accent))
}

/// A dialog without the coloured strip.
fn plain_modal(title: &str, body: AnyElement) -> AnyElement {
    modal_frame(title, body, None)
}

fn modal_frame(title: &str, body: AnyElement, accent: Option<gpui::Rgba>) -> AnyElement {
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
                // Thin strip: accent for regular dialogs, red for a changed
                // SSH host key; confirmations have none.
                .when_some(accent, |frame, accent| {
                    frame.child(div().h(px(3.0)).w_full().bg(accent))
                })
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
fn menu_item(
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
fn menu_item_disabled(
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

/// Small square button of a tab.
fn tab_icon(id: impl Into<gpui::ElementId>, glyph: &'static str) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id.into())
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .w(px(20.0))
        .h(px(20.0))
        .rounded_sm()
        .text_color(theme::muted())
        .hover(|s| s.bg(theme::surface_hover()).text_color(theme::text()))
        .child(glyph)
}

/// A centred, wrapping row of dialog buttons.
fn actions_row() -> gpui::Div {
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
                        .flex_1()
                        .overflow_hidden()
                        .child(body),
                )
                .into_any_element()
        } else {
            self.render_welcome()
        };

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
            .on_action(cx.listener(|this, _: &NextTab, _, cx| this.cycle_tab(true, cx)))
            .on_action(cx.listener(|this, _: &PreviousTab, _, cx| this.cycle_tab(false, cx)))
            .on_action(cx.listener(|this, _: &ToggleSidebar, _, cx| this.toggle_sidebar(cx)))
            .on_action(
                cx.listener(|this, _: &ToggleFullScreen, window, cx| this.toggle_full_screen(window, cx)),
            )
            .when(self.sidebar_open, |root| root.child(self.render_sidebar(cx)))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    // Many tabs scroll instead of widening the content
                    // past the window.
                    .min_w(px(0.0))
                    .h_full()
                    .child(self.render_tabs(window, cx))
                    .child(div().flex_1().overflow_hidden().child(content)),
            );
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
        }
        root
    }
}

/// Title, detail lines and whether the identity changed, for a trust prompt.
pub(crate) fn prompt_content(prompt: &TrustPrompt) -> (&'static str, Vec<String>, bool) {
    match (&prompt.subject, &prompt.reason) {
        (TrustSubject::SshHostKey(key), reason) => {
            let changed = matches!(reason, TrustReason::Changed { .. });
            let mut lines = vec![
                format!("Host: {}:{}", key.host, key.port),
                format!("Key type: {}", key.algorithm),
                format!("Fingerprint: {}", key.fingerprint),
            ];
            match reason {
                TrustReason::Changed { previous_fingerprint } => {
                    lines.push(format!("Previously trusted: {previous_fingerprint}"));
                    lines.push("The server key CHANGED. This may be an attack (man-in-the-middle). Only replace it if you know the server was reinstalled or its key rotated.".into());
                }
                TrustReason::Unknown { other_keys_known } => {
                    lines.push("This server has never been seen. Compare the fingerprint with the one provided by its administrator.".into());
                    if *other_keys_known {
                        lines.push("Keys of another type are already trusted for this host.".into());
                    }
                }
            }
            (
                if changed {
                    "SSH host key changed"
                } else {
                    "Unknown SSH host key"
                },
                lines,
                changed,
            )
        }
        (TrustSubject::RdpCertificate(cert), reason) => {
            let changed = matches!(reason, TrustReason::Changed { .. });
            let mut lines = vec![
                format!("Host: {}:{}", cert.host, cert.port),
                format!("Common name: {}", cert.common_name),
                format!("Subject: {}", cert.subject),
                format!("Issuer: {}", cert.issuer),
                format!("Fingerprint: {}", cert.fingerprint),
            ];
            if cert.name_mismatch {
                lines.push("Warning: the certificate name does not match the host.".into());
            }
            if let TrustReason::Changed { previous_fingerprint } = reason {
                lines.push(format!("Previously trusted: {previous_fingerprint}"));
                lines.push("The certificate CHANGED. Only replace it if you know it was renewed.".into());
            } else {
                lines.push(
                    "The certificate could not be verified by the system (self-signed or unknown authority)."
                        .into(),
                );
            }
            (
                if changed {
                    "RDP certificate changed"
                } else {
                    "Untrusted RDP certificate"
                },
                lines,
                changed,
            )
        }
        (TrustSubject::TlsCertificate(cert), reason) => {
            let changed = matches!(reason, TrustReason::Changed { .. });
            let mut lines = vec![
                format!("Host: {}:{}", cert.host, cert.port),
                format!("Common name: {}", cert.common_name),
                format!("Subject: {}", cert.subject),
                format!("Issuer: {}", cert.issuer),
                format!("Problem: the certificate is {}.", cert.problem.describe()),
                format!("Fingerprint: {}", cert.fingerprint),
            ];
            if cert.name_mismatch {
                lines.push("Warning: the certificate name does not match the host.".into());
            }
            if let TrustReason::Changed { previous_fingerprint } = reason {
                lines.push(format!("Previously trusted: {previous_fingerprint}"));
                lines.push("The certificate CHANGED. This may be an attack (man-in-the-middle). Only replace it if you know it was renewed.".into());
            } else {
                lines.push("The system could not verify this certificate. Nothing, not even your user name, is sent until you decide.".into());
            }
            (
                if changed {
                    "FTPS certificate changed"
                } else {
                    "Untrusted FTPS certificate"
                },
                lines,
                changed,
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn display(x: f32, y: f32, width: f32, height: f32) -> Bounds<Pixels> {
        Bounds {
            origin: point(px(x), px(y)),
            size: size(px(width), px(height)),
        }
    }

    fn placement(x: f32, y: f32, width: f32, height: f32, mode: WindowMode) -> WindowPlacement {
        WindowPlacement {
            x,
            y,
            width,
            height,
            mode,
        }
    }

    #[test]
    fn window_bounds_round_trip_through_placement() {
        let rect = display(100.0, 50.0, 1200.0, 800.0);
        for bounds in [
            WindowBounds::Windowed(rect),
            WindowBounds::Maximized(rect),
            WindowBounds::Fullscreen(rect),
        ] {
            let restored = restored_bounds(&placement_of(bounds), &[display(0.0, 0.0, 1920.0, 1080.0)]);
            assert_eq!(restored, Some(bounds));
        }
    }

    #[test]
    fn insane_placements_fall_back_to_the_default() {
        let screens = [
            display(0.0, 0.0, 1920.0, 1080.0),
            display(1920.0, 0.0, 1280.0, 1024.0),
        ];
        let ok = |p: WindowPlacement| restored_bounds(&p, &screens).is_some();
        // Sane, including on the second display.
        assert!(ok(placement(10.0, 10.0, 1280.0, 820.0, WindowMode::Windowed)));
        assert!(ok(placement(2000.0, 100.0, 900.0, 700.0, WindowMode::Maximized)));
        // Partly off screen but still reachable.
        assert!(ok(placement(-600.0, 900.0, 800.0, 600.0, WindowMode::Windowed)));
        // Below the minimum size, or absurdly large.
        assert!(!ok(placement(10.0, 10.0, 719.0, 600.0, WindowMode::Windowed)));
        assert!(!ok(placement(10.0, 10.0, 800.0, 479.0, WindowMode::Windowed)));
        assert!(!ok(placement(0.0, 0.0, 0.0, 0.0, WindowMode::Windowed)));
        assert!(!ok(placement(0.0, 0.0, 100_000.0, 800.0, WindowMode::Windowed)));
        // Non-finite values.
        assert!(!ok(placement(f32::NAN, 0.0, 800.0, 600.0, WindowMode::Windowed)));
        assert!(!ok(placement(
            0.0,
            0.0,
            f32::INFINITY,
            600.0,
            WindowMode::Windowed
        )));
        // On no display (unplugged monitor), or only a sliver visible.
        assert!(!ok(placement(5000.0, 100.0, 800.0, 600.0, WindowMode::Windowed)));
        assert!(!ok(placement(-790.0, 100.0, 800.0, 600.0, WindowMode::Windowed)));
        assert!(!ok(placement(100.0, 1060.0, 800.0, 600.0, WindowMode::Windowed)));
        // No display information: never trust the placement.
        assert!(restored_bounds(&placement(10.0, 10.0, 1280.0, 820.0, WindowMode::Windowed), &[]).is_none());
    }
}
