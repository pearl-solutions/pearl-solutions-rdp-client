//! Headless UI tests on GPUI's test platform: they build the real views,
//! run layout and paint, and drive the main flows (profile creation,
//! credential prompt, session tab, background, explicit close, search,
//! connection menu, shortcuts, remembered layout).

mod credential_retry;
mod file_explorer;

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
                &AppConfig::default(),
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

/// Opens the group dialog (create or rename), types `name` and submits it.
fn submit_group_name(root: &Entity<RootView>, cx: &mut VisualTestContext, name: &str) {
    let input = root.read_with(cx, |r, _| match &r.dialog {
        Some(Dialog::GroupName { name, .. }) => name.clone(),
        _ => panic!("group dialog not open"),
    });
    input.update(cx, |i, cx| i.set_text(name.to_owned(), cx));
    root.update(cx, |root, cx| root.submit_group_dialog(cx));
}

#[gpui::test]
fn groups_organize_connections_without_losing_them(cx: &mut TestAppContext) {
    let (h, cx) = Harness::new(cx, "groups");
    let (state, root) = (h.state.clone(), h.root.clone());
    let profile = h.create_ssh_profile(cx, "");

    // Create a group.
    root.update(cx, |root, cx| root.open_group_dialog(None, cx));
    submit_group_name(&root, cx, "Servers");
    wait_until(cx, "group created", |cx| {
        state.read_with(cx, |s, _| s.catalog.groups.len() == 1)
    });
    assert!(root.read_with(cx, |r, _| r.dialog.is_none()));
    let group = state.read_with(cx, |s, _| s.catalog.groups[0].clone());
    assert_eq!(group.name, "Servers");

    // A second group with the same name (any case) is refused in place.
    root.update(cx, |root, cx| root.open_group_dialog(None, cx));
    submit_group_name(&root, cx, "servers");
    cx.run_until_parked();
    assert!(root.read_with(cx, |r, _| matches!(
        &r.dialog,
        Some(Dialog::GroupName { error: Some(_), .. })
    )));
    root.update(cx, |root, _| root.dialog = None);

    // Move the connection into the group (what a drop does).
    root.update(cx, |root, cx| root.move_profile(profile.id, Some(group.id), cx));
    wait_until(cx, "profile moved", |cx| {
        state.read_with(cx, |s, _| s.catalog.profiles[0].group_id == Some(group.id))
    });
    // No connection left outside a group: no empty "Ungrouped" section.
    let sections = root.read_with(cx, |r, cx| r.visible_sections(cx));
    assert_eq!(
        sections.iter().map(|s| s.group).collect::<Vec<_>>(),
        vec![Some(group.id)]
    );

    // Collapse and expand; the sidebar renders in both states.
    state.update(cx, |s, cx| s.toggle_group(Some(group.id), cx));
    cx.run_until_parked();
    assert!(state.read_with(cx, |s, _| s.is_group_collapsed(Some(group.id))));
    state.update(cx, |s, cx| s.toggle_group(Some(group.id), cx));
    cx.run_until_parked();
    assert!(!state.read_with(cx, |s, _| s.is_group_collapsed(Some(group.id))));

    // Rename.
    root.update(cx, |root, cx| root.open_group_dialog(Some(group.clone()), cx));
    submit_group_name(&root, cx, "Production");
    wait_until(cx, "group renamed", |cx| {
        state.read_with(cx, |s, _| {
            s.catalog.groups.first().is_some_and(|g| g.name == "Production")
        })
    });
    assert_eq!(state.read_with(cx, |s, _| s.catalog.groups[0].id), group.id);

    // Delete: the connection is kept and becomes ungrouped.
    root.update(cx, |root, cx| root.delete_group(group.id, cx));
    wait_until(cx, "group deleted", |cx| {
        state.read_with(cx, |s, _| s.catalog.groups.is_empty())
    });
    let profiles = state.read_with(cx, |s, _| s.catalog.profiles.clone());
    assert_eq!(profiles.len(), 1);
    assert_eq!(profiles[0].group_id, None);
    h.shutdown();
}

#[gpui::test]
fn a_click_on_a_connection_connects_it(cx: &mut TestAppContext) {
    let (h, cx) = Harness::new(cx, "click-connects");
    let profile = h.create_ssh_profile(cx, "saved-test-secret");
    cx.run_until_parked();
    let selector: &'static str = Box::leak(format!("profile-{}", profile.id).into_boxed_str());
    let bounds = cx.debug_bounds(selector).expect("connection row drawn");
    cx.simulate_click(bounds.center(), gpui::Modifiers::default());
    h.wait_refused_session(cx);
    assert!(
        h.state
            .read_with(cx, |s, _| s.profile_session(profile.id).is_some())
    );
    // The click connects; it does not open the form.
    assert!(h.root.read_with(cx, |r, _| r.editor.is_none()));
    h.shutdown();
}

/// Sets the text of an input of the open export/import dialog.
fn set_transfer_field(
    root: &Entity<RootView>,
    cx: &mut VisualTestContext,
    field: fn(&crate::root::TransferDialog) -> &Entity<crate::text_input::TextInput>,
    text: &str,
) {
    root.update(cx, |r, cx| {
        let Some(Dialog::Transfer(dialog)) = &r.dialog else {
            panic!("transfer dialog expected");
        };
        field(dialog).update(cx, |i, cx| i.set_text(text.to_owned(), cx));
    });
    cx.run_until_parked();
}

#[gpui::test]
fn connections_round_trip_through_an_encrypted_archive(cx: &mut TestAppContext) {
    let (h, cx) = Harness::new(cx, "archive");
    let profile = h.create_ssh_profile(cx, "saved-test-secret");
    let click = |cx: &mut VisualTestContext, selector: &'static str| {
        let bounds = cx.debug_bounds(selector).expect(selector);
        cx.simulate_click(bounds.center(), gpui::Modifiers::default());
        cx.run_until_parked();
    };
    std::fs::create_dir_all(&h.dir).expect("test dir");
    let archive = h.dir.join("connections.psrc").display().to_string();

    // Export, from the button at the bottom of the sidebar. A short or
    // mistyped password keeps the dialog open.
    click(cx, "export-button");
    set_transfer_field(&h.root, cx, |d| &d.path, &archive);
    set_transfer_field(&h.root, cx, |d| &d.password, "short");
    click(cx, "transfer-run");
    let error = |cx: &mut VisualTestContext| {
        h.root.read_with(cx, |r, _| match &r.dialog {
            Some(Dialog::Transfer(d)) => d.error.clone(),
            _ => None,
        })
    };
    assert!(error(cx).is_some_and(|e| e.contains("at least")));
    set_transfer_field(&h.root, cx, |d| &d.password, "archive-password");
    set_transfer_field(&h.root, cx, |d| &d.confirm, "archive-passw0rd");
    click(cx, "transfer-run");
    assert!(error(cx).is_some_and(|e| e.contains("differ")));
    set_transfer_field(&h.root, cx, |d| &d.confirm, "archive-password");
    click(cx, "transfer-secrets");
    click(cx, "transfer-run");
    assert!(h.root.read_with(cx, |r, _| r.dialog.is_none()));
    let notices = |cx: &mut VisualTestContext| -> Vec<String> {
        h.state
            .read_with(cx, |s, _| s.notices.iter().map(|n| n.text.clone()).collect())
    };
    wait_until(cx, "archive written", |cx| {
        notices(cx)
            .iter()
            .any(|n| n.contains("1 connection(s) exported with 1 saved password(s)"))
    });

    // Import into the same catalog: the copy gets a new identifier and the
    // password is saved for it.
    click(cx, "import-button");
    set_transfer_field(&h.root, cx, |d| &d.path, &archive);
    set_transfer_field(&h.root, cx, |d| &d.password, "archive-password");
    click(cx, "transfer-run");
    wait_until(cx, "archive imported", |cx| {
        h.state.read_with(cx, |s, _| s.catalog.profiles.len() == 2)
    });
    let copy = h.state.read_with(cx, |s, _| {
        s.catalog
            .profiles
            .iter()
            .find(|p| p.id != profile.id)
            .cloned()
            .expect("imported copy")
    });
    assert!(copy.has_saved_secret);
    let secret = h
        .credentials
        .get(CredentialKey::password(copy.id))
        .expect("get")
        .expect("saved");
    assert_eq!(secret.expose(), "saved-test-secret");
    h.shutdown();
}

#[gpui::test]
fn session_menu_and_status_render_without_header_bar(cx: &mut TestAppContext) {
    let (h, cx) = Harness::new(cx, "session-menu");
    let profile = h.create_ssh_profile(cx, "saved-test-secret");
    h.root.update(cx, |root, cx| root.connect(profile.clone(), cx));
    let session = h.wait_refused_session(cx);

    // The sidebar reports the session of the profile.
    let status = h.state.read_with(cx, |s, _| {
        s.profile_session(profile.id)
            .map(|info| info.snapshot.status.clone())
    });
    assert!(matches!(status, Some(SessionStatus::Failed(_))));

    // The actions menu opens and renders, then closes without touching the
    // session.
    h.root.update(cx, |root, cx| {
        root.open_session_menu(session, gpui::point(gpui::px(100.0), gpui::px(40.0)), cx)
    });
    cx.run_until_parked();
    assert!(h.root.read_with(cx, |r, _| r.session_menu.is_some()));
    h.root.update(cx, |root, cx| {
        root.session_menu = None;
        cx.notify();
    });
    cx.run_until_parked();
    assert!(h.services.sessions().snapshot(session).is_some());

    // Hiding the sidebar gives the window to the session; it stays open.
    h.root.update(cx, |root, cx| root.toggle_sidebar(cx));
    cx.run_until_parked();
    assert!(!h.root.read_with(cx, |r, _| r.sidebar_open));
    assert!(h.services.sessions().snapshot(session).is_some());
    h.root.update(cx, |root, cx| root.toggle_sidebar(cx));
    cx.run_until_parked();
    assert!(h.root.read_with(cx, |r, _| r.sidebar_open));
    h.shutdown();
}

