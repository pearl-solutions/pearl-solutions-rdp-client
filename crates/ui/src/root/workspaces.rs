//! Saved workspaces in the sidebar.
//!
//! A saved workspace is a named, ordered list of connections. "Save tabs"
//! records the connections shown as tabs in this window; opening a
//! workspace shows the sessions that are already open and connects the
//! others, in order. Nothing connects unless the user opens a workspace.
//!
//! Connections started from a workspace go through the normal flow (saved
//! or typed credentials, host-key and certificate prompts). They are
//! started one after the other: the next one starts when the previous one
//! has been handed to the session manager or its credential prompt was
//! cancelled, so credential prompts never overlap and tabs keep the
//! workspace order.

use std::collections::{HashMap, VecDeque};

use domain::{ConnectionProfile, ProfileId, Protocol, SavedWorkspace, SavedWorkspaceId, SessionId};
use gpui::{AnyElement, App, AppContext, Context, FontWeight, SharedString, WeakEntity, div, prelude::*, px};

use super::sidebar::icon_button;
use super::{Dialog, RootView};
use crate::i18n::{t, t_key, tf, tn};
use crate::state::NoticeLevel;
use crate::text_input::{Submitted, TextInput};
use crate::theme;
use crate::widgets::{small_button, tooltip};

/// A session to move must never become a new connection if the user
/// closes it while another step is waiting for credentials.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OpenStep {
    Show(SessionId),
    Connect(ProfileId, Protocol),
}

/// One ordered queue for both existing sessions and new connections.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct OpenPlan {
    steps: VecDeque<OpenStep>,
    pub(super) used: usize,
    pub(super) limit: usize,
    pub(super) new_sessions: usize,
    pub(super) skipped: usize,
    pub(super) missing: usize,
}

impl OpenPlan {
    pub(crate) fn can_open(&self) -> bool {
        !self.steps.is_empty()
    }

    pub(super) fn reused(&self) -> usize {
        self.steps.len() - self.new_sessions
    }
}

/// Allocate free slots to new connections in saved order. Existing
/// sessions still fit even after the last slot has been allocated.
fn plan_open(
    requested: &[ProfileId],
    profiles: &[ConnectionProfile],
    used: usize,
    limit: usize,
    open_session: impl Fn(ProfileId) -> Option<SessionId>,
) -> OpenPlan {
    let mut plan = OpenPlan {
        steps: VecDeque::new(),
        used,
        limit,
        new_sessions: 0,
        skipped: 0,
        missing: 0,
    };
    let protocols: HashMap<_, _> = profiles.iter().map(|p| (p.id, p.protocol())).collect();
    for id in requested {
        let Some(&protocol) = protocols.get(id) else {
            plan.missing += 1;
            continue;
        };
        if let Some(session) = open_session(*id) {
            plan.steps.push_back(OpenStep::Show(session));
        } else if plan.new_sessions < limit.saturating_sub(used) {
            plan.steps.push_back(OpenStep::Connect(*id, protocol));
            plan.new_sessions += 1;
        } else {
            plan.skipped += 1;
        }
    }
    plan
}

/// Lets the queued connections of `root` continue once the current state
/// update is over (`AppState` may be leased when this is called).
pub(crate) fn connect_step_done_later(root: WeakEntity<RootView>, cx: &mut App) {
    cx.defer(move |cx| {
        let _ = root.update(cx, |root, cx| root.connect_step_done(cx));
    });
}

impl RootView {
    /// Connections shown as tabs in this window, in tab order (each once).
    /// The file explorer of an SSH profile is not saved (ADR 0021).
    pub(crate) fn tab_profiles(&self, cx: &App) -> Vec<ProfileId> {
        let state = self.state.read(cx);
        let Some(tabs) = state.workspace.window(self.window_id) else {
            return Vec::new();
        };
        let mut profiles = Vec::new();
        for session in &tabs.tabs {
            if let Some(info) = state.session(*session)
                && info.is_main()
                && !profiles.contains(&info.snapshot.profile_id)
                && state
                    .catalog
                    .profiles
                    .iter()
                    .any(|p| p.id == info.snapshot.profile_id)
            {
                profiles.push(info.snapshot.profile_id);
            }
        }
        profiles
    }

