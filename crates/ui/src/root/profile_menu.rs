//! Actions menu of a connection profile (right click on a sidebar row):
//! connect or open its session, edit, duplicate, move to a group, delete.
//!
//! Nothing here closes or disconnects a session: session actions stay in
//! the session menu, reachable from this one.

use application::SecretUpdate;
use domain::{ConnectionOptions, ConnectionProfile, ProfileId, profile::MAX_NAME_CHARS};
use gpui::{
    AnyElement, Context, FontWeight, Pixels, Point, SharedString, anchored, deferred, div, prelude::*, px,
};

use super::{Dialog, MENU_WIDTH, ProfileMenu, RootView, menu_item, menu_item_disabled, menu_separator};
use crate::i18n::{t, t_key, tf};
use crate::state::NoticeLevel;
use crate::theme;

/// Suffix added to the name of a duplicated connection.
const COPY_SUFFIX: &str = t_key(" (copy)");

/// Name of the copy of a connection named `name`, kept within the name
/// length limit.
pub(crate) fn copy_name(name: &str) -> String {
    let suffix = t(COPY_SUFFIX);
    let room = MAX_NAME_CHARS.saturating_sub(suffix.chars().count());
    let base: String = name.trim_end().chars().take(room).collect();
    format!("{}{suffix}", base.trim_end())
}

impl RootView {
    /// Opens the actions menu of `profile` at `position`.
    pub(crate) fn open_profile_menu(
        &mut self,
        profile: ProfileId,
        position: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        self.session_menu = None;
        self.keys_menu = None;
        self.profile_menu = Some(ProfileMenu {
            profile,
            position,
            show_groups: false,
        });
        cx.notify();
    }

    fn close_profile_menu(&mut self, cx: &mut Context<Self>) {
        self.profile_menu = None;
        cx.notify();
    }

    /// Creates a copy of `profile` (same group, options and tags) named
    /// "<name> (copy)". Saved secrets are keyed by profile and are not
    /// copied.
    pub(crate) fn duplicate_profile(&mut self, profile: ConnectionProfile, cx: &mut Context<Self>) {
        let mut draft = profile.to_draft();
        draft.name = copy_name(&profile.name);
        let had_secret = profile.has_saved_secret;
        let gateway_password =
            matches!(&profile.options, ConnectionOptions::Rdp(rdp) if rdp.gateway_has_own_credentials());
        self.state.update(cx, |state, cx| {
            let services = state.services.clone();
            state.run_async(
                cx,
                async move { services.save_profile(None, draft, SecretUpdate::Keep).await },
                move |state, result, cx| {
                    match result {
                        Ok(copy) => {
                            let mut text = tf("“{name}” created.", &[("name", &copy.name)]);
                            if had_secret {
                                text.push_str(t(
                                    " The saved password is not copied: it is asked at the first connection.",
                                ));
                            }
                            if gateway_password {
                                text.push_str(t(
                                    " The gateway password is not copied: enter it in the gateway settings.",
                                ));
                            }
                            state.notify_user(NoticeLevel::Info, text, cx);
                        }
                        Err(err) => state.notify_user(
                            NoticeLevel::Error,
                            tf("Could not duplicate the connection: {err}", &[("err", &err)]),
                            cx,
                        ),
                    }
                    state.reload_catalog(cx);
                },
            );
        });
    }

    /// Asks for confirmation before deleting a profile.
    pub(crate) fn confirm_delete_profile(&mut self, profile: &ConnectionProfile, cx: &mut Context<Self>) {
        let sessions = self
            .state
            .read(cx)
            .sessions
            .iter()
            .filter(|s| s.snapshot.profile_id == profile.id && !s.snapshot.status.is_terminal())
            .count();
        self.profile_menu = None;
        self.dialog = Some(Dialog::DeleteProfile {
            id: profile.id,
            name: profile.name.clone(),
            sessions,
        });
        cx.notify();
    }

    /// Deletes a profile and its saved secrets. Its open sessions keep
    /// running.
    pub(crate) fn delete_profile(&mut self, id: ProfileId, cx: &mut Context<Self>) {
        self.dialog = None;
        self.state.update(cx, |state, cx| {
            let services = state.services.clone();
            state.run_async(
                cx,
                async move { services.delete_profile(id).await },
                |state, result, cx| {
                    if let Err(err) = result {
                        state.notify_user(
                            NoticeLevel::Error,
                            tf("Could not delete the connection: {err}", &[("err", &err)]),
                            cx,
                        );
                    }
                    state.reload_catalog(cx);
                },
            );
        });
        cx.notify();
    }

