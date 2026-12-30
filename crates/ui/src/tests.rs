//! Headless UI tests on GPUI's test platform: they build the real views,
//! run layout and paint, and drive the main flows (profile creation,
//! credential prompt, session tab, background, explicit close, search,
//! connection menu, shortcuts, keyboard launcher, recent connections,
//! remembered layout).

mod bulk_import;
mod connections;
mod credential_retry;
mod dashboard;
mod file_explorer;
mod language;
mod launcher;
mod layout;
mod local_terminal;
mod profile_editor;
mod prompts;
mod rdp;
mod selection;
mod tabs;
mod terminal;
mod text_input;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use application::{
    AppConfig, AppPaths, SecretUpdate, Services, UiPrefs, WindowId, WindowMode, WindowPlacement,
};
use credentials::{CredentialKey, CredentialStore, MemoryStore};
use domain::{
    ConnectionGroup, ConnectionOptions, ConnectionProfile, FailureKind, GroupId, ProfileDraft, Protocol,
    SavedWorkspace, SecretString, SessionId, SessionStatus, SshAuthMethod,
};
use gpui::{AppContext, Entity, Focusable, TestAppContext, VisualTestContext, px, size};
use storage::Store;

use crate::root::{BuildInfo, Dialog, RootView, ToggleFullScreen, ToggleSidebar};
use crate::state::{AppState, LayoutPrefs, NoticeLevel};