    /// Opens the dialog that saves this window's tabs as a new workspace
    /// (`None`) or renames `workspace`.
    pub(crate) fn open_workspace_dialog(
        &mut self,
        workspace: Option<SavedWorkspace>,
        cx: &mut Context<Self>,
    ) {
        let profiles = match &workspace {
            Some(existing) => existing.profiles.clone(),
            None => self.tab_profiles(cx),
        };
        if profiles.is_empty() {
            self.state.update(cx, |s, cx| {
                s.notify_user(
                    NoticeLevel::Info,
                    t("Open some connections first, then save them."),
                    cx,
                );
            });
            return;
        }
        let text = workspace.as_ref().map(|w| w.name.clone()).unwrap_or_default();
        let name = cx.new(|cx| TextInput::new(cx, t_key("Workspace name")).with_text(text));
        let submit = cx.subscribe(&name, |this: &mut Self, _, _: &Submitted, cx| {
            this.submit_workspace_dialog(cx);
        });
        let workspace = workspace.unwrap_or_else(|| SavedWorkspace::new("", profiles));
        self.dialog = Some(Dialog::WorkspaceName {
            workspace,
            name,
            error: None,
            _submit: submit,
        });
        cx.notify();
    }

    /// Validates and saves the workspace dialog.
    pub(crate) fn submit_workspace_dialog(&mut self, cx: &mut Context<Self>) {
        let Some(Dialog::WorkspaceName {
            workspace,
            name,
            error,
            ..
        }) = &mut self.dialog
        else {
            return;
        };
        let mut candidate = workspace.clone();
        candidate.name = name.read(cx).text().trim().to_owned();
        let duplicate = self
            .state
            .read(cx)
            .catalog
            .workspaces
            .iter()
            .any(|w| w.id != candidate.id && w.name.eq_ignore_ascii_case(&candidate.name));
        if let Err(err) = candidate.validate() {
            *error = Some(err.to_string());
            cx.notify();
            return;
        }
        if duplicate {
            *error = Some(t("A workspace with this name already exists.").to_owned());
            cx.notify();
            return;
        }
        self.dialog = None;
        self.save_workspace(candidate, cx);
        cx.notify();
    }

    /// Replaces the connections of `workspace` with this window's tabs.
    pub(crate) fn update_workspace_tabs(&mut self, mut workspace: SavedWorkspace, cx: &mut Context<Self>) {
        let profiles = self.tab_profiles(cx);
        if profiles.is_empty() {
            self.state.update(cx, |s, cx| {
                s.notify_user(NoticeLevel::Info, t("No open tab to save in this window."), cx);
            });
            return;
        }
        workspace.profiles = profiles;
        self.save_workspace(workspace, cx);
    }

    fn save_workspace(&mut self, workspace: SavedWorkspace, cx: &mut Context<Self>) {
        self.state.update(cx, |state, cx| {
            let services = state.services.clone();
            let name = workspace.name.clone();
            let count = workspace.profiles.len();
            state.run_async(
                cx,
                async move { services.save_workspace(workspace).await },
                move |state, result, cx| {
                    match result {
                        Ok(()) => state.notify_user(
                            NoticeLevel::Info,
                            tn(
                                "Workspace “{name}” saved ({count} connection).",
                                "Workspace “{name}” saved ({count} connections).",
                                count,
                                &[("name", &name)],
                            ),
                            cx,
                        ),
                        Err(err) => state.notify_user(
                            NoticeLevel::Error,
                            tf("Could not save the workspace: {err}", &[("err", &err)]),
                            cx,
                        ),
                    }
                    state.reload_catalog(cx);
                },
            );
        });
    }

    /// Deletes a saved workspace (connections and sessions are kept).
    pub(crate) fn delete_workspace(&mut self, id: SavedWorkspaceId, cx: &mut Context<Self>) {
        self.dialog = None;
        self.state.update(cx, |state, cx| {
            let services = state.services.clone();
            state.run_async(
                cx,
                async move { services.delete_workspace(id).await },
                |state, result, cx| {
                    if let Err(err) = result {
                        state.notify_user(
                            NoticeLevel::Error,
                            tf("Could not delete the workspace: {err}", &[("err", &err)]),
                            cx,
                        );
                    }
                    state.reload_catalog(cx);
                },
            );
        });
        cx.notify();
    }

    /// Ask before moving any views or starting any connections if the
    /// workspace would exceed the global limit, including detached sessions.
    pub(crate) fn open_saved_workspace(&mut self, workspace: &SavedWorkspace, cx: &mut Context<Self>) {
        self.open_profiles(&workspace.name, &workspace.profiles, cx);
    }

    /// The group picker and saved workspaces use the same capacity checks,
    /// ordered credential prompts and session reuse policy.
    pub(super) fn open_profiles(&mut self, name: &str, ids: &[ProfileId], cx: &mut Context<Self>) {
        let plan = {
            let state = self.state.read(cx);
            let sessions = state.services.sessions();
            plan_open(
                ids,
                &state.catalog.profiles,
                sessions.len(),
                sessions.max_sessions(),
                |id| state.profile_session(id).map(|s| s.snapshot.id),
            )
        };
        if plan.skipped > 0 {
            self.dialog = Some(Dialog::WorkspaceCapacity {
                name: name.to_owned(),
                plan,
            });
            cx.notify();
        } else {
            self.queue_workspace(name, plan, cx);
        }
    }

