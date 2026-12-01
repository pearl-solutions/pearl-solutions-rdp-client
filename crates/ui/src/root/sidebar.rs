//! Left sidebar: connection groups (collapsible, drag-and-drop targets),
//! profiles with the status of their open session, and background
//! sessions.

use domain::{ConnectionGroup, ConnectionProfile, GroupId, Protocol, SessionId, SessionStatus};
use gpui::{
    AnyElement, App, AppContext, Context, ElementId, FontWeight, MouseButton, MouseDownEvent, SharedString,
    Stateful, Window, div, prelude::*, px,
};

use super::{Dialog, RootView, SessionMenu, protocol_badge, section_label, status_dot};
use crate::brand;
use crate::state::NoticeLevel;
use crate::text_input::{Submitted, TextInput};
use crate::theme;
use crate::widgets::{button, small_button, tooltip};

/// Left padding of rows inside a group.
const NESTED_INDENT: f32 = 22.0;

/// A profile being dragged onto a group.
#[derive(Clone)]
pub(crate) struct DraggedProfile {
    id: domain::ProfileId,
    name: String,
    protocol: Protocol,
}

impl Render for DraggedProfile {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .flex_row()
            .items_center()
            .gap_2()
            .px_2()
            .py_1()
            .rounded_md()
            .bg(theme::surface())
            .border_1()
            .border_color(theme::accent())
            .shadow_lg()
            .text_sm()
            .text_color(theme::text())
            .child(protocol_badge(self.protocol))
            .child(self.name.clone())
    }
}

/// A square button showing one glyph.
fn icon_button(id: impl Into<ElementId>, glyph: &'static str) -> Stateful<gpui::Div> {
    div()
        .id(id.into())
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .w(px(22.0))
        .h(px(22.0))
        .rounded_sm()
        .text_sm()
        .text_color(theme::muted())
        .cursor_pointer()
        .hover(|s| s.bg(theme::surface_hover()).text_color(theme::text()))
        .child(glyph)
}

/// One sidebar section: a group, or the profiles without a group.
struct Section {
    group: Option<ConnectionGroup>,
    profiles: Vec<ConnectionProfile>,
}

impl RootView {
    pub(super) fn render_sidebar(&self, cx: &mut Context<Self>) -> AnyElement {
        let state = self.state.read(cx);
        let catalog = state.catalog.clone();
        let detached: Vec<(SessionId, String, SessionStatus)> = state
            .workspace
            .detached()
            .iter()
            .filter_map(|id| state.session(*id))
            .map(|s| (s.snapshot.id, s.label(), s.snapshot.status.clone()))
            .collect();

        let mut sections: Vec<Section> = catalog
            .groups
            .iter()
            .map(|group| Section {
                group: Some(group.clone()),
                profiles: catalog
                    .profiles
                    .iter()
                    .filter(|p| p.group_id == Some(group.id))
                    .cloned()
                    .collect(),
            })
            .collect();
        let ungrouped: Vec<ConnectionProfile> = catalog
            .profiles
            .iter()
            .filter(|p| {
                p.group_id
                    .is_none_or(|g| !catalog.groups.iter().any(|x| x.id == g))
            })
            .cloned()
            .collect();
        let has_groups = !sections.is_empty();
        if !ungrouped.is_empty() || has_groups {
            sections.push(Section {
                group: None,
                profiles: ungrouped,
            });
        }

        let mut list = div()
            .id("profile-list")
            .flex()
            .flex_col()
            .flex_1()
            .overflow_y_scroll()
            .pb_2()
            .gap(px(1.0));

        if catalog.profiles.is_empty() && !has_groups {
            list = list.child(
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap_1()
                    .px_4()
                    .py_6()
                    .text_center()
                    .child(
                        div()
                            .text_sm()
                            .text_color(theme::text())
                            .child("No connection yet"),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme::muted())
                            .child("Create one with “+ SSH” or “+ RDP”."),
                    ),
            );
        }
        for (index, section) in sections.into_iter().enumerate() {
            if has_groups {
                list = list.child(self.render_group(index, section, cx));
            } else {
                for profile in section.profiles {
                    list = list.child(self.render_profile_row(&profile, 0.0, cx));
                }
            }
        }