#[gpui::test]
fn connection_form_opens_in_front_and_notices_float(cx: &mut TestAppContext) {
    let (h, cx) = Harness::new(cx, "form-overlay");
    let profile = h.create_ssh_profile(cx, "saved-test-secret");
    h.root.update(cx, |root, cx| root.connect(profile.clone(), cx));
    let session = h.wait_refused_session(cx);

    // The form opens over the session: the tab stays active.
    h.root
        .update(cx, |root, cx| root.new_profile(Protocol::Rdp, None, cx));
    cx.run_until_parked();
    assert!(h.root.read_with(cx, |r, _| r.editor.is_some()));
    let active = h
        .state
        .read_with(cx, |s, _| s.workspace.window(h.window_id).and_then(|w| w.active));
    assert_eq!(active, Some(session));
    h.root.update(cx, |root, cx| {
        root.editor = None;
        cx.notify();
    });

    // Information notices disappear by themselves; errors stay.
    let texts = |cx: &mut VisualTestContext| -> Vec<String> {
        h.state
            .read_with(cx, |s, _| s.notices.iter().map(|n| n.text.clone()).collect())
    };
    h.state.update(cx, |s, cx| {
        s.notify_user(crate::state::NoticeLevel::Info, "test info", cx);
        s.notify_user(crate::state::NoticeLevel::Error, "test error", cx);
    });
    cx.run_until_parked();
    assert!(texts(cx).contains(&"test info".to_owned()));
    cx.executor().advance_clock(Duration::from_secs(7));
    cx.run_until_parked();
    let after = texts(cx);
    assert!(!after.contains(&"test info".to_owned()));
    assert!(after.contains(&"test error".to_owned()));
    h.shutdown();
}

/// Sets the text of the connection search field.
fn set_search(root: &Entity<RootView>, cx: &mut VisualTestContext, text: &str) {
    root.update(cx, |r, cx| {
        r.search.update(cx, |i, cx| i.set_text(text.to_owned(), cx))
    });
    cx.run_until_parked();
}

/// Gives the keyboard focus to the connection search field.
fn focus_search(root: &Entity<RootView>, cx: &mut VisualTestContext) {
    let handle = root.read_with(cx, |r, cx| r.search.focus_handle(cx));
    cx.update(|window, _| window.focus(&handle));
    cx.run_until_parked();
}

fn is_full_screen(cx: &mut VisualTestContext) -> bool {
    cx.update(|window, _| window.is_fullscreen())
}

#[gpui::test]
fn search_filters_connections_without_changing_collapsed_groups(cx: &mut TestAppContext) {
    let (h, cx) = Harness::new(cx, "search");
    let (state, root) = (h.state.clone(), h.root.clone());
    let servers = GroupId::new();
    let desktops = GroupId::new();
    h.add_group(cx, servers, "Servers");
    h.add_group(cx, desktops, "Desktops");
    let web = h.add_profile(cx, "Web front", "web.example.test", &[], Some(servers));
    let db = h.add_profile(cx, "Database", "db.example.test", &["Postgres"], Some(servers));
    let office = h.add_profile(cx, "Office PC", "10.0.0.5", &[], Some(desktops));
    let jump = h.add_profile(cx, "Jump host", "jump.example.test", &["postgres-admin"], None);

    // "Servers" is collapsed before searching.
    state.update(cx, |s, cx| s.toggle_group(Some(servers), cx));
    cx.run_until_parked();
    let sections = root.read_with(cx, |r, cx| r.visible_sections(cx));
    assert_eq!(sections.len(), 3);
    let servers_section = sections
        .iter()
        .find(|s| s.group == Some(servers))
        .expect("servers");
    assert!(!servers_section.expanded);

    // A tag matches, whatever the case: matching groups are shown expanded,
    // the others are hidden.
    set_search(&root, cx, "  POSTGRES ");
    let sections = root.read_with(cx, |r, cx| r.visible_sections(cx));
    assert_eq!(sections.len(), 2, "{sections:?}");
    assert_eq!(sections[0].group, Some(servers));
    assert!(sections[0].expanded);
    assert_eq!(sections[0].profiles, vec![db.id]);
    assert_eq!(sections[1].group, None);
    assert_eq!(sections[1].profiles, vec![jump.id]);
    // The saved collapsed state is untouched.
    assert!(state.read_with(cx, |s, _| s.is_group_collapsed(Some(servers))));

    // Host and name matches.
    set_search(&root, cx, "10.0.0");
    let sections = root.read_with(cx, |r, cx| r.visible_sections(cx));
    assert_eq!(sections.len(), 1);
    assert_eq!(sections[0].group, Some(desktops));
    assert_eq!(sections[0].profiles, vec![office.id]);
    set_search(&root, cx, "web");
    let sections = root.read_with(cx, |r, cx| r.visible_sections(cx));
    assert_eq!(sections.len(), 1);
    assert_eq!(sections[0].profiles, vec![web.id]);

    // No match: nothing is listed (the sidebar shows a message).
    set_search(&root, cx, "no-such-connection");
    assert!(root.read_with(cx, |r, cx| r.visible_sections(cx)).is_empty());

    // Escape in the search field clears it; groups get their saved state.
    focus_search(&root, cx);
    cx.simulate_keystrokes("escape");
    assert_eq!(
        root.read_with(cx, |r, cx| r.search.read(cx).text().to_owned()),
        ""
    );
    let sections = root.read_with(cx, |r, cx| r.visible_sections(cx));
    assert_eq!(sections.len(), 3);
    assert!(
        !sections
            .iter()
            .find(|s| s.group == Some(servers))
            .expect("servers")
            .expanded
    );

    // Typing in the focused field filters too; the clear button empties it.
    focus_search(&root, cx);
    cx.simulate_input("front");
    let sections = root.read_with(cx, |r, cx| r.visible_sections(cx));
    assert_eq!(sections.len(), 1);
    assert_eq!(sections[0].profiles, vec![web.id]);
    root.update(cx, |r, cx| r.clear_search(cx));
    cx.run_until_parked();
    assert_eq!(root.read_with(cx, |r, cx| r.visible_sections(cx)).len(), 3);
    h.shutdown();
}

#[gpui::test]
fn connection_menu_duplicates_moves_and_deletes_explicitly(cx: &mut TestAppContext) {
    let (h, cx) = Harness::new(cx, "profile-menu");
    let (state, root) = (h.state.clone(), h.root.clone());
    let profile = h.create_ssh_profile(cx, "saved-test-secret");
    assert!(profile.has_saved_secret);
    let group = GroupId::new();
    h.add_group(cx, group, "Lab");
    root.update(cx, |r, cx| r.move_profile(profile.id, Some(group), cx));
    wait_until(cx, "profile moved", |cx| {
        state.read_with(cx, |s, _| s.catalog.profiles[0].group_id == Some(group))
    });
    let profile = state.read_with(cx, |s, _| s.catalog.profiles[0].clone());

    // An open (failed) session of the profile.
    root.update(cx, |r, cx| r.connect(profile.clone(), cx));
    let session = h.wait_refused_session(cx);

    // The menu opens and renders, with the group list expanded.
    root.update(cx, |r, cx| {
        r.open_session_menu(session, gpui::point(px(80.0), px(120.0)), cx);
        r.open_profile_menu(profile.id, gpui::point(px(80.0), px(200.0)), cx);
    });
    cx.run_until_parked();
    assert!(root.read_with(cx, |r, _| r.profile_menu.is_some() && r.session_menu.is_none()));
    root.update(cx, |r, cx| {
        if let Some(menu) = &mut r.profile_menu {
            menu.show_groups = true;
        }
        cx.notify();
    });
    cx.run_until_parked();
    root.update(cx, |r, cx| {
        r.profile_menu = None;
        cx.notify();
    });

    // Duplicate: same settings and group, new name, no saved password.
    root.update(cx, |r, cx| r.duplicate_profile(profile.clone(), cx));
    wait_until(cx, "copy created", |cx| {
        state.read_with(cx, |s, _| s.catalog.profiles.len() == 2)
    });
    let copy = state
        .read_with(cx, |s, _| {
            s.catalog.profiles.iter().find(|p| p.id != profile.id).cloned()
        })
        .expect("copy");
    assert_eq!(copy.name, "Local test (copy)");
    assert_eq!(
        (
            &copy.host,
            copy.port,
            &copy.username,
            copy.group_id,
            &copy.tags,
            &copy.options
        ),
        (
            &profile.host,
            profile.port,
            &profile.username,
            Some(group),
            &profile.tags,
            &profile.options
        )
    );
    assert!(!copy.has_saved_secret);
    let notices = state.read_with(cx, |s, _| s.notices.clone());
    assert!(
        notices
            .iter()
            .any(|n| n.level == NoticeLevel::Info && n.text.contains("not copied")),
        "{notices:?}"
    );
    assert!(
        h.credentials
            .get(CredentialKey::password(copy.id))
            .expect("get")
            .is_none()
    );

    // Move the copy out of the group.
    root.update(cx, |r, cx| r.move_profile(copy.id, None, cx));
    wait_until(cx, "copy ungrouped", |cx| {
        state.read_with(cx, |s, _| {
            s.catalog
                .profiles
                .iter()
                .any(|p| p.id == copy.id && p.group_id.is_none())
        })
    });

    // Delete asks first and reports the session that keeps running.
    root.update(cx, |r, cx| r.confirm_delete_profile(&profile, cx));
    cx.run_until_parked();
    assert!(root.read_with(cx, |r, _| matches!(
        r.dialog,
        Some(Dialog::DeleteProfile { id, sessions: 1, .. }) if id == profile.id
    )));
    assert_eq!(state.read_with(cx, |s, _| s.catalog.profiles.len()), 2);
    assert!(
        h.credentials
            .get(CredentialKey::password(profile.id))
            .expect("get")
            .is_some()
    );
    root.update(cx, |r, cx| r.delete_profile(profile.id, cx));
    wait_until(cx, "profile deleted", |cx| {
        state.read_with(cx, |s, _| s.catalog.profiles.len() == 1)
    });
    assert!(root.read_with(cx, |r, _| r.dialog.is_none()));
    // The saved password is gone; the session is still open.
    assert!(
        h.credentials
            .get(CredentialKey::password(profile.id))
            .expect("get")
            .is_none()
    );
    assert!(h.sessions_alive(&[session]));
    assert!(state.read_with(cx, |s, _| s.session(session).is_some()));
    h.shutdown();
}

