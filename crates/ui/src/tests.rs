//! Headless UI tests on GPUI's test platform: they build the real views,
//! run layout and paint, and drive the main flows (profile creation,
//! credential prompt, session tab, background, explicit close).

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use application::{AppConfig, AppPaths, Services, WindowId};
use credentials::MemoryStore;
use domain::{ConnectionProfile, FailureKind, Protocol, SessionId, SessionStatus};
use gpui::{AppContext, Entity, TestAppContext, VisualTestContext};
use storage::Store;

use crate::root::{Dialog, RootView};
use crate::state::AppState;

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

/// Services, app state and one root window, wired as in `run`.
struct Harness {
    runtime: tokio::runtime::Runtime,
    services: Services,
    state: Entity<AppState>,
    window_id: WindowId,
    root: Entity<RootView>,
    dir: PathBuf,
}

impl Harness {
    fn new<'a>(cx: &'a mut TestAppContext, name: &str) -> (Self, &'a mut VisualTestContext) {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("runtime");
        let dir = std::env::temp_dir().join(format!("rm-ui-{name}-{}", std::process::id()));
        let (services, streams) = {
            let _guard = runtime.enter();
            Services::new(
                &AppConfig::default(),
                Store::open_in_memory().expect("store"),
                Arc::new(MemoryStore::default()),
                AppPaths {
                    freerdp_dir: dir.join("freerdp"),
                    downloads_dir: dir.join("downloads"),
                },
                runtime.handle().clone(),
            )
        };
        cx.update(crate::text_input::bind_keys);
        let state: Entity<AppState> = cx.new(|_| AppState::new(services.clone()));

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
        let (root, cx) = cx.add_window_view(|_, cx| RootView::new(window_id, root_state, cx));
        let harness = Self {
            runtime,
            services,
            state,
            window_id,
            root,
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
            .update(cx, |root, cx| root.new_profile(Protocol::Ssh, cx));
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
