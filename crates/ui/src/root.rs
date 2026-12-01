//! Root view of a window: profile sidebar, session tabs, content area and
//! dialogs.

use application::{
    ConnectCredentials, CredentialNeed, TrustDecision, TrustPrompt, TrustReason, TrustSubject, WindowId,
};
use domain::{ConnectionProfile, Protocol, SecretString, SessionId, SessionStatus};
use gpui::{
    AnyElement, App, AppContext, Bounds, Context, Entity, FocusHandle, Focusable, SharedString, Subscription,
    WeakEntity, Window, WindowBounds, WindowOptions, div, prelude::*, px, size,
};
use storage::KnownHost;

use crate::profile_editor::{EditorEvent, ProfileEditor};
use crate::state::{AppState, NoticeLevel, SessionView};
use crate::text_input::{Submitted, TextInput};
use crate::theme;
use crate::widgets::{button, checkbox, danger_button, small_button};

pub(crate) enum Dialog {
    Credentials {
        profile: Box<ConnectionProfile>,
        need: CredentialNeed,
        username: Entity<TextInput>,
        secret: Entity<TextInput>,
        remember: bool,
        _submit: Subscription,
    },
    CloseSession(SessionId),
    Transfer {
        export: bool,
        path: Entity<TextInput>,
        _submit: Subscription,
    },
    KnownHosts(Option<Vec<KnownHost>>),
    Quit,
}

/// Root view of one window.
pub struct RootView {
    window_id: WindowId,
    state: Entity<AppState>,
    pub(crate) editor: Option<Entity<ProfileEditor>>,
    pub(crate) dialog: Option<Dialog>,
    focus_handle: FocusHandle,
    focus_active: bool,
    _subscriptions: Vec<Subscription>,
}