#[gpui::test]
fn shortcuts_switch_tabs_and_never_steal_session_keys(cx: &mut TestAppContext) {
    let (h, cx) = Harness::new(cx, "shortcuts");
    let (state, root) = (h.state.clone(), h.root.clone());
    let profile = h.create_ssh_profile(cx, "saved-test-secret");
    root.update(cx, |r, cx| r.connect(profile.clone(), cx));
    let first = h.wait_refused_session(cx);
    root.update(cx, |r, cx| r.connect(profile.clone(), cx));
    wait_until(cx, "second session failure", |cx| {
        state.read_with(cx, |s, _| {
            s.sessions.len() == 2
                && s.sessions
                    .iter()
                    .all(|i| matches!(i.snapshot.status, SessionStatus::Failed(_)))
        })
    });
    let second = state.read_with(cx, |s, _| s.sessions[1].snapshot.id);
    let sessions = [first, second];
    cx.run_until_parked();
    assert_eq!(h.active_tab(cx), Some(second));

    // The terminal of the active session has the keyboard.
    let Some(crate::state::SessionView::Terminal(terminal)) =
        state.read_with(cx, |s, _| s.existing_view(second))
    else {
        panic!("terminal view not rendered");
    };
    assert!(cx.update(|window, cx| terminal.focus_handle(cx).is_focused(window)));

    // Ctrl+Tab and F11 stay with the session (remote applications use them).
    cx.simulate_keystrokes("ctrl-tab");
    assert_eq!(h.active_tab(cx), Some(second));
    cx.simulate_keystrokes("ctrl-shift-tab");
    assert_eq!(h.active_tab(cx), Some(second));
    cx.simulate_keystrokes("f11");
    assert!(!is_full_screen(cx));

    // The Ctrl+Alt alternatives work from inside the session.
    cx.simulate_keystrokes("ctrl-alt-pageup");
    assert_eq!(h.active_tab(cx), Some(first));
    cx.simulate_keystrokes("ctrl-alt-pagedown");
    assert_eq!(h.active_tab(cx), Some(second));
    cx.simulate_keystrokes("ctrl-alt-pagedown");
    assert_eq!(h.active_tab(cx), Some(first), "wraps around");
    cx.simulate_keystrokes("ctrl-alt-b");
    assert!(!root.read_with(cx, |r, _| r.sidebar_open));
    assert!(h.sessions_alive(&sessions));
    cx.simulate_keystrokes("ctrl-alt-b");
    assert!(root.read_with(cx, |r, _| r.sidebar_open));
    cx.simulate_keystrokes("ctrl-alt-enter");
    assert!(is_full_screen(cx));
    assert!(h.sessions_alive(&sessions));
    cx.simulate_keystrokes("ctrl-alt-enter");
    assert!(!is_full_screen(cx));

    // Outside a session (here in the search field) Ctrl+Tab and F11 work.
    focus_search(&root, cx);
    cx.simulate_keystrokes("ctrl-tab");
    assert_eq!(h.active_tab(cx), Some(second));
    focus_search(&root, cx);
    cx.simulate_keystrokes("ctrl-shift-tab");
    assert_eq!(h.active_tab(cx), Some(first));
    focus_search(&root, cx);
    cx.simulate_keystrokes("f11");
    assert!(is_full_screen(cx));
    cx.dispatch_action(ToggleFullScreen);
    cx.run_until_parked();
    assert!(!is_full_screen(cx));
    cx.dispatch_action(ToggleSidebar);
    cx.run_until_parked();
    assert!(!root.read_with(cx, |r, _| r.sidebar_open));
    // With the sidebar (and its focused field) hidden, the shortcuts still
    // reach the window.
    cx.simulate_keystrokes("ctrl-alt-b");
    assert!(root.read_with(cx, |r, _| r.sidebar_open));

    // Tab shortcuts do nothing while a dialog is open.
    root.update(cx, |r, cx| {
        r.dialog = Some(Dialog::CloseSession(first));
        cx.notify();
    });
    cx.run_until_parked();
    cx.simulate_keystrokes("ctrl-alt-pagedown");
    assert_eq!(h.active_tab(cx), Some(first));
    root.update(cx, |r, cx| {
        r.dialog = None;
        cx.notify();
    });

    // Full screen from the session menu path keeps every session.
    cx.update(|window, cx| root.update(cx, |r, cx| r.toggle_full_screen(window, cx)));
    assert!(is_full_screen(cx));
    cx.update(|window, cx| root.update(cx, |r, cx| r.toggle_full_screen(window, cx)));
    assert!(h.sessions_alive(&sessions));
    assert_eq!(state.read_with(cx, |s, _| s.sessions.len()), 2);
    h.shutdown();
}

#[gpui::test]
fn layout_is_restored_and_saved_after_changes(cx: &mut TestAppContext) {
    let name = "layout";
    let dir = harness_dir(name);
    std::fs::create_dir_all(&dir).expect("dir");
    let path = UiPrefs::path_in(&dir);
    let _ = std::fs::remove_file(&path);
    let kept = GroupId::new();
    let gone = GroupId::new();
    let prefs = UiPrefs {
        sidebar_open: false,
        collapsed_groups: vec![kept, gone],
        ungrouped_collapsed: true,
        window: None,
        ..UiPrefs::default()
    };
    let (h, cx) = Harness::with_layout(
        cx,
        name,
        Some(LayoutPrefs {
            prefs,
            path: Some(path.clone()),
        }),
    );
    let (state, root) = (h.state.clone(), h.root.clone());

    // Restored at start-up.
    assert!(!root.read_with(cx, |r, _| r.sidebar_open));
    assert!(state.read_with(cx, |s, _| s.is_group_collapsed(Some(kept))
        && s.is_group_collapsed(Some(gone))
        && s.is_group_collapsed(None)));

    // Groups that no longer exist are forgotten once the catalog loads.
    h.add_group(cx, kept, "Kept");
    assert_eq!(
        state.read_with(cx, |s, _| s.layout_prefs().collapsed_groups.clone()),
        vec![kept]
    );
    assert!(!state.read_with(cx, |s, _| s.is_group_collapsed(Some(gone))));

    // Changes update the remembered layout.
    cx.dispatch_action(ToggleSidebar);
    cx.run_until_parked();
    assert!(root.read_with(cx, |r, _| r.sidebar_open));
    state.update(cx, |s, cx| {
        s.toggle_group(Some(kept), cx);
        s.toggle_group(None, cx);
    });
    cx.simulate_resize(size(px(1000.0), px(700.0)));
    cx.run_until_parked();
    let expected = state.read_with(cx, |s, _| s.layout_prefs().clone());
    assert!(expected.sidebar_open);
    assert!(expected.collapsed_groups.is_empty());
    assert!(!expected.ungrouped_collapsed);
    let window = expected.window.expect("window placement");
    assert_eq!((window.width, window.height), (1000.0, 700.0));
    assert_eq!(window.mode, WindowMode::Windowed);

    // The file is written after a short delay, off the UI thread.
    assert!(!path.exists());
    cx.executor().advance_clock(Duration::from_secs(1));
    wait_until(cx, "layout saved", |_| {
        path.exists() && UiPrefs::load(&path) == expected
    });

    // A window that is not the main one does not change the placement.
    let other = WindowId(u64::MAX);
    let placement = WindowPlacement {
        x: 0.0,
        y: 0.0,
        width: 900.0,
        height: 600.0,
        mode: WindowMode::Windowed,
    };
    state.update(cx, |s, cx| s.remember_window(other, placement, cx));
    assert_eq!(state.read_with(cx, |s, _| s.layout_prefs().window), Some(window));
    h.shutdown();
}