fn wait_until(
    cx: &mut VisualTestContext,
    what: &str,
    mut condition: impl FnMut(&mut VisualTestContext) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        cx.run_until_parked();
        if condition(cx) {
            return;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Private temporary directory of a test (removed by `Harness::shutdown`).
fn harness_dir(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!("pearl-ui-{name}-{}", std::process::id()))
}

/// Services, app state and one root window, wired as in `run`.
struct Harness {
    runtime: tokio::runtime::Runtime,
    services: Services,
    state: Entity<AppState>,
    window_id: WindowId,
    root: Entity<RootView>,
    credentials: Arc<MemoryStore>,
    dir: PathBuf,
}

impl Harness {
    fn new<'a>(cx: &'a mut TestAppContext, name: &str) -> (Self, &'a mut VisualTestContext) {
        Self::with_layout(cx, name, None)
    }

    /// Like [`Harness::new`]; `layout` is applied as at start-up. The root
    /// view observes its window bounds and the window is registered, as in
    /// `open_window`.
    fn with_layout<'a>(
        cx: &'a mut TestAppContext,
        name: &str,
        layout: Option<LayoutPrefs>,
    ) -> (Self, &'a mut VisualTestContext) {
        Self::with_config(cx, name, layout, &AppConfig::default())
    }

    fn with_config<'a>(
        cx: &'a mut TestAppContext,
        name: &str,
        layout: Option<LayoutPrefs>,
        config: &AppConfig,
    ) -> (Self, &'a mut VisualTestContext) {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("runtime");
        let dir = harness_dir(name);
        let credentials = Arc::new(MemoryStore::default());
        let (services, streams) = {
            let _guard = runtime.enter();
            Services::new(
                config,
                Store::open_in_memory().expect("store"),
                credentials.clone(),
                AppPaths {
                    freerdp_dir: dir.join("freerdp"),
                    downloads_dir: dir.join("downloads"),
                },
                runtime.handle().clone(),
            )
        };
        cx.update(crate::text_input::bind_keys);
        cx.update(crate::root::bind_keys);
        let state: Entity<AppState> = cx.new(|_| {
            let state = AppState::new(services.clone());
            match layout {
                Some(layout) => state.with_layout(layout),
                None => state,
            }
        });

        // Event pumps, as in `run`.
        let application::EventStreams {
            sessions: mut session_events,
            app: mut app_events,
        } = streams;
        let pump_state = state.clone();
        cx.update(|cx| {
            cx.spawn(async move |cx| {
                while let Some(event) = session_events.recv().await {
                    if pump_state
                        .update(cx, |s, cx| s.on_session_event(event, cx))
                        .is_err()
                    {
                        break;
                    }
                }
            })
            .detach();
        });
        let pump_state = state.clone();
        cx.update(|cx| {
            cx.spawn(async move |cx| {
                while let Some(event) = app_events.recv().await {
                    if pump_state.update(cx, |s, cx| s.on_app_event(event, cx)).is_err() {
                        break;
                    }
                }
            })
            .detach();
        });

        let window_id = state.update(cx, |s, _| s.workspace.add_window());
        let root_state = state.clone();
        let (root, cx) = cx.add_window_view(|window, cx| {
            let mut root = RootView::new(window_id, root_state, cx);
            root.observe_window_layout(window, cx);
            root
        });
        let handle = cx.update(|window, _| window.window_handle());
        state.update(cx, |s, _| {
            s.windows.insert(window_id, handle);
        });
        let harness = Self {
            runtime,
            services,
            state,
            window_id,
            root,
            credentials,
            dir,
        };
        (harness, cx)
    }

    /// Saves an SSH profile to a closed local port through the editor, so a
    /// connection fails fast and deterministically. A non-empty `password`
    /// is saved in the (in-memory) credential store.
    fn create_ssh_profile(&self, cx: &mut VisualTestContext, password: &str) -> ConnectionProfile {
        let closed_port = {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
            listener.local_addr().expect("addr").port()
        };
        self.root
            .update(cx, |root, cx| root.new_profile(Protocol::Ssh, None, cx));
        cx.run_until_parked();
        let editor = self
            .root
            .read_with(cx, |root, _| root.editor.clone())
            .expect("editor open");
        editor.update(cx, |editor, cx| {
            editor.name.update(cx, |i, cx| i.set_text("Local test", cx));
            editor.host.update(cx, |i, cx| i.set_text("127.0.0.1", cx));
            editor
                .port
                .update(cx, |i, cx| i.set_text(closed_port.to_string(), cx));
            editor.username.update(cx, |i, cx| i.set_text("tester", cx));
            editor
                .secret
                .update(cx, |i, cx| i.set_text(password.to_owned(), cx));
            editor.save(cx);
        });
        let (state, root) = (&self.state, &self.root);
        wait_until(cx, "profile saved", |cx| {
            state.read_with(cx, |s, _| s.catalog.profiles.len() == 1)
                && root.read_with(cx, |r, _| r.editor.is_none())
        });
        state.read_with(cx, |s, _| s.catalog.profiles[0].clone())
    }

    /// Waits for the first session to fail with "connection refused" and
    /// returns its id.
    fn wait_refused_session(&self, cx: &mut VisualTestContext) -> SessionId {
        let state = &self.state;
        wait_until(cx, "session failure", |cx| {
            state.read_with(cx, |s, _| {
                s.sessions
                    .first()
                    .is_some_and(|info| matches!(info.snapshot.status, SessionStatus::Failed(_)))
            })
        });
        let (session, status) = state.read_with(cx, |s, _| {
            let info = &s.sessions[0];
            (info.snapshot.id, info.snapshot.status.clone())
        });
        assert!(matches!(status, SessionStatus::Failed(f) if f.kind == FailureKind::ConnectionRefused));
        session
    }

    /// Saves a profile directly through the services and reloads the
    /// catalog.
    fn add_profile(
        &self,
        cx: &mut VisualTestContext,
        name: &str,
        host: &str,
        tags: &[&str],
        group: Option<GroupId>,
    ) -> ConnectionProfile {
        let mut draft = ProfileDraft::new(Protocol::Ssh);
        draft.name = name.to_owned();
        draft.host = host.to_owned();
        draft.username = "tester".to_owned();
        draft.tags = tags.iter().map(|t| (*t).to_owned()).collect();
        draft.group_id = group;
        let profile = self
            .runtime
            .block_on(self.services.save_profile(None, draft, SecretUpdate::Keep))
            .expect("save profile");
        self.reload(cx);
        profile
    }

    /// Saves an SSH profile to a closed local port directly through the
    /// services (a connection fails fast); `password` is saved when not
    /// empty.
    fn add_closed_profile(
        &self,
        cx: &mut VisualTestContext,
        name: &str,
        password: &str,
    ) -> ConnectionProfile {
        let closed_port = {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
            listener.local_addr().expect("addr").port()
        };
        let mut draft = ProfileDraft::new(Protocol::Ssh);
        draft.name = name.to_owned();
        draft.host = "127.0.0.1".to_owned();
        draft.port = closed_port;
        draft.username = "tester".to_owned();
        if let ConnectionOptions::Ssh(ssh) = &mut draft.options {
            ssh.connect_timeout_secs = 5;
        }
        let secret = if password.is_empty() {
            SecretUpdate::Keep
        } else {
            SecretUpdate::Set(SecretString::from(password))
        };
        let profile = self
            .runtime
            .block_on(self.services.save_profile(None, draft, secret))
            .expect("save profile");
        self.reload(cx);
        profile
    }

    /// Profiles of the tabs of the test window, in tab order.
    fn tab_profiles(&self, cx: &mut VisualTestContext) -> Vec<domain::ProfileId> {
        self.state.read_with(cx, |s, _| {
            s.workspace
                .window(self.window_id)
                .map(|w| {
                    w.tabs
                        .iter()
                        .filter_map(|id| s.session(*id).map(|i| i.snapshot.profile_id))
                        .collect()
                })
                .unwrap_or_default()
        })
    }

    /// Saves a group directly through the services and reloads the catalog.
    fn add_group(&self, cx: &mut VisualTestContext, id: GroupId, name: &str) {
        self.runtime
            .block_on(self.services.save_group(ConnectionGroup {
                id,
                name: name.to_owned(),
            }))
            .expect("save group");
        self.reload(cx);
    }

    /// Reloads the catalog and waits until the state has it.
    fn reload(&self, cx: &mut VisualTestContext) {
        let expected = self.runtime.block_on(self.services.load()).expect("load");
        self.state.update(cx, |s, cx| s.reload_catalog(cx));
        let state = &self.state;
        wait_until(cx, "catalog reloaded", |cx| {
            state.read_with(cx, |s, _| s.catalog == expected)
        });
    }

    fn sessions_alive(&self, sessions: &[SessionId]) -> bool {
        sessions
            .iter()
            .all(|id| self.services.sessions().snapshot(*id).is_some())
    }

    fn active_tab(&self, cx: &mut VisualTestContext) -> Option<SessionId> {
        self.state.read_with(cx, |s, _| {
            s.workspace.window(self.window_id).and_then(|w| w.active)
        })
    }

    fn shutdown(self) {
        self.runtime
            .block_on(self.services.shutdown(Duration::from_secs(2)));
        let _ = std::fs::remove_dir_all(self.dir);
    }
}