    pub(crate) fn confirm_workspace(&mut self, cx: &mut Context<Self>) {
        if let Some(Dialog::WorkspaceCapacity { name, plan }) = self.dialog.take() {
            self.queue_workspace(&name, plan, cx);
        }
    }

    fn queue_workspace(&mut self, name: &str, plan: OpenPlan, cx: &mut Context<Self>) {
        if plan.missing > 0 {
            self.state.update(cx, |state, cx| {
                state.notify_user(
                    NoticeLevel::Info,
                    tn(
                        "{count} connection of “{name}” no longer exists and was skipped.",
                        "{count} connections of “{name}” no longer exist and were skipped.",
                        plan.missing,
                        &[("name", &name)],
                    ),
                    cx,
                );
            });
        }
        for step in plan.steps {
            if !self.connect_queue.contains(&step) {
                self.connect_queue.push_back(step);
            }
        }
        self.editor = None;
        self.focus_active = true;
        self.advance_connect_queue(cx);
        cx.notify();
    }

    /// Move reusable views in order until the next asynchronous connection.
    /// Recheck before each start: another window can open a session while
    /// a credential prompt is on screen. The manager enforces the final limit.
    pub(crate) fn advance_connect_queue(&mut self, cx: &mut Context<Self>) {
        if self.connect_queue.is_empty()
            || self.queue_busy
            || matches!(
                self.dialog,
                Some(Dialog::Credentials { .. } | Dialog::WorkspaceCapacity { .. })
            )
        {
            return;
        }
        self.focus_active = true;
        let next = self.state.update(cx, |state, cx| {
            while let Some(step) = self.connect_queue.pop_front() {
                let sessions = state.services.sessions();
                let session = match step {
                    OpenStep::Show(session) => session,
                    OpenStep::Connect(id, protocol) => {
                        if let Some(info) = state.profile_session(id) {
                            info.snapshot.id
                        } else if sessions.len() >= sessions.max_sessions() {
                            state.notify_user(
                                NoticeLevel::Info,
                                t("Session limit reached. Skipped a connection."),
                                cx,
                            );
                            continue;
                        } else if let Some(profile) = state
                            .catalog
                            .profiles
                            .iter()
                            .find(|p| p.id == id && p.protocol() == protocol)
                        {
                            return Some(profile.clone());
                        } else {
                            continue;
                        }
                    }
                };
                if sessions.snapshot(session).is_some() {
                    state.workspace.open_tab(self.window_id, session);
                    cx.notify();
                }
            }
            None
        });
        if let Some(profile) = next {
            self.queue_busy = true;
            self.connect(profile, cx);
        }
    }

    /// The connection started last was handed to the session manager,
    /// failed, or its credential prompt was cancelled.
    pub(crate) fn connect_step_done(&mut self, cx: &mut Context<Self>) {
        self.queue_busy = false;
        self.advance_connect_queue(cx);
    }