#[gpui::test]
fn connection_form_keys_save_and_close(cx: &mut TestAppContext) {
    let (h, cx) = Harness::new(cx, "form-keys");
    let (state, root) = (h.state.clone(), h.root.clone());

    // Esc closes the form without saving.
    root.update(cx, |root, cx| root.new_profile(Protocol::Ssh, None, cx));
    cx.run_until_parked();
    assert!(root.read_with(cx, |r, _| r.editor.is_some()));
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(root.read_with(cx, |r, _| r.editor.is_none()));
    assert!(state.read_with(cx, |s, _| s.catalog.profiles.is_empty()));

    // Enter in a field saves (the name field has the focus when it opens).
    root.update(cx, |root, cx| root.new_profile(Protocol::Ssh, None, cx));
    cx.run_until_parked();
    let editor = root.read_with(cx, |r, _| r.editor.clone()).expect("editor open");
    editor.update(cx, |editor, cx| {
        editor.host.update(cx, |i, cx| i.set_text("127.0.0.1", cx));
        editor.username.update(cx, |i, cx| i.set_text("tester", cx));
    });
    cx.simulate_keystrokes("K e y s enter");
    wait_until(cx, "profile saved with Enter", |cx| {
        state.read_with(cx, |s, _| s.catalog.profiles.len() == 1)
    });
    assert_eq!(
        state.read_with(cx, |s, _| s.catalog.profiles[0].name.clone()),
        "Keys"
    );
    assert!(root.read_with(cx, |r, _| r.editor.is_none()));
    h.shutdown();
}

#[gpui::test]
fn tabs_are_reordered_by_dragging_without_touching_sessions(cx: &mut TestAppContext) {
    let (h, cx) = Harness::new(cx, "tab-drag");
    let (state, root) = (h.state.clone(), h.root.clone());
    let profiles: Vec<ConnectionProfile> = ["a", "b", "c"]
        .iter()
        .map(|name| h.add_closed_profile(cx, name, "saved-test-secret"))
        .collect();
    for profile in &profiles {
        root.update(cx, |r, cx| r.connect(profile.clone(), cx));
        let count = state.read_with(cx, |s, _| s.sessions.len()) + 1;
        wait_until(cx, "session opened", |cx| {
            state.read_with(cx, |s, _| s.sessions.len() == count)
        });
    }
    cx.run_until_parked();
    let ids: Vec<_> = profiles.iter().map(|p| p.id).collect();
    assert_eq!(h.tab_profiles(cx), ids);
    let sessions: Vec<SessionId> =
        state.read_with(cx, |s, _| s.sessions.iter().map(|i| i.snapshot.id).collect());
    let active = h.active_tab(cx);

    // "a" dropped on "c" (rightwards) lands after it; "c" dropped on "b"
    // (leftwards) lands before it.
    root.update(cx, |r, cx| r.place_tab(sessions[0], 2, cx));
    cx.run_until_parked();
    assert_eq!(h.tab_profiles(cx), vec![ids[1], ids[2], ids[0]]);
    root.update(cx, |r, cx| r.place_tab(sessions[2], 0, cx));
    cx.run_until_parked();
    assert_eq!(h.tab_profiles(cx), vec![ids[2], ids[1], ids[0]]);
    // Dropped after the last tab.
    root.update(cx, |r, cx| r.place_tab(sessions[2], usize::MAX, cx));
    cx.run_until_parked();
    assert_eq!(h.tab_profiles(cx), vec![ids[1], ids[0], ids[2]]);

    assert_eq!(
        h.active_tab(cx),
        active,
        "reordering never changes the active tab"
    );
    assert!(h.sessions_alive(&sessions));
    assert_eq!(state.read_with(cx, |s, _| s.sessions.len()), 3);
    h.shutdown();
}

#[gpui::test]
fn saved_workspace_reconnects_its_connections_in_order(cx: &mut TestAppContext) {
    let (h, cx) = Harness::new(cx, "workspaces");
    let (state, root) = (h.state.clone(), h.root.clone());
    let a = h.add_closed_profile(cx, "a", "saved-test-secret");
    let b = h.add_closed_profile(cx, "b", "");
    let c = h.add_closed_profile(cx, "c", "saved-test-secret");

    // Nothing to save while the window has no tab.
    root.update(cx, |r, cx| r.open_workspace_dialog(None, cx));
    assert!(root.read_with(cx, |r, _| r.dialog.is_none()));

    let workspace = SavedWorkspace::new("Lab", [c.id, b.id, a.id]);
    h.runtime
        .block_on(h.services.save_workspace(workspace.clone()))
        .expect("save workspace");
    h.reload(cx);
    cx.run_until_parked();

    // Opening connects "c" (saved password), then stops at the credential
    // prompt of "b"; "a" waits in the queue.
    root.update(cx, |r, cx| r.open_saved_workspace(&workspace, cx));
    wait_until(cx, "credentials dialog for b", |cx| {
        root.read_with(
            cx,
            |r, _| matches!(&r.dialog, Some(Dialog::Credentials { profile, .. }) if profile.id == b.id),
        )
    });
    assert_eq!(state.read_with(cx, |s, _| s.sessions.len()), 1);
    assert_eq!(root.read_with(cx, |r, _| r.connect_queue.len()), 1);

    let secret = root.read_with(cx, |r, _| match &r.dialog {
        Some(Dialog::Credentials { secret, .. }) => secret.clone(),
        _ => unreachable!(),
    });
    secret.update(cx, |i, cx| i.set_text("typed", cx));
    root.update(cx, |r, cx| r.submit_credentials(cx));
    wait_until(cx, "three sessions", |cx| {
        state.read_with(cx, |s, _| s.sessions.len() == 3)
    });
    cx.run_until_parked();
    assert_eq!(h.tab_profiles(cx), vec![c.id, b.id, a.id]);
    assert!(root.read_with(cx, |r, _| r.connect_queue.is_empty()));

    // Opening it again reuses the open sessions (no duplicate).
    root.update(cx, |r, cx| r.open_saved_workspace(&workspace, cx));
    cx.run_until_parked();
    assert_eq!(state.read_with(cx, |s, _| s.sessions.len()), 3);
    assert!(root.read_with(cx, |r, _| r.dialog.is_none()));

    // Save the tabs as a new workspace through the dialog.
    root.update(cx, |r, cx| r.open_workspace_dialog(None, cx));
    let input = root.read_with(cx, |r, _| match &r.dialog {
        Some(Dialog::WorkspaceName { name, .. }) => name.clone(),
        _ => panic!("workspace dialog not open"),
    });
    // Duplicate names are refused.
    input.update(cx, |i, cx| i.set_text("lab", cx));
    root.update(cx, |r, cx| r.submit_workspace_dialog(cx));
    assert!(root.read_with(cx, |r, _| matches!(
        &r.dialog,
        Some(Dialog::WorkspaceName { error: Some(_), .. })
    )));
    input.update(cx, |i, cx| i.set_text("Morning", cx));
    root.update(cx, |r, cx| r.submit_workspace_dialog(cx));
    wait_until(cx, "workspace saved", |cx| {
        state.read_with(cx, |s, _| s.catalog.workspaces.len() == 2)
    });
    let saved = state.read_with(cx, |s, _| {
        s.catalog
            .workspaces
            .iter()
            .find(|w| w.name == "Morning")
            .cloned()
            .expect("saved")
    });
    assert_eq!(saved.profiles, vec![c.id, b.id, a.id]);

    // A cancelled credential prompt lets the next connection start.
    let sessions: Vec<SessionId> =
        state.read_with(cx, |s, _| s.sessions.iter().map(|i| i.snapshot.id).collect());
    for id in sessions {
        state.update(cx, |s, cx| s.close_session(id, cx));
    }
    wait_until(cx, "sessions closed", |cx| {
        state.read_with(cx, |s, _| s.sessions.is_empty())
    });
    root.update(cx, |r, cx| r.open_saved_workspace(&workspace, cx));
    wait_until(cx, "credentials dialog again", |cx| {
        root.read_with(cx, |r, _| matches!(r.dialog, Some(Dialog::Credentials { .. })))
    });
    root.update(cx, |r, cx| {
        r.dialog = None;
        r.connect_step_done(cx);
    });
    wait_until(cx, "remaining connection started", |cx| {
        state.read_with(cx, |s, _| s.sessions.len() == 2)
    });
    assert_eq!(h.tab_profiles(cx), vec![c.id, a.id]);

    // Deleting a workspace keeps its connections and sessions.
    root.update(cx, |r, cx| r.delete_workspace(saved.id, cx));
    wait_until(cx, "workspace deleted", |cx| {
        state.read_with(cx, |s, _| s.catalog.workspaces.len() == 1)
    });
    assert_eq!(
        state.read_with(cx, |s, _| (s.catalog.profiles.len(), s.sessions.len())),
        (3, 2)
    );
    h.shutdown();
}