/// Opens a new window. Returns its identifier.
pub fn open_window(state: Entity<AppState>, cx: &mut App) -> Option<WindowId> {
    let window_id = state.update(cx, |s, _| s.workspace.add_window());
    let bounds = Bounds::centered(None, size(px(1280.0), px(820.0)), cx);
    let handle = cx
        .open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(gpui::TitlebarOptions {
                    title: Some("Remote Manager".into()),
                    ..Default::default()
                }),
                window_min_size: Some(size(px(720.0), px(480.0))),
                app_id: Some("remote-manager".into()),
                ..Default::default()
            },
            |window, cx| {
                let view = cx.new(|cx| RootView::new(window_id, state.clone(), cx));
                let close_state = state.clone();
                window.on_window_should_close(cx, move |_window, cx| {
                    close_state.update(cx, |s, cx| should_close_window(s, window_id, cx))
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
/// Connects `profile` and opens its session in a tab of `window_id`.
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
    cx: &mut Context<AppState>,
) {
    let services = state.services.clone();
    let id = profile.id;
    state.run_async(
        cx,
        async move { services.connect(id, credentials).await },
        move |state, result, cx| {
            match result {
                Ok(session) => {
                    state.workspace.open_tab(window_id, session);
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
        cx.quit();
    }
    true
}

impl RootView {
    pub(crate) fn new(window_id: WindowId, state: Entity<AppState>, cx: &mut Context<Self>) -> Self {
        let observe = cx.observe(&state, |this: &mut Self, state, cx| {
            if state.read(cx).pending_quit_request == Some(this.window_id) {
                state.update(cx, |s, _| s.pending_quit_request = None);
                this.dialog = Some(Dialog::Quit);
            }
            cx.notify();
        });
        Self {
            window_id,
            state,
            editor: None,
            dialog: None,
            focus_handle: cx.focus_handle(),
            focus_active: false,
            _subscriptions: vec![observe],
        }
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

    pub(crate) fn new_profile(&mut self, protocol: Protocol, cx: &mut Context<Self>) {
        let state = self.state.clone();
        let editor = cx.new(|cx| ProfileEditor::new_profile(state, protocol, cx));
        self.open_editor(editor, cx);
    }

    fn edit_profile(&mut self, profile: ConnectionProfile, cx: &mut Context<Self>) {
        let state = self.state.clone();
        let editor = cx.new(|cx| ProfileEditor::edit(state, profile, cx));
        self.open_editor(editor, cx);
    }

    /// Starts the connection flow (asks for credentials when needed).
    pub(crate) fn connect(&mut self, profile: ConnectionProfile, cx: &mut Context<Self>) {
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
                        start_connect(state, root, window_id, profile, ConnectCredentials::default(), cx);
                    }
                    Ok(need) => {
                        let _ = root.update(cx, |root, cx| root.ask_credentials(profile, need, cx));
                    }
                    Err(err) => state.notify_user(NoticeLevel::Error, format!("Cannot connect: {err}"), cx),
                },
            );
        });
    }

    fn ask_credentials(&mut self, profile: ConnectionProfile, need: CredentialNeed, cx: &mut Context<Self>) {
        let username = cx.new(|cx| TextInput::new(cx, "User name").with_text(profile.username.clone()));
        let placeholder = if need == CredentialNeed::KeyPassphrase {
            "Key passphrase"
        } else {
            "Password"
        };
        let secret = cx.new(|cx| TextInput::new(cx, placeholder).masked());
        let submit = cx.subscribe(&secret, |this: &mut Self, _, _: &Submitted, cx| {
            this.submit_credentials(cx)
        });
        self.dialog = Some(Dialog::Credentials {
            profile: Box::new(profile),
            need,
            username,
            secret,
            remember: false,
            _submit: submit,
        });
        cx.notify();
    }

    pub(crate) fn submit_credentials(&mut self, cx: &mut Context<Self>) {
        let Some(Dialog::Credentials {
            profile,
            need,
            username,
            secret,
            remember,
            ..
        }) = self.dialog.take()
        else {
            return;
        };
        let typed_secret = secret.read(cx).text().to_owned();
        secret.update(cx, |input, cx| input.clear(cx));
        let user = username.read(cx).text().trim().to_owned();
        let credentials = ConnectCredentials {
            username: (need == CredentialNeed::UsernameAndPassword).then_some(user),
            secret: (!typed_secret.is_empty()).then(|| SecretString::new(typed_secret)),
            remember,
        };
        self.do_connect(*profile, credentials, cx);
        cx.notify();
    }

    fn do_connect(
        &mut self,
        profile: ConnectionProfile,
        credentials: ConnectCredentials,
        cx: &mut Context<Self>,
    ) {
        let window_id = self.window_id;
        let root = cx.entity().downgrade();
        self.state.update(cx, |state, cx| {
            start_connect(state, root, window_id, profile, credentials, cx);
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
            .join("remote-manager-profiles.json")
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

    fn open_known_hosts(&mut self, cx: &mut Context<Self>) {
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
            state.windows.clear();
        });
        cx.quit();
    }

    // ----- rendering --------------------------------------------------------

    fn render_sidebar(&self, cx: &mut Context<Self>) -> AnyElement {
        let state = self.state.read(cx);
        let catalog = state.catalog.clone();
        let detached: Vec<(SessionId, String, SessionStatus)> = state
            .workspace
            .detached()
            .iter()
            .filter_map(|id| state.session(*id))
            .map(|s| (s.snapshot.id, s.label(), s.snapshot.status.clone()))
            .collect();

        let mut list = div()
            .id("profile-list")
            .flex()
            .flex_col()
            .flex_1()
            .overflow_y_scroll()
            .gap(px(1.0));

        let mut groups: Vec<(Option<String>, Vec<&ConnectionProfile>)> = Vec::new();
        for group in &catalog.groups {
            let members: Vec<_> = catalog
                .profiles
                .iter()
                .filter(|p| p.group_id == Some(group.id))
                .collect();
            if !members.is_empty() {
                groups.push((Some(group.name.clone()), members));
            }
        }
        let ungrouped: Vec<_> = catalog
            .profiles
            .iter()
            .filter(|p| {
                p.group_id
                    .is_none_or(|g| !catalog.groups.iter().any(|x| x.id == g))
            })
            .collect();
        if !ungrouped.is_empty() {
            groups.push((None, ungrouped));
        }
        if catalog.profiles.is_empty() {
            list = list.child(
                div()
                    .p_3()
                    .text_sm()
                    .text_color(theme::muted())
                    .child("No profile yet. Create one with “+ SSH” or “+ RDP”."),
            );
        }
        for (group_name, profiles) in groups {
            list = list.child(
                div()
                    .px_3()
                    .pt_2()
                    .text_xs()
                    .text_color(theme::muted())
                    .child(group_name.unwrap_or_else(|| "Ungrouped".into()).to_uppercase()),
            );
            for profile in profiles {
                let edit_profile = profile.clone();
                let connect_profile = profile.clone();
                let id = profile.id;
                list = list.child(
                    div()
                        .id(SharedString::from(format!("profile-{id}")))
                        .flex()
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .px_3()
                        .py_1()
                        .hover(|s| s.bg(theme::surface()))
                        .cursor_pointer()
                        .on_click(
                            cx.listener(move |this, _, _, cx| this.edit_profile(edit_profile.clone(), cx)),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .overflow_hidden()
                                .child(
                                    div()
                                        .text_sm()
                                        .text_color(theme::text())
                                        .child(profile.name.clone()),
                                )
                                .child(div().text_xs().text_color(theme::muted()).child(format!(
                                    "{} · {}",
                                    profile.protocol(),
                                    profile.host
                                ))),
                        )
                        .child(
                            small_button(SharedString::from(format!("connect-{id}")), "Connect").on_click(
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.connect(connect_profile.clone(), cx);
                                }),
                            ),
                        ),
                );
            }
        }

        let mut background = div().flex().flex_col();
        if !detached.is_empty() {
            background = background.child(
                div()
                    .px_3()
                    .pt_2()
                    .text_xs()
                    .text_color(theme::muted())
                    .child("BACKGROUND SESSIONS"),
            );
            for (id, label, status) in detached {
                background = background.child(
                    div()
                        .id(SharedString::from(format!("bg-{id}")))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap_2()
                        .px_3()
                        .py_1()
                        .cursor_pointer()
                        .hover(|s| s.bg(theme::surface()))
                        .on_click(cx.listener(move |this, _, _, cx| this.activate(id, cx)))
                        .child(
                            div()
                                .w(px(8.0))
                                .h(px(8.0))
                                .rounded_full()
                                .bg(theme::status_color(&status)),
                        )
                        .child(div().text_sm().text_color(theme::text()).child(label)),
                );
            }
        }

        div()
            .flex()
            .flex_col()
            .w(px(270.0))
            .h_full()
            .bg(theme::panel())
            .border_r_1()
            .border_color(theme::border())
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .gap_1()
                    .p_2()
                    .child(
                        button("new-ssh", "+ SSH", true).on_click(cx.listener(|this, _, _, cx| {
                            this.new_profile(Protocol::Ssh, cx);
                        })),
                    )
                    .child(
                        button("new-rdp", "+ RDP", true).on_click(cx.listener(|this, _, _, cx| {
                            this.new_profile(Protocol::Rdp, cx);
                        })),
                    )
                    .child(
                        small_button("import", "Import").on_click(cx.listener(|this, _, _, cx| {
                            this.open_transfer(false, cx);
                        })),
                    )
                    .child(
                        small_button("export", "Export").on_click(cx.listener(|this, _, _, cx| {
                            this.open_transfer(true, cx);
                        })),
                    )
                    .child(small_button("known-hosts", "Trusted hosts").on_click(cx.listener(
                        |this, _, _, cx| {
                            this.open_known_hosts(cx);
                        },
                    ))),
            )
            .child(list)
            .child(background)
            .into_any_element()
    }

    fn render_tabs(&self, cx: &mut Context<Self>) -> AnyElement {
        let state = self.state.read(cx);
        let tabs = state
            .workspace
            .window(self.window_id)
            .cloned()
            .unwrap_or_default();
        let mut bar = div()
            .id("tab-bar")
            .flex()
            .flex_row()
            .h(px(34.0))
            .bg(theme::panel())
            .border_b_1()
            .border_color(theme::border())
            .overflow_x_scroll();
        for id in tabs.tabs {
            let Some(info) = state.session(id) else {
                continue;
            };
            let active = tabs.active == Some(id) && self.editor.is_none();
            bar = bar.child(
                div()
                    .id(SharedString::from(format!("tab-{id}")))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .px_3()
                    .max_w(px(260.0))
                    .border_r_1()
                    .border_color(theme::border())
                    .bg(if active {
                        theme::background()
                    } else {
                        theme::panel()
                    })
                    .border_t_2()
                    .border_color(if active { theme::accent() } else { theme::border() })
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, _, cx| this.activate(id, cx)))
                    .child(
                        div()
                            .w(px(8.0))
                            .h(px(8.0))
                            .rounded_full()
                            .bg(theme::status_color(&info.snapshot.status)),
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(theme::text())
                            .overflow_hidden()
                            .child(info.label()),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("tab-close-{id}")))
                            .px_1()
                            .text_color(theme::muted())
                            .hover(|s| s.text_color(theme::text()))
                            .child("×")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.dialog = Some(Dialog::CloseSession(id));
                                cx.notify();
                            })),
                    ),
            );
        }
        bar.into_any_element()
    }

    fn render_session_header(&self, id: SessionId, view: &SessionView, cx: &mut Context<Self>) -> AnyElement {
        let state = self.state.read(cx);
        let Some(info) = state.session(id) else {
            return div().into_any_element();
        };
        let status = info.snapshot.status.clone();
        let mut header = div()
            .flex()
            .flex_row()
            .items_center()
            .gap_2()
            .px_3()
            .py_1()
            .bg(theme::panel())
            .border_b_1()
            .border_color(theme::border())
            .child(
                div()
                    .w(px(8.0))
                    .h(px(8.0))
                    .rounded_full()
                    .bg(theme::status_color(&status)),
            )
            .child(
                div()
                    .text_sm()
                    .text_color(theme::text())
                    .child(status.to_string()),
            )
            .child(div().flex_1());
        if status.is_active() {
            header = header.child(small_button("disconnect", "Disconnect").on_click(cx.listener(
                move |this, _, _, cx| {
                    let result = this.state.read(cx).services.sessions().disconnect(id);
                    if let Err(err) = result {
                        this.state
                            .update(cx, |s, cx| s.notify_user(NoticeLevel::Error, err.to_string(), cx));
                    }
                },
            )));
        }
        if status.can_reconnect() {
            header = header.child(small_button("reconnect", "Reconnect").on_click(cx.listener(
                move |this, _, _, cx| {
                    let result = this.state.read(cx).services.sessions().reconnect(id);
                    if let Err(err) = result {
                        this.state
                            .update(cx, |s, cx| s.notify_user(NoticeLevel::Error, err.to_string(), cx));
                    }
                },
            )));
        }
        if let SessionView::Terminal(terminal) = view {
            let t = terminal.clone();
            header = header
                .child(small_button("copy", "Copy").on_click(cx.listener({
                    let t = t.clone();
                    move |_, _, _, cx| t.update(cx, |v, cx| v.copy_selection(cx))
                })))
                .child(small_button("paste", "Paste").on_click(cx.listener({
                    let t = t.clone();
                    move |_, _, _, cx| t.update(cx, |v, cx| v.paste(cx))
                })));
            if terminal.read(cx).sftp_available() && status == SessionStatus::Connected {
                let label = if terminal.read(cx).sftp_open() {
                    "Hide files"
                } else {
                    "Files"
                };
                header = header.child(small_button("files", label).on_click(cx.listener(
                    move |_, _, _, cx| {
                        t.update(cx, |v, cx| v.toggle_sftp(cx));
                    },
                )));
            }
        }
        header
            .child(small_button("detach", "Send to background").on_click(cx.listener(
                move |this, _, _, cx| {
                    this.detach(id, cx);
                },
            )))
            .child(
                small_button("new-window", "New window").on_click(cx.listener(move |this, _, _, cx| {
                    this.move_to_new_window(id, cx);
                })),
            )
            .child(
                small_button("close", "Close session").on_click(cx.listener(move |this, _, _, cx| {
                    this.dialog = Some(Dialog::CloseSession(id));
                    cx.notify();
                })),
            )
            .into_any_element()
    }

    fn render_failure(&self, id: SessionId, cx: &mut Context<Self>) -> Option<AnyElement> {
        let state = self.state.read(cx);
        let SessionStatus::Failed(failure) = &state.session(id)?.snapshot.status else {
            return None;
        };
        Some(
            div()
                .p_3()
                .bg(gpui::rgb(0x3a2222))
                .text_sm()
                .text_color(theme::text())
                .child(failure.to_string())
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
            .gap_2()
            .text_color(theme::muted())
            .child(div().text_xl().text_color(theme::text()).child("Remote Manager"))
            .child("Select a profile and press Connect, or create a new profile.")
            .child("Sessions keep running when you switch tabs or send them to the background.")
            .into_any_element()
    }

    fn render_prompt(&self, prompt: &TrustPrompt, cx: &mut Context<Self>) -> AnyElement {
        let (title, lines, changed) = match (&prompt.subject, &prompt.reason) {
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
                    lines.push("The certificate could not be verified by the system (self-signed or unknown authority).".into());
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
        };
        let mut body = div().flex().flex_col().gap_1();
        for line in lines {
            body = body.child(div().text_sm().child(line));
        }
        let mut actions = div().flex().flex_row().gap_2().pt_3().child(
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
        modal(
            title,
            body.child(actions).into_any_element(),
            if changed {
                theme::danger()
            } else {
                theme::warning()
            },
        )
    }

    fn render_dialog(&self, dialog: &Dialog, cx: &mut Context<Self>) -> AnyElement {
        match dialog {
            Dialog::Credentials {
                profile,
                need,
                username,
                secret,
                remember,
                ..
            } => {
                let mut body = div().flex().flex_col().gap_2().child(
                    div()
                        .text_sm()
                        .child(format!("{} ({})", profile.name, profile.host)),
                );
                if *need == CredentialNeed::UsernameAndPassword {
                    body = body.child(username.clone());
                }
                let remember_label = if *need == CredentialNeed::KeyPassphrase {
                    "Save the passphrase in the system keychain"
                } else {
                    "Save the password in the system keychain"
                };
                body = body
                    .child(secret.clone())
                    .child(
                        checkbox("remember", remember_label, *remember).on_click(cx.listener(
                            |this, _, _, cx| {
                                if let Some(Dialog::Credentials { remember, .. }) = &mut this.dialog {
                                    *remember = !*remember;
                                }
                                cx.notify();
                            },
                        )),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap_2()
                            .child(button("cred-connect", "Connect", true).on_click(cx.listener(
                                |this, _, _, cx| {
                                    this.submit_credentials(cx);
                                },
                            )))
                            .child(button("cred-cancel", "Cancel", false).on_click(cx.listener(
                                |this, _, _, cx| {
                                    if let Some(Dialog::Credentials { secret, .. }) = this.dialog.take() {
                                        secret.update(cx, |input, cx| input.clear(cx));
                                    }
                                    cx.notify();
                                },
                            ))),
                    );
                modal("Credentials", body.into_any_element(), theme::accent())
            }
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
                    .child(div().text_sm().child(format!("Close “{label}”?")))
                    .child(div().text_xs().text_color(theme::muted()).child(
                        "Closing ends the remote session. Sending it to the background keeps it connected.",
                    ))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap_2()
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
                modal("Close session", body.into_any_element(), theme::warning())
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
                        "Only Remote Manager JSON exports are accepted. Invalid entries are skipped; existing profiles are never overwritten.",
                        "Import",
                    )
                };
                let body = div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(div().text_xs().text_color(theme::muted()).child(hint))
                    .child(path.clone())
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap_2()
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
            Dialog::KnownHosts(hosts) => {
                let mut body = div()
                    .id("known-hosts")
                    .flex()
                    .flex_col()
                    .gap_1()
                    .max_h(px(420.0))
                    .overflow_y_scroll();
                match hosts {
                    None => body = body.child(div().text_sm().child("Loading…")),
                    Some(hosts) if hosts.is_empty() => {
                        body = body.child(
                            div()
                                .text_sm()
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
                let content = div().flex().flex_col().gap_2().child(body).child(
                    button("hosts-close", "Close", false).on_click(cx.listener(|this, _, _, cx| {
                        this.dialog = None;
                        cx.notify();
                    })),
                );
                modal("Trusted servers", content.into_any_element(), theme::accent())
            }
            Dialog::Quit => {
                let count = self.state.read(cx).open_session_count();
                let body = div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(div().text_sm().child(format!(
                        "{count} session(s) are open. Quitting closes all of them."
                    )))
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap_2()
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
                modal("Quit Remote Manager", body.into_any_element(), theme::warning())
            }
        }
    }

    fn render_notices(&self, cx: &mut Context<Self>) -> AnyElement {
        let state = self.state.read(cx);
        let mut column = div().flex().flex_col().gap_1().p_2();
        let transfers: Vec<_> = state.transfers.values().cloned().collect();
        for transfer in transfers {
            column = column.child(div().text_xs().text_color(theme::muted()).child(format!(
                "{}: {} / {} bytes",
                transfer.name,
                transfer.done,
                transfer.total.map(|t| t.to_string()).unwrap_or_else(|| "?".into())
            )));
        }
        for notice in state.notices.clone() {
            let id = notice.id;
            column = column.child(
                div()
                    .id(SharedString::from(format!("notice-{id}")))
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .px_3()
                    .py_1()
                    .rounded_sm()
                    .bg(match notice.level {
                        NoticeLevel::Info => theme::surface(),
                        NoticeLevel::Error => gpui::rgb(0x5a2a2a),
                    })
                    .text_sm()
                    .text_color(theme::text())
                    .child(notice.text)
                    .child(
                        div()
                            .id(SharedString::from(format!("notice-close-{id}")))
                            .cursor_pointer()
                            .child("×")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.state.update(cx, |s, cx| s.dismiss_notice(id, cx));
                            })),
                    ),
            );
        }
        column.into_any_element()
    }
}