        let mut background = div().flex().flex_col().flex_none().pb_2();
        if !detached.is_empty() {
            background = background
                .border_t_1()
                .border_color(theme::border())
                .child(section_label("BACKGROUND SESSIONS"));
            for (id, label, status) in detached {
                background = background.child(
                    div()
                        .id(SharedString::from(format!("bg-{id}")))
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap_2()
                        .mx_2()
                        .px_2()
                        .py(px(6.0))
                        .rounded_md()
                        .cursor_pointer()
                        .hover(|s| s.bg(theme::surface()))
                        .on_click(cx.listener(move |this, _, _, cx| this.activate(id, cx)))
                        .on_mouse_down(
                            MouseButton::Right,
                            cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                                this.open_session_menu(id, event.position, cx);
                            }),
                        )
                        .child(status_dot(&status))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.0))
                                .text_sm()
                                .text_color(theme::text())
                                .truncate()
                                .child(label),
                        ),
                );
            }
        }

        div()
            .flex()
            .flex_col()
            .flex_none()
            .w(px(272.0))
            .h_full()
            .bg(theme::panel())
            .border_r_1()
            .border_color(theme::border())
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_center()
                    .gap_2()
                    .h(px(52.0))
                    .flex_none()
                    .border_b_1()
                    .border_color(theme::border())
                    .child(brand::logo(28.0))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme::text())
                                    .child(brand::PRODUCT),
                            )
                            .child(div().text_xs().text_color(theme::muted()).child(brand::COMPANY)),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .p_3()
                    .flex_none()
                    .border_b_1()
                    .border_color(theme::border())
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap_2()
                            .child(button("new-ssh", "+ SSH", true).flex_1().on_click(cx.listener(
                                |this, _, _, cx| {
                                    this.new_profile(Protocol::Ssh, None, cx);
                                },
                            )))
                            .child(button("new-rdp", "+ RDP", true).flex_1().on_click(cx.listener(
                                |this, _, _, cx| {
                                    this.new_profile(Protocol::Rdp, None, cx);
                                },
                            ))),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap_1()
                            .child(small_button("import", "Import").flex_1().on_click(cx.listener(
                                |this, _, _, cx| {
                                    this.open_transfer(false, cx);
                                },
                            )))
                            .child(small_button("export", "Export").flex_1().on_click(cx.listener(
                                |this, _, _, cx| {
                                    this.open_transfer(true, cx);
                                },
                            )))
                            .child(small_button("known-hosts", "Trusted hosts").flex_1().on_click(
                                cx.listener(|this, _, _, cx| {
                                    this.open_known_hosts(cx);
                                }),
                            )),
                    ),
            )
            .child(
                div()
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
                            .child("CONNECTIONS"),
                    )
                    .child(
                        small_button("new-group", "+ Group")
                            .on_click(cx.listener(|this, _, _, cx| this.open_group_dialog(None, cx))),
                    ),
            )
            .child(list)
            .child(background)
            .into_any_element()
    }

    fn render_group(&self, index: usize, section: Section, cx: &mut Context<Self>) -> AnyElement {
        let group_id = section.group.as_ref().map(|g| g.id);
        let name = section
            .group
            .as_ref()
            .map_or_else(|| "Ungrouped".to_owned(), |g| g.name.clone());
        let count = section.profiles.len();
        let collapsed = self.state.read(cx).is_group_collapsed(group_id);
        let hover_group = SharedString::from(format!("group-header-{index}"));

        let mut actions = div()
            .flex()
            .flex_row()
            .flex_none()
            .items_center()
            .opacity(0.0)
            .group_hover(hover_group.clone(), |s| s.opacity(1.0));
        if let Some(group) = section.group.clone() {
            let rename = group.clone();
            actions = actions
                .child(
                    icon_button(("group-add", index), "+")
                        .tooltip(tooltip("New connection in this group"))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.new_profile(Protocol::Ssh, Some(group.id), cx);
                        })),
                )
                .child(
                    icon_button(("group-rename", index), "✎")
                        .tooltip(tooltip("Rename"))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.open_group_dialog(Some(rename.clone()), cx);
                        })),
                )
                .child(
                    icon_button(("group-delete", index), "×")
                        .tooltip(tooltip("Delete the group (connections are kept)"))
                        .on_click(cx.listener({
                            let name = name.clone();
                            move |this, _, _, cx| {
                                cx.stop_propagation();
                                if let Some(id) = group_id {
                                    this.dialog = Some(Dialog::DeleteGroup {
                                        id,
                                        name: name.clone(),
                                        count,
                                    });
                                    cx.notify();
                                }
                            }
                        })),
                );
        }

        let header = div()
            .id(("group-header", index))
            .group(hover_group)
            .flex()
            .flex_row()
            .items_center()
            .gap_1()
            .mx_2()
            .mt_1()
            .pl_1()
            .pr_1()
            .h(px(30.0))
            .rounded_md()
            .border_1()
            .border_color(theme::panel())
            .cursor_pointer()
            .hover(|s| s.bg(theme::surface()))
            .drag_over::<DraggedProfile>(|s, _, _, _| {
                s.bg(theme::accent_soft()).border_color(theme::accent())
            })
            .on_drop(cx.listener(move |this, dragged: &DraggedProfile, _, cx| {
                this.move_profile(dragged.id, group_id, cx);
            }))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.state.update(cx, |s, cx| s.toggle_group(group_id, cx));
            }))
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .w(px(18.0))
                    .text_xs()
                    .text_color(theme::muted())
                    .child(if collapsed { "▶" } else { "▼" }),
            )
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.0))
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(if group_id.is_some() {
                        theme::text()
                    } else {
                        theme::muted()
                    })
                    .truncate()
                    .child(name),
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
            );

        let mut column = div().flex().flex_col().child(header);
        if !collapsed {
            let mut body = div()
                .id(("group-body", index))
                .flex()
                .flex_col()
                .gap(px(1.0))
                .mx_2()
                .rounded_md()
                .border_1()
                .border_color(theme::panel())
                .drag_over::<DraggedProfile>(|s, _, _, _| {
                    s.bg(theme::accent_soft()).border_color(theme::accent())
                })
                .on_drop(cx.listener(move |this, dragged: &DraggedProfile, _, cx| {
                    this.move_profile(dragged.id, group_id, cx);
                }));
            if section.profiles.is_empty() {
                body = body.child(
                    div()
                        .py_2()
                        .pl(px(NESTED_INDENT + 4.0))
                        .text_xs()
                        .text_color(theme::muted())
                        .child("Drag connections here"),
                );
            }
            for profile in &section.profiles {
                body = body.child(self.render_profile_row(profile, NESTED_INDENT - 8.0, cx));
            }
            column = column.child(body);
        }
        column.into_any_element()
    }

    fn render_profile_row(
        &self,
        profile: &ConnectionProfile,
        indent: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let state = self.state.read(cx);
        let session = state
            .profile_session(profile.id)
            .map(|s| (s.snapshot.id, s.snapshot.status.clone()));
        let shown_here = session.as_ref().is_some_and(|(sid, _)| {
            state.workspace.window(self.window_id).and_then(|w| w.active) == Some(*sid)
                && self.editor.is_none()
        });
        let id = profile.id;
        let hover_group = SharedString::from(format!("profile-row-{id}"));
        let edit_profile = profile.clone();
        let click_profile = profile.clone();
        let connect_profile = profile.clone();
        let dragged = DraggedProfile {
            id,
            name: profile.name.clone(),
            protocol: profile.protocol(),
        };

        let action = match &session {
            Some((sid, _)) => {
                let sid = *sid;
                small_button(SharedString::from(format!("open-{id}")), "Open").on_click(cx.listener(
                    move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.activate(sid, cx);
                    },
                ))
            }
            None => small_button(SharedString::from(format!("connect-{id}")), "Connect").on_click(
                cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    this.connect(connect_profile.clone(), cx);
                }),
            ),
        };

        div()
            .id(SharedString::from(format!("profile-{id}")))
            .group(hover_group.clone())
            .flex()
            .flex_row()
            .items_center()
            .gap_2()
            .mx_2()
            .pl(px(8.0 + indent))
            .pr_1()
            .py(px(5.0))
            .rounded_md()
            .when(shown_here, |s| s.bg(theme::surface()))
            .hover(|s| s.bg(theme::surface()))
            .cursor_pointer()
            .on_drag(dragged, |dragged: &DraggedProfile, _, _, cx: &mut App| {
                cx.new(|_| dragged.clone())
            })
            .on_click(cx.listener(move |this, _, _, cx| {
                // An open session is shown; otherwise the profile is edited.
                let session = this.state.read(cx).profile_session(id).map(|s| s.snapshot.id);
                match session {
                    Some(sid) => this.activate(sid, cx),
                    None => this.edit_profile(click_profile.clone(), cx),
                }
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                    if let Some(sid) = this.state.read(cx).profile_session(id).map(|s| s.snapshot.id) {
                        this.open_session_menu(sid, event.position, cx);
                    }
                }),
            )
            .child(protocol_badge(profile.protocol()))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w(px(0.0))
                    .overflow_hidden()
                    .child(
                        div()
                            .text_sm()
                            .text_color(theme::text())
                            .truncate()
                            .child(profile.name.clone()),
                    )
                    .child(match &session {
                        Some((_, status)) => div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_1()
                            .text_xs()
                            .text_color(theme::status_color(status))
                            .child(status_dot(status))
                            .child(div().truncate().child(status.to_string())),
                        None => div()
                            .text_xs()
                            .text_color(theme::muted())
                            .truncate()
                            .child(profile.host.clone()),
                    }),
            )
            .child(
                div()
                    .flex_none()
                    .opacity(0.0)
                    .group_hover(hover_group, |s| s.opacity(1.0))
                    .child(
                        icon_button(SharedString::from(format!("edit-{id}")), "✎")
                            .tooltip(tooltip("Edit"))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.edit_profile(edit_profile.clone(), cx);
                            })),
                    ),
            )
            .child(action)
            .into_any_element()
    }

    /// Moves a profile to a group (`None` = ungrouped) and expands it.
    pub(crate) fn move_profile(
        &mut self,
        profile: domain::ProfileId,
        group: Option<GroupId>,
        cx: &mut Context<Self>,
    ) {
        self.state.update(cx, |state, cx| {
            state.collapsed_groups.remove(&group);
            let services = state.services.clone();
            state.run_async(
                cx,
                async move { services.move_profile_to_group(profile, group).await },
                |state, result, cx| {
                    if let Err(err) = result {
                        state.notify_user(
                            NoticeLevel::Error,
                            format!("Could not move the connection: {err}"),
                            cx,
                        );
                    }
                    state.reload_catalog(cx);
                },
            );
        });
    }

    /// Opens the dialog that creates (`None`) or renames a group.
    pub(crate) fn open_group_dialog(&mut self, group: Option<ConnectionGroup>, cx: &mut Context<Self>) {
        let text = group.as_ref().map(|g| g.name.clone()).unwrap_or_default();
        let name = cx.new(|cx| TextInput::new(cx, "Group name").with_text(text));
        let submit = cx.subscribe(&name, |this: &mut Self, _, _: &Submitted, cx| {
            this.submit_group_dialog(cx);
        });
        self.dialog = Some(Dialog::GroupName {
            group: group.map(|g| g.id),
            name,
            error: None,
            _submit: submit,
        });
        cx.notify();
    }

    /// Validates and saves the group dialog.
    pub(crate) fn submit_group_dialog(&mut self, cx: &mut Context<Self>) {
        let Some(Dialog::GroupName {
            group, name, error, ..
        }) = &mut self.dialog
        else {
            return;
        };
        let text = name.read(cx).text().trim().to_owned();
        let existing = &self.state.read(cx).catalog.groups;
        let duplicate = existing
            .iter()
            .any(|g| Some(g.id) != *group && g.name.eq_ignore_ascii_case(&text));
        let candidate = ConnectionGroup {
            id: group.unwrap_or_else(GroupId::new),
            name: text,
        };
        if let Err(err) = candidate.validate() {
            *error = Some(err.to_string());
            cx.notify();
            return;
        }
        if duplicate {
            *error = Some("A group with this name already exists.".to_owned());
            cx.notify();
            return;
        }
        let created = group.is_none();
        self.dialog = None;
        self.state.update(cx, |state, cx| {
            let services = state.services.clone();
            state.run_async(
                cx,
                async move { services.save_group(candidate).await },
                move |state, result, cx| {
                    if let Err(err) = result {
                        let action = if created { "create" } else { "rename" };
                        state.notify_user(
                            NoticeLevel::Error,
                            format!("Could not {action} the group: {err}"),
                            cx,
                        );
                    }
                    state.reload_catalog(cx);
                },
            );
        });
        cx.notify();
    }

    /// Deletes a group; its connections become ungrouped.
    pub(crate) fn delete_group(&mut self, id: GroupId, cx: &mut Context<Self>) {
        self.dialog = None;
        self.state.update(cx, |state, cx| {
            state.collapsed_groups.remove(&Some(id));
            let services = state.services.clone();
            state.run_async(
                cx,
                async move { services.delete_group(id).await },
                |state, result, cx| {
                    if let Err(err) = result {
                        state.notify_user(
                            NoticeLevel::Error,
                            format!("Could not delete the group: {err}"),
                            cx,
                        );
                    }
                    state.reload_catalog(cx);
                },
            );
        });
        cx.notify();
    }

    pub(crate) fn open_session_menu(
        &mut self,
        session: SessionId,
        position: gpui::Point<gpui::Pixels>,
        cx: &mut Context<Self>,
    ) {
        self.session_menu = Some(SessionMenu { session, position });
        cx.notify();
    }
}