#[gpui::test]
fn rdp_view_offers_dropped_files_and_saves_remote_ones(cx: &mut TestAppContext) {
    use protocol_api::{EngineFactory, FrameBuffer, RenderSignal, SessionSurface};
    use session_manager::OpenSession;
    use session_manager::testing::{MockBehavior, MockFactory};

    let (h, cx) = Harness::new(cx, "rdp-files");
    let state = h.state.clone();
    // An RDP-like session (frame surface) driven by the mock engine, which
    // reports file copy-paste and echoes offered files as remote ones.
    let factory = MockFactory::new(MockBehavior::Echo);
    let session = {
        let _guard = h.runtime.enter();
        h.services
            .sessions()
            .open(OpenSession {
                profile_id: domain::ProfileId::new(),
                title: "desktop".into(),
                protocol: Protocol::Rdp,
                kind: domain::SessionKind::Desktop,
                surface: SessionSurface::Frame {
                    frame: Arc::new(std::sync::Mutex::new(FrameBuffer::default())),
                    signal: Arc::new(RenderSignal::default()),
                },
                factory: Arc::clone(&factory) as Arc<dyn EngineFactory>,
            })
            .expect("open")
    };
    let services = h.services.clone();
    wait_until(cx, "file copy-paste ready", |_| {
        services.sessions().file_clipboard(session).is_some()
    });
    state.update(cx, |s, cx| {
        s.workspace.open_tab(h.window_id, session);
        cx.notify();
    });
    cx.run_until_parked();
    let Some(crate::state::SessionView::Rdp(view)) = state.read_with(cx, |s, _| s.existing_view(session))
    else {
        panic!("rdp view not rendered");
    };

    // Dropping files offers them; the engine confirms with a banner.
    let file = h.dir.join("setup.exe");
    std::fs::create_dir_all(&h.dir).expect("dir");
    std::fs::write(&file, b"MZ").expect("write");
    view.update(cx, |v, cx| v.drop_files(std::slice::from_ref(&file), cx));
    wait_until(cx, "offered banner", |cx| {
        view.read_with(cx, |v, _| {
            v.file_banner
                .as_ref()
                .is_some_and(|b| b.text.contains("ready: paste them in the remote session"))
        })
    });

    // The (mock) server now holds files: they can be saved here.
    wait_until(cx, "remote files", |_| {
        services
            .sessions()
            .file_clipboard(session)
            .is_some_and(|s| s.remote.is_some())
    });
    view.update(cx, |v, cx| v.save_remote_files(cx));
    wait_until(cx, "saved banner", |cx| {
        view.read_with(cx, |v, _| {
            v.file_banner
                .as_ref()
                .is_some_and(|b| b.text.starts_with("Saved in "))
        })
    });
    assert!(
        services
            .sessions()
            .snapshot(session)
            .is_some_and(|s| s.status == SessionStatus::Connected)
    );
    h.shutdown();
}

#[gpui::test]
fn update_card_follows_the_install_and_asks_before_closing_sessions(cx: &mut TestAppContext) {
    use crate::state::UpdatePhase;
    use application::AppEvent;

    let (h, cx) = Harness::new(cx, "update-card");
    let (state, root, window_id) = (h.state.clone(), h.root.clone(), h.window_id);
    let event = |cx: &mut VisualTestContext, event: AppEvent| {
        state.update(cx, |s, cx| s.on_app_event(event, cx));
        cx.run_until_parked();
    };
    let phase = |cx: &mut VisualTestContext| state.read_with(cx, |s, _| s.update.clone().map(|u| u.phase));

    event(
        cx,
        AppEvent::UpdateAvailable {
            version: "9.0.0".into(),
            page_url: "https://github.com/pearl-solutions/pearl-solutions-rdp-client/releases/tag/v9.0.0"
                .into(),
            installable: true,
        },
    );
    assert_eq!(phase(cx), Some(UpdatePhase::Offered));

    // "Install and restart": progress, then a failure keeps the offer with
    // the reason, and "Later" is refused while installing.
    state.update(cx, |s, cx| s.install_update(window_id, cx));
    event(
        cx,
        AppEvent::UpdateProgress {
            done: 512,
            total: Some(1024),
        },
    );
    assert_eq!(
        phase(cx),
        Some(UpdatePhase::Installing {
            done: 512,
            total: Some(1024)
        })
    );
    state.update(cx, |s, cx| s.dismiss_update(cx));
    assert!(phase(cx).is_some());
    event(
        cx,
        AppEvent::UpdateFailed {
            message: "the downloaded archive does not match its SHA-256 checksum".into(),
        },
    );
    let offer = state.read_with(cx, |s, _| s.update.clone()).expect("offer kept");
    assert_eq!(offer.phase, UpdatePhase::Offered);
    assert!(offer.error.is_some_and(|e| e.contains("SHA-256")));

    // With a session open, the installed update asks before restarting
    // (restarting closes sessions); nothing quits on its own.
    let profile = h.create_ssh_profile(cx, "saved-test-secret");
    root.update(cx, |r, cx| r.connect(profile, cx));
    let _session = h.wait_refused_session(cx);
    state.update(cx, |s, cx| s.install_update(window_id, cx));
    event(
        cx,
        AppEvent::UpdateInstalled {
            version: "9.0.0".into(),
        },
    );
    assert_eq!(phase(cx), Some(UpdatePhase::Installed));
    assert!(root.read_with(cx, |r, _| matches!(r.dialog, Some(Dialog::RestartForUpdate))));
    assert_eq!(state.read_with(cx, |s, _| s.sessions.len()), 1);

    // "Later" closes the dialog and the card; the session stays.
    root.update(cx, |r, cx| {
        r.dialog = None;
        cx.notify();
    });
    state.update(cx, |s, cx| s.dismiss_update(cx));
    assert_eq!(phase(cx), None);
    assert_eq!(state.read_with(cx, |s, _| s.sessions.len()), 1);
    h.shutdown();
}

#[gpui::test]
fn rdp_keys_are_released_when_the_window_or_the_view_loses_focus(cx: &mut TestAppContext) {
    let (h, cx) = Harness::new(cx, "rdp-release-keys");
    let frame = Arc::new(std::sync::Mutex::new(protocol_api::FrameBuffer::default()));
    let signal = Arc::new(protocol_api::RenderSignal::default());
    let services = h.services.clone();
    // No session behind the view: inputs are dropped, only the state the
    // view keeps of the server's keys is checked.
    let (view, vcx) = cx.add_window_view(|_, cx| {
        crate::rdp_view::RdpView::new(SessionId::new(), frame, signal, services, cx)
    });
    let alt = gpui::Modifiers {
        alt: true,
        ..gpui::Modifiers::default()
    };
    let activate = |vcx: &mut VisualTestContext| {
        vcx.update(|window, _| window.activate_window());
        vcx.run_until_parked();
    };
    let focus = |vcx: &mut VisualTestContext| {
        let handle = view.read_with(vcx, |v, cx| v.focus_handle(cx));
        vcx.update(|window, _| window.focus(&handle));
        vcx.run_until_parked();
    };

    // Alt+Tab: Alt reaches the view, then the window is deactivated and the
    // Alt release goes to another application.
    activate(vcx);
    focus(vcx);
    vcx.simulate_modifiers_change(alt);
    assert!(view.read_with(vcx, |v, _| v.held_modifiers().alt));
    vcx.deactivate_window();
    vcx.run_until_parked();
    assert_eq!(
        view.read_with(vcx, |v, _| v.held_modifiers()),
        gpui::Modifiers::default()
    );

    // Focus moving to another view (another tab) releases them as well.
    activate(vcx);
    focus(vcx);
    vcx.simulate_modifiers_change(alt);
    assert!(view.read_with(vcx, |v, _| v.held_modifiers().alt));
    let other = vcx.update(|_, cx| cx.focus_handle());
    vcx.update(|window, _| window.focus(&other));
    vcx.run_until_parked();
    assert_eq!(
        view.read_with(vcx, |v, _| v.held_modifiers()),
        gpui::Modifiers::default()
    );
    h.shutdown();
}

#[gpui::test]
fn dropping_files_on_a_session_without_file_copy_explains_why(cx: &mut TestAppContext) {
    let (h, cx) = Harness::new(cx, "rdp-files-off");
    let (state, root) = (h.state.clone(), h.root.clone());
    let profile = h.create_ssh_profile(cx, "saved-test-secret");
    root.update(cx, |r, cx| r.connect(profile.clone(), cx));
    let session = h.wait_refused_session(cx);
    // A terminal session has no RDP view; build one directly over the
    // failed session to check the message.
    let frame = Arc::new(std::sync::Mutex::new(protocol_api::FrameBuffer::default()));
    let signal = Arc::new(protocol_api::RenderSignal::default());
    let services = h.services.clone();
    let view = cx.new(|cx| crate::rdp_view::RdpView::new(session, frame, signal, services, cx));
    view.update(cx, |v, cx| v.drop_files(&[h.dir.join("a.exe")], cx));
    let text = view.read_with(cx, |v, _| v.file_banner.clone().expect("banner").text);
    assert!(text.contains("Connect the session"), "{text}");
    assert!(state.read_with(cx, |s, _| s.sessions.len()) == 1);
    h.shutdown();
}