fn modal(title: &str, body: AnyElement, accent: gpui::Rgba) -> AnyElement {
    div()
        .absolute()
        .top_0()
        .left_0()
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .bg(gpui::rgba(0x0000_0099))
        .child(
            div()
                .id("modal")
                .occlude()
                .flex()
                .flex_col()
                .gap_2()
                .w(px(560.0))
                .p_4()
                .rounded_md()
                .bg(theme::panel())
                .border_1()
                .border_color(accent)
                .text_color(theme::text())
                .child(div().text_lg().child(title.to_owned()))
                .child(body),
        )
        .into_any_element()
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

        // Update the window title.
        let title = match &active {
            Some(id) => self
                .state
                .read(cx)
                .session(*id)
                .map(|s| format!("{} — Remote Manager", s.label()))
                .unwrap_or_else(|| "Remote Manager".into()),
            None => "Remote Manager".into(),
        };
        window.set_window_title(&title);

        let content: AnyElement = if let Some(editor) = &self.editor {
            editor.clone().into_any_element()
        } else if let Some((id, view)) = &active_view {
            if self.focus_active {
                self.focus_active = false;
                match view {
                    SessionView::Terminal(v) => window.focus(&v.focus_handle(cx)),
                    SessionView::Rdp(v) => window.focus(&v.focus_handle(cx)),
                }
            }
            let body: AnyElement = match view {
                SessionView::Terminal(v) => v.clone().into_any_element(),
                SessionView::Rdp(v) => v.clone().into_any_element(),
            };
            let mut column = div()
                .flex()
                .flex_col()
                .size_full()
                .child(self.render_session_header(*id, view, cx));
            if let Some(failure) = self.render_failure(*id, cx) {
                column = column.child(failure);
            }
            column
                .child(div().flex_1().overflow_hidden().child(body))
                .into_any_element()
        } else {
            self.render_welcome()
        };

        let prompt = self.state.read(cx).prompts.front().cloned();
        let overlay: Option<AnyElement> = match (&prompt, &self.dialog) {
            (Some(prompt), _) => Some(self.render_prompt(prompt, cx)),
            (None, Some(dialog)) => Some(self.render_dialog(dialog, cx)),
            (None, None) => None,
        };

        let mut root = div()
            .relative()
            .flex()
            .flex_row()
            .size_full()
            .bg(theme::background())
            .text_color(theme::text())
            .track_focus(&self.focus_handle)
            .child(self.render_sidebar(cx))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .h_full()
                    .child(self.render_tabs(cx))
                    .child(div().flex_1().overflow_hidden().child(content))
                    .child(self.render_notices(cx)),
            );
        if let Some(overlay) = overlay {
            root = root.child(overlay);
        }
        root
    }
}