#[gpui::test]
fn main_flows_render_and_keep_sessions_explicit(cx: &mut TestAppContext) {
    let (h, cx) = Harness::new(cx, "main-flows");
    let (state, root, services, window_id) =
        (h.state.clone(), h.root.clone(), h.services.clone(), h.window_id);

    // 1. Create an SSH profile without a saved password.
    let profile = h.create_ssh_profile(cx, "");
    assert!(!profile.has_saved_secret);

    // 2. Connect: no saved password, so the credentials dialog appears.
    root.update(cx, |root, cx| root.connect(profile.clone(), cx));
    wait_until(cx, "credentials dialog", |cx| {
        root.read_with(cx, |r, _| matches!(r.dialog, Some(Dialog::Credentials { .. })))
    });
    let secret = root.read_with(cx, |r, _| match &r.dialog {
        Some(Dialog::Credentials { secret, .. }) => secret.clone(),
        _ => unreachable!(),
    });
    secret.update(cx, |i, cx| i.set_text("not-used", cx));
    root.update(cx, |root, cx| root.submit_credentials(cx));
    // The typed secret is wiped from the field once submitted.
    assert_eq!(secret.read_with(cx, |i, _| i.text().to_owned()), "");

    // 3. The session opens in a tab of this window and fails (refused).
    let session = h.wait_refused_session(cx);
    let tabs = state.read_with(cx, |s, _| s.workspace.window(window_id).cloned().expect("window"));
    assert_eq!(tabs.active, Some(session));
    // The root view rendered the session: its terminal view exists and its
    // canvas went through layout (the PTY size was computed).
    cx.run_until_parked();
    let Some(crate::state::SessionView::Terminal(view)) =
        state.read_with(cx, |s, _| s.existing_view(session))
    else {
        panic!("terminal view not rendered");
    };
    let (cols, rows) = view.read_with(cx, |v, _| v.laid_out_size());
    assert!(cols > 10 && rows > 5, "terminal laid out as {cols}x{rows}");

    // 4. Sending to the background keeps the session; reattaching works.
    root.update(cx, |root, cx| root.detach(session, cx));
    cx.run_until_parked();
    assert_eq!(
        state.read_with(cx, |s, _| s.workspace.detached().to_vec()),
        vec![session]
    );
    assert!(services.sessions().snapshot(session).is_some());
    root.update(cx, |root, cx| root.activate(session, cx));
    cx.run_until_parked();
    assert!(state.read_with(cx, |s, _| s.workspace.detached().is_empty()));

    // 5. Explicit close removes the session everywhere.
    state.update(cx, |s, cx| s.close_session(session, cx));
    wait_until(cx, "session removed", |cx| {
        state.read_with(cx, |s, _| s.sessions.is_empty())
    });
    assert!(services.sessions().snapshot(session).is_none());
    assert_eq!(
        state.read_with(cx, |s, _| s.workspace.window(window_id).map(|t| t.tabs.len())),
        Some(0)
    );

    h.shutdown();
}