#[gpui::test]
fn ssh_agent_profile_shows_no_secret_field_and_saves_none(cx: &mut TestAppContext) {
    let (h, cx) = Harness::new(cx, "agent-editor");
    cx.simulate_resize(size(px(1200.0), px(1000.0)));
    h.root
        .update(cx, |root, cx| root.new_profile(Protocol::Ssh, None, cx));
    cx.run_until_parked();
    let editor = h
        .root
        .read_with(cx, |r, _| r.editor.clone())
        .expect("editor open");
    editor.update(cx, |editor, cx| {
        editor.name.update(cx, |i, cx| i.set_text("Agent", cx));
        editor.host.update(cx, |i, cx| i.set_text("127.0.0.1", cx));
        editor.username.update(cx, |i, cx| i.set_text("tester", cx));
        // Typed before choosing the agent: must not be saved.
        editor.secret.update(cx, |i, cx| i.set_text("typed-before", cx));
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("profile-editor-agent-note").is_none());
    click_inside(cx, "auth-agent");
    assert!(
        cx.debug_bounds("profile-editor-agent-note").is_some(),
        "the agent note replaces the secret field"
    );
    editor.update(cx, |editor, cx| editor.save(cx));
    let (state, root) = (&h.state, &h.root);
    wait_until(cx, "profile saved", |cx| {
        state.read_with(cx, |s, _| s.catalog.profiles.len() == 1)
            && root.read_with(cx, |r, _| r.editor.is_none())
    });
    let profile = h.state.read_with(cx, |s, _| s.catalog.profiles[0].clone());
    assert!(matches!(
        &profile.options,
        ConnectionOptions::Ssh(ssh) if ssh.auth == SshAuthMethod::Agent
    ));
    assert!(!profile.has_saved_secret);
    assert_eq!(
        h.credentials
            .get(CredentialKey::password(profile.id))
            .expect("get"),
        None
    );

    // Reopened, the profile still shows the agent choice.
    h.root.update(cx, |root, cx| root.edit_profile(profile, cx));
    cx.run_until_parked();
    assert!(cx.debug_bounds("profile-editor-agent-note").is_some());
    h.shutdown();
}

#[gpui::test]
fn ftp_profile_uses_ftps_by_default_and_warns_about_plain_ftp(cx: &mut TestAppContext) {
    use domain::{FtpOptions, FtpSecurity};

    let (h, cx) = Harness::new(cx, "ftp-editor");
    cx.simulate_resize(size(px(1200.0), px(1000.0)));
    h.root
        .update(cx, |root, cx| root.new_profile(Protocol::Ssh, None, cx));
    cx.run_until_parked();
    let editor = h
        .root
        .read_with(cx, |r, _| r.editor.clone())
        .expect("editor open");
    click_inside(cx, "proto-ftp");
    let (port, security) = editor.read_with(cx, |e, cx| (e.port.read(cx).text().to_owned(), e.ftp_security));
    assert_eq!(port, "21");
    assert_eq!(security, FtpSecurity::ExplicitTls, "FTPS by default");
    assert!(cx.debug_bounds("ftp-tls").is_some());
    assert!(cx.debug_bounds("profile-editor-plain-ftp-warning").is_none());

    click_inside(cx, "ftp-plain");
    assert!(
        cx.debug_bounds("profile-editor-plain-ftp-warning").is_some(),
        "plain FTP shows its warning"
    );
    // GPUI keeps the debug bounds of earlier frames, so only the choice can
    // be checked when going back to FTPS.
    click_inside(cx, "ftp-tls");
    assert_eq!(
        editor.read_with(cx, |e, _| e.ftp_security),
        FtpSecurity::ExplicitTls
    );
    click_inside(cx, "ftp-plain");
    assert_eq!(editor.read_with(cx, |e, _| e.ftp_security), FtpSecurity::Plain);

    editor.update(cx, |editor, cx| {
        editor.name.update(cx, |i, cx| i.set_text("Files", cx));
        editor.host.update(cx, |i, cx| i.set_text("127.0.0.1", cx));
        editor.username.update(cx, |i, cx| i.set_text("anonymous", cx));
        editor.start_dir.update(cx, |i, cx| i.set_text("/pub", cx));
        editor
            .secret
            .update(cx, |i, cx| i.set_text("saved-test-secret", cx));
    });
    editor.update(cx, |editor, cx| editor.save(cx));
    let (state, root) = (&h.state, &h.root);
    wait_until(cx, "profile saved", |cx| {
        state.read_with(cx, |s, _| s.catalog.profiles.len() == 1)
            && root.read_with(cx, |r, _| r.editor.is_none())
    });
    let profile = h.state.read_with(cx, |s, _| s.catalog.profiles[0].clone());
    assert_eq!(profile.port, 21);
    assert_eq!(
        profile.options,
        ConnectionOptions::Ftp(FtpOptions {
            security: FtpSecurity::Plain,
            connect_timeout_secs: FtpOptions::default().connect_timeout_secs,
            start_dir: Some("/pub".into()),
        })
    );
    assert!(profile.has_saved_secret);
    assert!(
        h.credentials
            .get(CredentialKey::password(profile.id))
            .expect("get")
            .is_some(),
        "the FTP password is saved like other passwords"
    );

    // Reopened, a plain FTP profile is still shown as plain (with the
    // warning) and keeps its start folder.
    h.root.update(cx, |root, cx| root.edit_profile(profile, cx));
    cx.run_until_parked();
    let editor = h
        .root
        .read_with(cx, |r, _| r.editor.clone())
        .expect("editor open");
    let (security, start_dir) = editor.read_with(cx, |e, cx| {
        (e.ftp_security, e.start_dir.read(cx).text().to_owned())
    });
    assert_eq!(security, FtpSecurity::Plain);
    assert_eq!(start_dir, "/pub");
    h.shutdown();
}

#[gpui::test]
fn ftp_start_folder_must_be_absolute(cx: &mut TestAppContext) {
    let (h, cx) = Harness::new(cx, "ftp-start-dir");
    h.root
        .update(cx, |root, cx| root.new_profile(Protocol::Ftp, None, cx));
    cx.run_until_parked();
    let editor = h
        .root
        .read_with(cx, |r, _| r.editor.clone())
        .expect("editor open");
    editor.update(cx, |editor, cx| {
        editor.name.update(cx, |i, cx| i.set_text("Files", cx));
        editor.host.update(cx, |i, cx| i.set_text("127.0.0.1", cx));
        editor.username.update(cx, |i, cx| i.set_text("anonymous", cx));
        editor.start_dir.update(cx, |i, cx| i.set_text("pub", cx));
        editor.save(cx);
    });
    cx.run_until_parked();
    let error = editor.read_with(cx, |e, _| e.error.clone()).expect("refused");
    assert!(error.contains("absolute"), "{error}");
    assert!(h.state.read_with(cx, |s, _| s.catalog.profiles.is_empty()));
    h.shutdown();
}

#[gpui::test]
fn connection_form_keeps_its_buttons_inside_in_a_short_window(cx: &mut TestAppContext) {
    let (h, cx) = Harness::new(cx, "form-height");
    h.root
        .update(cx, |root, cx| root.new_profile(Protocol::Rdp, None, cx));
    // The RDP form is taller than these windows and its option notes wrap:
    // the form must hold all its content (it scrolls) instead of letting
    // the buttons spill over its border, whatever the window width.
    for window in [size(px(1000.0), px(600.0)), size(px(1800.0), px(700.0))] {
        cx.simulate_resize(window);
        cx.run_until_parked();
        let form = cx.debug_bounds("profile-editor-form").expect("form drawn");
        let actions = cx.debug_bounds("profile-editor-actions").expect("buttons drawn");
        assert!(
            form.size.height > window.height,
            "the form keeps its full height: {form:?}"
        );
        assert!(
            actions.bottom() <= form.bottom(),
            "{window:?}: buttons {actions:?} outside the form {form:?}"
        );
    }
    h.shutdown();
}

#[gpui::test]
fn about_shows_the_build_and_copies_it_without_the_path(cx: &mut TestAppContext) {
    let (h, cx) = Harness::new(cx, "about");
    let path = format!("/home/someone/{}/app", "long-folder-name/".repeat(20));
    h.state.update(cx, |state, _| {
        state.build = BuildInfo {
            version: "1.2.3",
            commit: "0123456789ab",
            commit_date: "2026-01-02",
            modified: true,
            built_at: "2026-01-03 04:05 UTC",
            profile: "release",
            target: "x86_64-unknown-linux-gnu",
            rustc: "1.90.0",
            freerdp: Some("3.1.0".to_owned()),
            executable: Some(PathBuf::from(path)),
        };
    });
    // The smallest window: the buttons stay inside whatever the path.
    cx.simulate_resize(size(px(720.0), px(480.0)));
    cx.run_until_parked();
    let click = |cx: &mut VisualTestContext, selector: &'static str| {
        let bounds = cx.debug_bounds(selector).expect(selector);
        assert!(
            bounds.top() >= px(0.0) && bounds.bottom() <= px(480.0),
            "{selector} outside the window: {bounds:?}"
        );
        cx.simulate_click(bounds.center(), gpui::Modifiers::default());
        cx.run_until_parked();
    };

    click(cx, "about-button");
    assert!(h.root.read_with(cx, |r, _| matches!(
        r.dialog,
        Some(Dialog::About { copied: false })
    )));
    // Not clicked: it would ask GitHub.
    let updates = cx.debug_bounds("about-updates").expect("check for updates");
    assert!(updates.bottom() <= px(480.0), "{updates:?}");
    click(cx, "about-copy");
    assert!(h.root.read_with(cx, |r, _| matches!(
        r.dialog,
        Some(Dialog::About { copied: true })
    )));
    let copied = cx
        .read_from_clipboard()
        .and_then(|item| item.text())
        .expect("text copied");
    assert!(copied.contains("Version: 1.2.3"), "{copied}");
    assert!(copied.contains("Commit: 0123456789ab"), "{copied}");
    assert!(!copied.contains("someone"), "{copied}");
    click(cx, "about-close");
    assert!(h.root.read_with(cx, |r, _| r.dialog.is_none()));

    // The button is reachable behind a dialog: it must not replace it.
    h.root.update(cx, |root, cx| {
        root.dialog = Some(Dialog::Quit);
        cx.notify();
    });
    cx.run_until_parked();
    click(cx, "about-button");
    assert!(
        h.root
            .read_with(cx, |r, _| matches!(r.dialog, Some(Dialog::Quit)))
    );
    h.shutdown();
}