    /// The "Workspaces" block of the sidebar.
    pub(super) fn render_workspaces(&self, cx: &mut Context<Self>) -> AnyElement {
        let state = self.state.read(cx);
        let workspaces = state.catalog.workspaces.clone();
        let has_tabs = state
            .workspace
            .window(self.window_id)
            .is_some_and(|t| !t.tabs.is_empty());

        let header = div()
            .flex()
            .flex_row()
            .flex_none()
            .items_center()
            .justify_between()
            .pl_4()
            .pr_3()
            .pt_3()
            .pb_1()
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::muted())
                    .child(t("WORKSPACES")),
            )
            .child(
                small_button("save-workspace", t("+ Save tabs"))
                    .debug_selector(|| "save-workspace".into())
                    .when(!has_tabs, |s| s.opacity(0.5))
                    .tooltip(tooltip(t(
                        "Save the connections open in this window as a workspace",
                    )))
                    .on_click(cx.listener(|this, _, _, cx| this.open_workspace_dialog(None, cx))),
            );

        let mut list = div()
            .id("workspace-list")
            .flex()
            .flex_col()
            .flex_none()
            .max_h(px(168.0))
            .overflow_y_scroll()
            .gap(px(1.0));
        if workspaces.is_empty() {
            list = list.child(
                div()
                    .px_4()
                    .pb_2()
                    .text_xs()
                    .text_color(theme::muted())
                    .child(t("Save the open tabs to reconnect them all in one click.")),
            );
        }
        for workspace in workspaces {
            list = list.child(self.render_workspace_row(workspace, has_tabs, cx));
        }

        div()
            .flex()
            .flex_col()
            .flex_none()
            .pb_1()
            .border_b_1()
            .border_color(theme::border())
            .child(header)
            .child(list)
            .into_any_element()
    }

    fn render_workspace_row(
        &self,
        workspace: SavedWorkspace,
        has_tabs: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = workspace.id;
        let hover_group = SharedString::from(format!("workspace-row-{id}"));
        let count = workspace.profiles.len();
        let open = workspace.clone();
        let open_button = workspace.clone();
        let update = workspace.clone();
        let rename = workspace.clone();
        let name = workspace.name.clone();

        let mut actions = div()
            .flex()
            .flex_row()
            .flex_none()
            .items_center()
            .opacity(0.0)
            .group_hover(hover_group.clone(), |s| s.opacity(1.0));
        if has_tabs {
            actions = actions.child(
                icon_button(SharedString::from(format!("workspace-update-{id}")), "⟳")
                    .tooltip(tooltip(t("Replace with the tabs of this window")))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.update_workspace_tabs(update.clone(), cx);
                    })),
            );
        }
        actions = actions
            .child(
                icon_button(SharedString::from(format!("workspace-rename-{id}")), "✎")
                    .tooltip(tooltip(t("Rename")))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.open_workspace_dialog(Some(rename.clone()), cx);
                    })),
            )
            .child(
                icon_button(SharedString::from(format!("workspace-delete-{id}")), "×")
                    .tooltip(tooltip(t("Delete the workspace (connections are kept)")))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.dialog = Some(Dialog::DeleteWorkspace {
                            id,
                            name: name.clone(),
                        });
                        cx.notify();
                    })),
            );

        div()
            .id(SharedString::from(format!("workspace-{id}")))
            .group(hover_group)
            .flex()
            .flex_row()
            .items_center()
            .gap_2()
            .mx_2()
            .pl_2()
            .pr_1()
            .py(px(4.0))
            .rounded_md()
            .cursor_pointer()
            .hover(|s| s.bg(theme::surface()))
            .tooltip(tooltip(t("Open and connect every connection of this workspace")))
            .on_click(cx.listener(move |this, _, _, cx| this.open_saved_workspace(&open, cx)))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .text_sm()
                    .text_color(theme::text())
                    .truncate()
                    .child(workspace.name.clone()),
            )
            .child(actions)
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .min_w(px(22.0))
                    .h(px(18.0))
                    .px_1()
                    .rounded_full()
                    .bg(theme::surface())
                    .text_xs()
                    .text_color(theme::muted())
                    .child(count.to_string()),
            )
            .child(
                small_button(SharedString::from(format!("workspace-open-{id}")), t("Open")).on_click(
                    cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.open_saved_workspace(&open_button, cx);
                    }),
                ),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use domain::{ConnectionOptions, ProfileDraft, SessionId, SshOptions};

    use super::*;

    fn profile(name: &str) -> ConnectionProfile {
        ProfileDraft {
            name: name.into(),
            host: "host.example.test".into(),
            port: 22,
            username: "user".into(),
            group_id: None,
            tags: vec![],
            options: ConnectionOptions::Ssh(SshOptions::default()),
        }
        .into_new_profile(time::OffsetDateTime::UNIX_EPOCH)
        .expect("valid")
    }

    #[test]
    fn opening_reuses_sessions_and_skips_deleted_connections() {
        let (a, b, c) = (profile("a"), profile("b"), profile("c"));
        let gone = ProfileId::new();
        let workspace = SavedWorkspace::new("Lab", [c.id, gone, b.id, a.id]);
        let open_b = SessionId::new();
        let plan = plan_open(
            &workspace.profiles,
            &[a.clone(), b.clone(), c.clone()],
            1,
            3,
            |id| (id == b.id).then_some(open_b),
        );
        assert_eq!(
            plan.steps,
            [
                OpenStep::Connect(c.id, c.protocol()),
                OpenStep::Show(open_b),
                OpenStep::Connect(a.id, a.protocol())
            ]
        );
        assert_eq!(plan.missing, 1);
        assert_eq!(plan.skipped, 0);
    }

    #[test]
    fn full_workspace_still_includes_later_existing_sessions() {
        let profiles: Vec<_> = (0..64).map(|i| profile(&format!("p{i}"))).collect();
        let last = profiles[63].id;
        let workspace = SavedWorkspace::new("Lab", profiles.iter().map(|p| p.id));
        let open = SessionId::new();
        for used in [1, 31, 32] {
            let plan = plan_open(&workspace.profiles, &profiles, used, 32, |id| {
                (id == last).then_some(open)
            });
            assert_eq!(plan.new_sessions, 32 - used);
            assert_eq!(plan.skipped, 63 - plan.new_sessions);
            assert_eq!(plan.steps.back(), Some(&OpenStep::Show(open)));
            assert_eq!(plan.steps.len(), plan.new_sessions + 1);
        }
    }
}