/// Regression: with a saved secret no dialog is shown and the connection
/// starts from inside the `AppState` update of the credential check. It used
/// to update `AppState` again there and abort with a GPUI double lease.
#[gpui::test]
fn connect_with_saved_password_opens_session_without_dialog(cx: &mut TestAppContext) {
    let (h, cx) = Harness::new(cx, "saved-secret");
    let profile = h.create_ssh_profile(cx, "saved-test-secret");
    assert!(profile.has_saved_secret);

    h.root.update(cx, |root, cx| root.connect(profile.clone(), cx));
    let session = h.wait_refused_session(cx);

    assert!(h.root.read_with(cx, |r, _| r.dialog.is_none()));
    let tabs = h.state.read_with(cx, |s, _| {
        s.workspace.window(h.window_id).cloned().expect("window")
    });
    assert_eq!(tabs.active, Some(session));
    h.shutdown();
}

/// Gives the keyboard focus to the connection search field.
fn focus_search(root: &Entity<RootView>, cx: &mut VisualTestContext) {
    let handle = root.read_with(cx, |r, cx| r.search.focus_handle(cx));
    cx.update(|window, _| window.focus(&handle));
    cx.run_until_parked();
}

/// Waits until the interface knows that `session` has `status`.
fn wait_status(h: &Harness, cx: &mut VisualTestContext, session: SessionId, status: &SessionStatus) {
    wait_until(cx, status.name(), |cx| {
        h.state.read_with(cx, |s, _| {
            s.session(session).is_some_and(|i| i.snapshot.status == *status)
        })
    });
}

/// Clicks the element with this debug selector, which must be drawn inside
/// the window.
fn click_inside(cx: &mut VisualTestContext, selector: &'static str) {
    let window = cx.update(|window, _| window.viewport_size());
    let bounds = cx.debug_bounds(selector).expect(selector);
    assert!(
        bounds.left() >= px(0.0)
            && bounds.top() >= px(0.0)
            && bounds.right() <= window.width
            && bounds.bottom() <= window.height,
        "{selector} outside the window: {bounds:?}"
    );
    cx.simulate_click(bounds.center(), gpui::Modifiers::default());
    cx.run_until_parked();
}