/// Opens a mock session in a new tab of the window and waits until the
/// interface shows it as connected.
fn open_mock_session(
    h: &Harness,
    cx: &mut VisualTestContext,
    protocol: Protocol,
) -> (SessionId, Arc<session_manager::testing::MockStats>) {
    use protocol_api::{EngineFactory, FrameBuffer, RenderSignal, SessionSurface};
    use session_manager::testing::{MockBehavior, MockFactory};

    let factory = MockFactory::new(MockBehavior::Echo);
    let (kind, surface) = match protocol {
        Protocol::Ssh => (domain::SessionKind::Terminal, factory.surface()),
        Protocol::Rdp => (
            domain::SessionKind::Desktop,
            SessionSurface::Frame {
                frame: Arc::new(std::sync::Mutex::new(FrameBuffer::default())),
                signal: Arc::new(RenderSignal::default()),
            },
        ),
        Protocol::Ftp => (
            domain::SessionKind::Files,
            SessionSurface::Files {
                files: protocol_api::FileSlot::new(),
            },
        ),
    };
    let session = {
        let _guard = h.runtime.enter();
        h.services
            .sessions()
            .open(session_manager::OpenSession {
                profile_id: domain::ProfileId::new(),
                title: "A remote computer with a long name".into(),
                protocol,
                kind,
                surface,
                factory: Arc::clone(&factory) as Arc<dyn EngineFactory>,
            })
            .expect("open")
    };
    wait_status(h, cx, session, &SessionStatus::Connected);
    h.root.update(cx, |r, cx| r.activate(session, cx));
    cx.run_until_parked();
    (session, Arc::clone(&factory.stats))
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

/// Press or release of a key, as received by the engine.
fn rdp_key(scancode: u8, extended: bool, down: bool) -> protocol_api::RdpInput {
    protocol_api::RdpInput::Key {
        scancode,
        extended,
        down,
    }
}

#[gpui::test]
fn keys_button_is_shown_only_for_a_connected_remote_desktop(cx: &mut TestAppContext) {
    let (h, cx) = Harness::new(cx, "keys-button");
    let root = h.root.clone();
    cx.simulate_resize(size(px(720.0), px(480.0)));
    root.update(cx, |r, cx| r.toggle_sidebar(cx));
    cx.run_until_parked();
    assert!(cx.debug_bounds("send-keys").is_none(), "no session");
    let (ssh, _) = open_mock_session(&h, cx, Protocol::Ssh);
    assert!(cx.debug_bounds("send-keys").is_none(), "SSH session");
    let (rdp, stats) = open_mock_session(&h, cx, Protocol::Rdp);
    let button = cx.debug_bounds("send-keys").expect("button").center();
    let menu_open = |cx: &mut VisualTestContext| root.read_with(cx, |r, _| r.keys_menu);
    // GPUI keeps the bounds of elements that are no longer drawn: clicking
    // at the place of the button tells whether it is there.
    let click_button = |cx: &mut VisualTestContext| {
        cx.simulate_click(button, gpui::Modifiers::default());
        cx.run_until_parked();
        menu_open(cx)
    };
    assert_eq!(click_button(cx), Some(rdp));
    assert!(cx.debug_bounds("keys-menu").is_some());

    // A second click on the button closes it, like a click outside.
    assert_eq!(click_button(cx), None);
    assert_eq!(click_button(cx), Some(rdp));
    cx.simulate_click(gpui::point(px(200.0), px(460.0)), gpui::Modifiers::default());
    cx.run_until_parked();
    assert_eq!(menu_open(cx), None);

    // Opening a menu closes the other one, both ways.
    assert_eq!(click_button(cx), Some(rdp));
    root.update(cx, |r, cx| {
        r.open_session_menu(rdp, gpui::point(px(300.0), px(60.0)), cx)
    });
    cx.run_until_parked();
    assert!(root.read_with(cx, |r, _| r.keys_menu.is_none() && r.session_menu.is_some()));
    assert_eq!(click_button(cx), Some(rdp));
    assert!(root.read_with(cx, |r, _| r.session_menu.is_none()));

    // A dialog closes it too.
    root.update(cx, |r, cx| {
        r.dialog = Some(Dialog::Quit);
        cx.notify();
    });
    cx.run_until_parked();
    assert_eq!(menu_open(cx), None);
    root.update(cx, |r, cx| {
        r.dialog = None;
        cx.notify();
    });
    cx.run_until_parked();

    // Another tab: the menu is closed and stays so on the way back.
    assert_eq!(click_button(cx), Some(rdp));
    root.update(cx, |r, cx| r.activate(ssh, cx));
    cx.run_until_parked();
    assert_eq!(menu_open(cx), None);
    assert_eq!(click_button(cx), None, "no button over a terminal");
    root.update(cx, |r, cx| r.activate(rdp, cx));
    cx.run_until_parked();
    assert_eq!(menu_open(cx), None);

    // Disconnected, then connected again: the same.
    assert_eq!(click_button(cx), Some(rdp));
    h.services.sessions().disconnect(rdp).expect("disconnect");
    wait_status(&h, cx, rdp, &SessionStatus::Disconnected);
    cx.run_until_parked();
    assert_eq!(menu_open(cx), None);
    assert_eq!(click_button(cx), None, "no button when disconnected");
    h.services.sessions().reconnect(rdp).expect("reconnect");
    wait_status(&h, cx, rdp, &SessionStatus::Connected);
    cx.run_until_parked();
    assert_eq!(menu_open(cx), None);

    // Closed while the menu is open.
    assert_eq!(click_button(cx), Some(rdp));
    h.state.update(cx, |s, cx| s.close_session(rdp, cx));
    wait_until(cx, "session removed", |cx| {
        h.state.read_with(cx, |s, _| s.session(rdp).is_none())
    });
    cx.run_until_parked();
    assert_eq!(menu_open(cx), None);
    assert_eq!(click_button(cx), None, "no button without a session");
    assert!(
        stats
            .rdp_inputs
            .lock()
            .expect("inputs")
            .iter()
            .all(|i| !matches!(i, protocol_api::RdpInput::Key { .. })),
        "the menu alone sends no key"
    );
    h.shutdown();
}

#[gpui::test]
fn keys_button_stays_inside_a_small_window_full_of_tabs(cx: &mut TestAppContext) {
    let (h, cx) = Harness::new(cx, "keys-small");
    cx.simulate_resize(size(px(720.0), px(480.0)));
    open_mock_session(&h, cx, Protocol::Rdp);
    let alone = cx.debug_bounds("send-keys").expect("button");
    for _ in 0..7 {
        open_mock_session(&h, cx, Protocol::Rdp);
    }
    // The tabs scroll; they neither move the button nor change its size.
    let crowded = cx.debug_bounds("send-keys").expect("button");
    assert_eq!(alone, crowded);
    assert!(crowded.right() <= px(720.0) && crowded.bottom() <= px(36.0));

    // The whole menu fits, and every entry can be clicked.
    click_inside(cx, "send-keys");
    let menu = cx.debug_bounds("keys-menu").expect("menu");
    assert!(
        menu.top() >= px(36.0) && menu.bottom() <= px(480.0) && menu.right() <= px(720.0),
        "{menu:?}"
    );
    let last = cx.debug_bounds("keys-print-screen").expect("last entry");
    assert!(last.bottom() <= menu.bottom());
    h.shutdown();
}

#[gpui::test]
fn keys_menu_sends_the_combination_and_gives_the_focus_back(cx: &mut TestAppContext) {
    use protocol_api::RdpInput;

    let (h, cx) = Harness::new(cx, "keys-send");
    cx.simulate_resize(size(px(720.0), px(480.0)));
    cx.update(|window, _| window.activate_window());
    let (session, stats) = open_mock_session(&h, cx, Protocol::Rdp);
    let Some(crate::state::SessionView::Rdp(view)) = h.state.read_with(cx, |s, _| s.existing_view(session))
    else {
        panic!("rdp view not rendered");
    };
    let focused =
        |cx: &mut VisualTestContext| cx.update(|window, cx| view.focus_handle(cx).is_focused(window));
    let received = |count: usize, cx: &mut VisualTestContext| {
        wait_until(cx, "inputs", |_| {
            stats.rdp_inputs.lock().expect("inputs").len() >= count
        });
        std::mem::take(&mut *stats.rdp_inputs.lock().expect("inputs"))
    };
    assert!(focused(cx));

    // A modifier held when the menu opens is released by the view, which
    // loses the focus, before anything is chosen.
    cx.simulate_modifiers_change(gpui::Modifiers {
        shift: true,
        ..gpui::Modifiers::default()
    });
    click_inside(cx, "send-keys");
    assert!(!focused(cx));
    let before = received(2, cx);
    assert_eq!(before[0], rdp_key(0x2A, false, true));
    assert!(before[1..].iter().all(|i| *i == RdpInput::ReleaseAll));
    assert!(before.len() >= 2);
    // Every input sent before the choice arrived.
    std::thread::sleep(Duration::from_millis(50));
    stats.rdp_inputs.lock().expect("inputs").clear();

    click_inside(cx, "keys-ctrl-alt-del");
    let expected = vec![
        RdpInput::ReleaseAll,
        rdp_key(0x1D, false, true),
        rdp_key(0x38, false, true),
        rdp_key(0x53, true, true),
        rdp_key(0x53, true, false),
        rdp_key(0x38, false, false),
        rdp_key(0x1D, false, false),
        RdpInput::ReleaseAll,
    ];
    assert_eq!(received(expected.len(), cx), expected);
    assert!(h.root.read_with(cx, |r, _| r.keys_menu.is_none()));
    assert!(focused(cx), "the remote desktop has the keyboard again");

    // The same entries in the actions menu of the session. Its list
    // scrolls: the menu fits in the smallest window.
    h.root.update(cx, |r, cx| {
        r.open_session_menu(session, gpui::point(px(300.0), px(20.0)), cx)
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("menu-keys-win").is_none());
    click_inside(cx, "menu-keys");
    let menu = cx.debug_bounds("session-menu").expect("menu");
    assert!(menu.top() >= px(0.0) && menu.bottom() <= px(480.0), "{menu:?}");
    click_inside(cx, "menu-keys-win");
    let expected = vec![
        RdpInput::ReleaseAll,
        rdp_key(0x5B, true, true),
        rdp_key(0x5B, true, false),
        RdpInput::ReleaseAll,
    ];
    assert_eq!(received(expected.len(), cx), expected);
    assert!(h.root.read_with(cx, |r, _| r.session_menu.is_none()));
    assert!(focused(cx));

    // A session that is not the active tab does not offer the keys.
    let (other, _) = open_mock_session(&h, cx, Protocol::Rdp);
    assert_eq!(h.active_tab(cx), Some(other));
    assert_eq!(h.root.read_with(cx, |r, cx| r.keys_target(cx)), Some(other));
    h.shutdown();
}

#[gpui::test]
fn keys_refused_by_a_busy_session_are_released_later(cx: &mut TestAppContext) {
    use protocol_api::{ENGINE_COMMAND_CAPACITY, EngineCommand, RdpInput};

    let (h, cx) = Harness::new(cx, "keys-busy");
    let (session, stats) = open_mock_session(&h, cx, Protocol::Rdp);
    click_inside(cx, "send-keys");
    std::thread::sleep(Duration::from_millis(50));
    stats.rdp_inputs.lock().expect("inputs").clear();

    // Both Tokio workers are blocked: nothing empties the session's queue.
    let (started_tx, started) = std::sync::mpsc::channel();
    let mut gates = Vec::new();
    for _ in 0..2 {
        let (gate, wait) = std::sync::mpsc::channel::<()>();
        let started_tx = started_tx.clone();
        gates.push(gate);
        h.runtime.spawn(async move {
            let _ = started_tx.send(());
            let _ = wait.recv();
        });
    }
    for _ in 0..2 {
        started
            .recv_timeout(Duration::from_secs(5))
            .expect("worker blocked");
    }
    // Room for `ReleaseAll`, Ctrl and Alt only.
    for _ in 0..ENGINE_COMMAND_CAPACITY - 3 {
        h.services
            .sessions()
            .send(session, EngineCommand::Rdp(RdpInput::MouseMove { x: 1, y: 1 }))
            .expect("room");
    }
    click_inside(cx, "keys-ctrl-alt-del");
    let notices = h.state.read_with(cx, |s, _| s.notices.clone());
    assert!(
        notices
            .iter()
            .any(|n| n.level == NoticeLevel::Error && n.text.contains("Could not send Ctrl+Alt+Del")),
        "{notices:?}"
    );
    assert!(h.root.read_with(cx, |r, _| r.keys_menu.is_none()));

    // Still full at the first retry; released once the queue has room.
    cx.executor().advance_clock(Duration::from_millis(150));
    cx.run_until_parked();
    drop(gates);
    wait_until(cx, "keys released", |cx| {
        cx.executor().advance_clock(Duration::from_millis(100));
        stats.rdp_inputs.lock().expect("inputs").last() == Some(&RdpInput::ReleaseAll)
    });
    let keys: Vec<RdpInput> = stats
        .rdp_inputs
        .lock()
        .expect("inputs")
        .iter()
        .filter(|i| !matches!(i, RdpInput::MouseMove { .. }))
        .cloned()
        .collect();
    assert_eq!(
        keys[..4],
        [
            RdpInput::ReleaseAll,
            rdp_key(0x1D, false, true),
            rdp_key(0x38, false, true),
            RdpInput::ReleaseAll,
        ]
    );
    assert!(keys[4..].iter().all(|i| *i == RdpInput::ReleaseAll));
    h.shutdown();
}

#[gpui::test]
fn a_remote_drag_ends_when_released_over_a_notice(cx: &mut TestAppContext) {
    use protocol_api::{MouseButton as Button, RdpInput, SessionSurface};

    let (h, cx) = Harness::new(cx, "rdp-drag");
    cx.simulate_resize(size(px(1000.0), px(700.0)));
    let (session, stats) = open_mock_session(&h, cx, Protocol::Rdp);
    let Some(SessionSurface::Frame { frame, .. }) = h.services.sessions().surface(session) else {
        panic!("no frame");
    };
    frame.lock().expect("frame").resize(800, 600).expect("size");
    h.state.update(cx, |s, cx| {
        s.notify_user(NoticeLevel::Error, "Something happened.", cx);
    });
    let view = h.state.read_with(cx, |s, _| s.existing_view(session));
    let Some(crate::state::SessionView::Rdp(view)) = view else {
        panic!("no view");
    };
    view.update(cx, |_, cx| cx.notify());
    cx.run_until_parked();

    let buttons = |stats: &session_manager::testing::MockStats| -> Vec<(Button, bool)> {
        let inputs = stats.rdp_inputs.lock().expect("inputs");
        let button = |i: &RdpInput| match i {
            RdpInput::MouseButton { button, down, .. } => Some((*button, *down)),
            _ => None,
        };
        inputs.iter().filter_map(button).collect()
    };
    let none = gpui::Modifiers::default();
    let desktop = gpui::point(px(600.0), px(300.0));
    let notice = gpui::point(px(800.0), px(670.0));
    // Over the notice alone, nothing reaches the remote desktop.
    cx.simulate_click(notice, none);
    cx.simulate_mouse_down(desktop, gpui::MouseButton::Left, none);
    cx.simulate_mouse_move(notice, gpui::MouseButton::Left, none);
    cx.simulate_mouse_up(notice, gpui::MouseButton::Left, none);
    wait_until(cx, "button released", |_| buttons(&stats).len() == 2);
    assert_eq!(buttons(&stats), [(Button::Left, true), (Button::Left, false)]);
    h.shutdown();
}

#[gpui::test]
fn ftps_certificate_prompt_shows_the_problem_and_lists_the_trusted_host(cx: &mut TestAppContext) {
    use application::{TrustDecision, TrustReason, TrustSubject};
    use protocol_api::{TlsCertificate, TlsCertificateProblem, TrustOutcome};

    let (h, cx) = Harness::new(cx, "ftps-trust");
    cx.simulate_resize(size(px(1000.0), px(700.0)));
    let verifier = h.services.trust_verifier();
    let certificate = |fingerprint: &str| TlsCertificate {
        host: "ftp.example.test".into(),
        port: 21,
        protocol: Protocol::Ftp,
        common_name: "ftp.example.test".into(),
        subject: "CN=ftp.example.test".into(),
        issuer: "CN=Example Test CA".into(),
        fingerprint: fingerprint.into(),
        problem: TlsCertificateProblem::UnknownIssuer,
        name_mismatch: false,
    };
    let state = h.state.clone();
    let ask = |fingerprint: &str, decision: TrustDecision, cx: &mut VisualTestContext| {
        let task = h
            .runtime
            .spawn(verifier.verify_tls_certificate(SessionId::new(), certificate(fingerprint)));
        wait_until(cx, "certificate prompt", |cx| {
            state.read_with(cx, |s, _| !s.prompts.is_empty())
        });
        // The prompt is drawn while it waits for the answer.
        cx.run_until_parked();
        let prompt = state.read_with(cx, |s, _| s.prompts[0].clone());
        assert!(matches!(prompt.subject, TrustSubject::TlsCertificate(_)));
        let content = crate::root::prompt_content(&prompt);
        state.update(cx, |s, cx| s.answer_prompt(decision, cx));
        let outcome = h.runtime.block_on(task).expect("join");
        (prompt.reason, content, outcome)
    };

    let (reason, (title, lines, changed), outcome) = ask("SHA256:aa", TrustDecision::AcceptAndRemember, cx);
    assert!(matches!(reason, TrustReason::Unknown { .. }));
    assert_eq!(title, "Untrusted FTPS certificate");
    assert!(!changed);
    assert!(lines.iter().any(|l| l == "Fingerprint: SHA256:aa"));
    assert!(lines.iter().any(|l| l.contains("unknown or untrusted authority")));
    assert_eq!(outcome, TrustOutcome::Trusted);

    let (reason, (title, lines, changed), outcome) = ask("SHA256:bb", TrustDecision::Reject, cx);
    assert!(matches!(reason, TrustReason::Changed { .. }));
    assert_eq!(title, "FTPS certificate changed");
    assert!(changed);
    assert!(lines.iter().any(|l| l == "Previously trusted: SHA256:aa"));
    assert_eq!(outcome, TrustOutcome::Changed);

    // The remembered certificate is listed with the other known hosts.
    h.root.update(cx, |root, cx| root.open_known_hosts(cx));
    let root = h.root.clone();
    wait_until(cx, "known hosts loaded", |cx| {
        root.read_with(cx, |r, _| matches!(&r.dialog, Some(Dialog::KnownHosts(Some(_)))))
    });
    let hosts = root.read_with(cx, |r, _| match &r.dialog {
        Some(Dialog::KnownHosts(Some(hosts))) => hosts.clone(),
        _ => Vec::new(),
    });
    assert_eq!(hosts.len(), 1);
    assert_eq!(
        (
            hosts[0].protocol,
            hosts[0].key_type.as_str(),
            hosts[0].fingerprint.as_str()
        ),
        (Protocol::Ftp, "x509", "SHA256:aa")
    );
    h.shutdown();
}