    /// The connection menu, rendered like the session menu.
    pub(super) fn render_profile_menu(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let menu = self.profile_menu.as_ref()?;
        if !self.sidebar_open {
            return None;
        }
        let state = self.state.read(cx);
        let profile = state
            .catalog
            .profiles
            .iter()
            .find(|p| p.id == menu.profile)?
            .clone();
        let session = state.profile_session(profile.id).map(|s| s.snapshot.id);
        let groups = state.catalog.groups.clone();
        let current_group = profile.group_id.filter(|g| groups.iter().any(|x| x.id == *g));
        let position = menu.position;
        let show_groups = menu.show_groups;

        let mut items = div()
            .id("profile-menu")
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
            .on_mouse_down_out(cx.listener(|this, _, _, cx| this.close_profile_menu(cx)))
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
                            .child(profile.name.clone()),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme::muted())
                            .truncate()
                            .child(super::sidebar::profile_detail(&profile)),
                    ),
            );

        items = match session {
            Some(sid) => items.child(menu_item("profile-menu-open", t("Open session"), false).on_click(
                cx.listener(move |this, _, _, cx| {
                    this.profile_menu = None;
                    this.activate(sid, cx);
                }),
            )),
            None => {
                let connect = profile.clone();
                items.child(
                    menu_item("profile-menu-connect", t("Connect"), false).on_click(cx.listener(
                        move |this, _, _, cx| {
                            this.close_profile_menu(cx);
                            this.connect(connect.clone(), cx);
                        },
                    )),
                )
            }
        };
        if profile.protocol() == domain::Protocol::Ssh {
            let explore = profile.clone();
            items = items.child(
                menu_item("profile-menu-file-explorer", t("Open file explorer"), false).on_click(
                    cx.listener(move |this, _, _, cx| {
                        this.close_profile_menu(cx);
                        this.open_file_explorer(explore.clone(), cx);
                    }),
                ),
            );
        }
        if let Some(sid) = session {
            // Connecting shows the open session; this always opens another.
            let another = profile.clone();
            items = items.child(
                menu_item("profile-menu-new-session", t("Open another session"), false)
                    .debug_selector(|| "profile-menu-new-session".into())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.close_profile_menu(cx);
                        this.connect(another.clone(), cx);
                    })),
            );
            items = items.child(
                menu_item("profile-menu-session", t("Session actions…"), false).on_click(cx.listener(
                    move |this, _, _, cx| {
                        this.profile_menu = None;
                        this.open_session_menu(sid, position, cx);
                    },
                )),
            );
        }
        let edit = profile.clone();
        let duplicate = profile.clone();
        items = items
            .child(menu_separator())
            .child(
                menu_item("profile-menu-edit", t("Edit"), false).on_click(cx.listener(
                    move |this, _, _, cx| {
                        this.close_profile_menu(cx);
                        this.edit_profile(edit.clone(), cx);
                    },
                )),
            )
            .child(
                menu_item("profile-menu-duplicate", t("Duplicate"), false).on_click(cx.listener(
                    move |this, _, _, cx| {
                        this.close_profile_menu(cx);
                        this.duplicate_profile(duplicate.clone(), cx);
                    },
                )),
            )
            .child(
                menu_item(
                    "profile-menu-move",
                    if show_groups {
                        t("Move to group ▾")
                    } else {
                        t("Move to group ▸")
                    },
                    false,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    if let Some(menu) = &mut this.profile_menu {
                        menu.show_groups = !menu.show_groups;
                    }
                    cx.notify();
                })),
            );
        if show_groups {
            let mut targets: Vec<(Option<domain::GroupId>, String)> =
                groups.iter().map(|g| (Some(g.id), g.name.clone())).collect();
            targets.push((None, t("Ungrouped").to_owned()));
            let mut list = div()
                .id("profile-menu-groups")
                .flex()
                .flex_col()
                .max_h(px(220.0))
                .overflow_y_scroll()
                .pl_3();
            for (index, (group, name)) in targets.into_iter().enumerate() {
                let id = ("profile-menu-group", index);
                list = list.child(if group == current_group {
                    menu_item_disabled(id, SharedString::from(format!("✓ {name}")))
                } else {
                    let profile_id = profile.id;
                    menu_item(id, name, false).on_click(cx.listener(move |this, _, _, cx| {
                        this.close_profile_menu(cx);
                        this.move_profile(profile_id, group, cx);
                    }))
                });
            }
            items = items.child(list);
        }
        let delete = profile.clone();
        items = items.child(menu_separator()).child(
            menu_item("profile-menu-delete", t("Delete…"), true).on_click(cx.listener(
                move |this, _, _, cx| {
                    this.confirm_delete_profile(&delete, cx);
                },
            )),
        );

        Some(
            deferred(
                anchored()
                    .position(position)
                    .snap_to_window_with_margin(px(8.0))
                    .child(items),
            )
            .with_priority(1)
            .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copy_name_appends_suffix_within_limit() {
        assert_eq!(copy_name("Web server"), "Web server (copy)");
        assert_eq!(copy_name("Web server (copy)"), "Web server (copy) (copy)");
        let long = "x".repeat(MAX_NAME_CHARS);
        let copy = copy_name(&long);
        assert_eq!(copy.chars().count(), MAX_NAME_CHARS);
        assert!(copy.ends_with(COPY_SUFFIX));
        // Multi-byte characters are cut on character boundaries.
        let wide = "é".repeat(MAX_NAME_CHARS);
        assert_eq!(copy_name(&wide).chars().count(), MAX_NAME_CHARS);
    }
}
