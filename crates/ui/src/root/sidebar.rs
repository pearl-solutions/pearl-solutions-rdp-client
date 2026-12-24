//! Left sidebar: connection search (also a keyboard launcher), recent
//! connections, connection groups (collapsible, drag-and-drop targets),
//! profiles with the status of their open session, and background sessions.

use application::Catalog;
use domain::{ConnectionGroup, ConnectionOptions, ConnectionProfile, GroupId, Protocol, SessionId};
use gpui::{
    AnyElement, App, AppContext, Context, ElementId, FontWeight, MouseButton, MouseDownEvent, SharedString,
    Stateful, Window, div, prelude::*, px,
};

use super::shortcuts::{ClearSearch, SEARCH_CONTEXT, SelectNext, SelectPrevious, cycle_index};
use super::tabs::bell_badge;
use super::{Dialog, RootView, SessionMenu, protocol_badge, section_label, status_dot};
use crate::brand;
use crate::i18n::{status_display, t, t_key, tf};
use crate::state::NoticeLevel;
use crate::text_input::{Submitted, TextInput};
use crate::theme;
use crate::widgets::{button, small_button, tooltip};

/// Protocol preselected in the new connection form (SSH is one click away).
const DEFAULT_PROTOCOL: Protocol = Protocol::Rdp;

/// Left padding of rows inside a group.
const NESTED_INDENT: f32 = 22.0;

/// Number of recent connections shown above the list.
const RECENT_COUNT: usize = 5;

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
pub(super) fn icon_button(id: impl Into<ElementId>, glyph: &'static str) -> Stateful<gpui::Div> {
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

/// Second line of a connection row: its host, or the shell of a local
/// terminal.
pub(super) fn profile_detail(profile: &ConnectionProfile) -> String {
    match &profile.options {
        ConnectionOptions::Local(local) => local.shell.label(),
        _ => profile.host.clone(),
    }
}

/// One sidebar section: a group, or the profiles without a group.
struct Section {
    group: Option<ConnectionGroup>,
    /// Rows listed here; favorites are listed once, under FAVORITES.
    profiles: Vec<ConnectionProfile>,
    /// Favorites of the section: counted and connected with the group.
    pinned: Vec<ConnectionProfile>,
}

/// Normalized search query: trimmed and lowercased; `None` when empty.
pub(crate) fn normalize_query(text: &str) -> Option<String> {
    let query = text.trim();
    (!query.is_empty()).then(|| query.to_lowercase())
}

/// Whether `profile` matches a normalized query: case-insensitive
/// substring of its name, host or one of its tags.
pub(crate) fn profile_matches(profile: &ConnectionProfile, query: &str) -> bool {
    text_matches(&profile.name, &profile.host, &profile.tags, query)
}

fn text_matches(name: &str, host: &str, tags: &[String], query: &str) -> bool {
    let contains = |text: &str| text.to_lowercase().contains(query);
    contains(name) || contains(host) || tags.iter().any(|tag| contains(tag))
}

fn is_favorite(catalog: &Catalog, profile: &ConnectionProfile) -> bool {
    catalog.details.get(&profile.id).is_some_and(|d| d.favorite)
}

/// Sections of the connection list for a normalized `query`, and whether
/// any group exists. While searching, only profiles that match are kept
/// and sections without a match are left out.
fn sidebar_sections(catalog: &Catalog, query: Option<&str>) -> (Vec<Section>, bool) {
    let shown = |p: &&ConnectionProfile| query.is_none_or(|q| profile_matches(p, q));
    let mut sections: Vec<Section> = catalog
        .groups
        .iter()
        .map(|group| {
            let (pinned, profiles) = catalog
                .profiles
                .iter()
                .filter(|p| p.group_id == Some(group.id))
                .filter(shown)
                .cloned()
                .partition(|p| is_favorite(catalog, p));
            Section {
                group: Some(group.clone()),
                profiles,
                pinned,
            }
        })
        .collect();
    let (pinned, ungrouped): (Vec<ConnectionProfile>, Vec<ConnectionProfile>) = catalog
        .profiles
        .iter()
        .filter(|p| {
            p.group_id
                .is_none_or(|g| !catalog.groups.iter().any(|x| x.id == g))
        })
        .filter(shown)
        .cloned()
        .partition(|p| is_favorite(catalog, p));
    let has_groups = !sections.is_empty();
    // An empty "Ungrouped" section is hidden; the profile menu still moves
    // a connection out of its group.
    if !ungrouped.is_empty() {
        sections.push(Section {
            group: None,
            profiles: ungrouped,
            pinned,
        });
    }
    if query.is_some() {
        sections.retain(|s| !s.profiles.is_empty());
    }
    (sections, has_groups)
}

/// Favorites, listed here only (not in their group), so they stay
/// visible even when the group is collapsed.
fn favorite_profiles(catalog: &Catalog, query: Option<&str>) -> Vec<ConnectionProfile> {
    catalog
        .profiles
        .iter()
        .filter(|p| is_favorite(catalog, p))
        .filter(|p| query.is_none_or(|q| profile_matches(p, q)))
        .cloned()
        .collect()
}

/// The connections used last, newest first. None while searching, nor
/// when the whole list is not longer than this one (it would repeat it).
fn recent_profiles(catalog: &Catalog, query: Option<&str>) -> Vec<ConnectionProfile> {
    if query.is_some() || catalog.profiles.len() <= RECENT_COUNT {
        return Vec::new();
    }
    let mut recent: Vec<&ConnectionProfile> = catalog
        .profiles
        .iter()
        .filter(|p| p.last_connected_at.is_some() && !is_favorite(catalog, p))
        .collect();
    recent.sort_by_key(|p| std::cmp::Reverse(p.last_connected_at));
    recent.into_iter().take(RECENT_COUNT).cloned().collect()
}

/// What the connection list shows for one section (used by tests).
#[cfg(test)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct VisibleSection {
    /// Group (`None` = ungrouped profiles).
    pub(crate) group: Option<GroupId>,
    /// Its profiles are listed.
    pub(crate) expanded: bool,
    /// Profiles of the section, in display order.
    pub(crate) profiles: Vec<domain::ProfileId>,
}

impl RootView {
    /// The sections the connection list currently shows.
    #[cfg(test)]
    pub(crate) fn visible_sections(&self, cx: &App) -> Vec<VisibleSection> {
        let query = self.search_query(cx);
        let state = self.state.read(cx);
        let (sections, _) = sidebar_sections(&state.catalog, query.as_deref());
        sections
            .into_iter()
            .map(|s| {
                let group = s.group.as_ref().map(|g| g.id);
                VisibleSection {
                    group,
                    expanded: query.is_some() || !state.is_group_collapsed(group),
                    profiles: s.profiles.iter().map(|p| p.id).collect(),
                }
            })
            .collect()
    }

    /// The active connection search, normalized.
    pub(crate) fn search_query(&self, cx: &App) -> Option<String> {
        normalize_query(self.search.read(cx).text())
    }

    /// Clears the connection search.
    pub(crate) fn clear_search(&mut self, cx: &mut Context<Self>) {
        self.launcher = None;
        self.search.update(cx, |input, cx| input.clear(cx));
        cx.notify();
    }

    /// Connections the arrow keys move through, in display order: the
    /// favorites, recent connections, then the expanded sections.
    pub(crate) fn launcher_profiles(&self, cx: &App) -> Vec<ConnectionProfile> {
        let query = self.search_query(cx);
        let state = self.state.read(cx);
        let (sections, has_groups) = sidebar_sections(&state.catalog, query.as_deref());
        let mut profiles = favorite_profiles(&state.catalog, query.as_deref());
        profiles.extend(recent_profiles(&state.catalog, query.as_deref()));
        for section in sections {
            let group = section.group.as_ref().map(|g| g.id);
            if !has_groups || query.is_some() || !state.is_group_collapsed(group) {
                profiles.extend(section.profiles);
            }
        }
        profiles
    }

    /// Position of the connection picked with the arrow keys, if the
    /// search text has not changed since. The pick follows its connection
    /// when the list changes under it (a recent one moved up, a group
    /// collapsed), and is dropped when the connection is no longer listed.
    pub(crate) fn launcher_index(&self, cx: &App) -> Option<usize> {
        let (text, index, id) = self.launcher.as_ref()?;
        if text != self.search.read(cx).text() {
            return None;
        }
        let profiles = self.launcher_profiles(cx);
        if profiles.get(*index).is_some_and(|p| p.id == *id) {
            Some(*index)
        } else {
            profiles.iter().position(|p| p.id == *id)
        }
    }

    fn move_launcher(&mut self, forward: bool, cx: &mut Context<Self>) {
        if self.overlay_open(cx) {
            return;
        }
        let profiles = self.launcher_profiles(cx);
        let current = self.launcher_index(cx);
        let text = self.search.read(cx).text().to_owned();
        self.launcher = cycle_index(current, profiles.len(), forward)
            .and_then(|index| profiles.get(index).map(|p| (text, index, p.id)));
        cx.notify();
    }

    /// Enter in the search field: opens the connection picked with the
    /// arrow keys, or else the first match. Nothing while a dialog, the
    /// connection form or a trust prompt is open (the field can keep the
    /// focus behind a dialog that opened by itself).
    pub(crate) fn launch_selected(&mut self, cx: &mut Context<Self>) {
        if self.overlay_open(cx) {
            return;
        }
        let index = self
            .launcher_index(cx)
            .or_else(|| self.search_query(cx).map(|_| 0));
        let Some(profile) = index.and_then(|i| self.launcher_profiles(cx).into_iter().nth(i)) else {
            return;
        };
        self.clear_search(cx);
        self.open_profile(profile, cx);
    }

    /// Shows the open session of `profile`, or connects it.
    pub(crate) fn open_profile(&mut self, profile: ConnectionProfile, cx: &mut Context<Self>) {
        let session = self
            .state
            .read(cx)
            .profile_session(profile.id)
            .map(|s| s.snapshot.id);
        match session {
            Some(sid) => self.activate(sid, cx),
            None => self.connect(profile, cx),
        }
    }

    fn render_search(&self, query_active: bool, cx: &mut Context<Self>) -> AnyElement {
        div()
            .key_context(SEARCH_CONTEXT)
            .on_action(cx.listener(|this, _: &ClearSearch, _, cx| {
                // A dialog in front of the search field closes first.
                if !this.cancel_dialog(cx) {
                    this.clear_search(cx);
                }
            }))
            .on_action(cx.listener(|this, _: &SelectNext, _, cx| this.move_launcher(true, cx)))
            .on_action(cx.listener(|this, _: &SelectPrevious, _, cx| this.move_launcher(false, cx)))
            .flex()
            .flex_row()
            .flex_none()
            .items_center()
            .gap_1()
            .px_3()
            .pt_3()
            .child(div().flex_1().min_w(px(0.0)).child(self.search.clone()))
            .when(query_active, |row| {
                row.child(
                    icon_button("search-clear", "×")
                        .tooltip(tooltip(t("Clear the search (Esc)")))
                        .on_click(cx.listener(|this, _, _, cx| this.clear_search(cx))),
                )
            })
            .into_any_element()
    }

    pub(super) fn render_sidebar(&self, cx: &mut Context<Self>) -> AnyElement {
        let query = self.search_query(cx);
        let state = self.state.read(cx);
        let version = state.build.version;
        let has_profiles = !state.catalog.profiles.is_empty();
        let (sections, has_groups) = sidebar_sections(&state.catalog, query.as_deref());
        let favorites = favorite_profiles(&state.catalog, query.as_deref());
        let recent = recent_profiles(&state.catalog, query.as_deref());
        let selected = self.launcher_index(cx);
        let no_match = query.is_some() && sections.is_empty() && favorites.is_empty();
        let detached: Vec<_> = state
            .workspace
            .detached()
            .iter()
            .filter_map(|id| state.session(*id))
            .map(|s| {
                (
                    s.snapshot.id,
                    s.label(),
                    s.snapshot.status.clone(),
                    s.bell_pending,
                )
            })
            .collect();

        let mut list = div()
            .id("profile-list")
            .flex()
            .flex_col()
            .flex_1()
            .overflow_y_scroll()
            .pb_2()
            .gap(px(1.0));

        if let Some(query) = query.as_ref().filter(|_| no_match) {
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
                            .child(t("No matching connection")),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme::muted())
                            .truncate()
                            .child(tf("Nothing matches “{query}”.", &[("query", &query)])),
                    ),
            );
        } else if !has_profiles && !has_groups {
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
                            .child(t("No connection yet")),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme::muted())
                            .child(t("Create one with “+ New connection”.")),
                    ),
            );
        }
        let searching = query.is_some();
        // Position of the next row in the launcher order.
        let mut position = 0;
        for (label, prefix, id, profiles) in [
            (t("FAVORITES"), "favorite", "favorite-connections", favorites),
            (t("RECENT"), "recent", "recent-connections", recent),
        ] {
            if profiles.is_empty() {
                continue;
            }
            let mut rows = div()
                .id(id)
                .flex()
                .flex_col()
                .gap(px(1.0))
                .pb_1()
                .child(section_label(label));
            for profile in &profiles {
                let row = self.render_profile_row(profile, 0.0, prefix, selected == Some(position), cx);
                rows = rows.child(row);
                position += 1;
            }
            list = list.child(rows);
        }
        for (index, section) in sections.into_iter().enumerate() {
            if has_groups {
                let group = section.group.as_ref().map(|g| g.id);
                let rows = section.profiles.len();
                let expanded = searching || !self.state.read(cx).is_group_collapsed(group);
                let selected_here = selected.and_then(|s| s.checked_sub(position));
                list = list.child(self.render_group(index, section, searching, selected_here, cx));
                if expanded {
                    position += rows;
                }
            } else {
                for profile in section.profiles {
                    let row =
                        self.render_profile_row(&profile, 0.0, "profile", selected == Some(position), cx);
                    list = list.child(row);
                    position += 1;
                }
            }
        }

        let mut background = div().flex().flex_col().flex_none().pb_2();
        if !detached.is_empty() {
            background = background
                .border_t_1()
                .border_color(theme::border())
                .child(section_label(t("BACKGROUND SESSIONS")));
            for (id, label, status, bell_pending) in detached {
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
                        .when(bell_pending, |row| row.child(bell_badge("background-bell")))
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
                    .gap_2()
                    .px_3()
                    .h(px(52.0))
                    .flex_none()
                    .border_b_1()
                    .border_color(theme::border())
                    .child(brand::logo(28.0))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w(px(0.0))
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme::text())
                                    .child(brand::PRODUCT_SHORT),
                            )
                            .child(div().text_xs().text_color(theme::muted()).truncate().child(
                                if version.is_empty() {
                                    brand::COMPANY.to_owned()
                                } else {
                                    format!("{} · {version}", brand::COMPANY)
                                },
                            )),
                    )
                    .child(
                        small_button("about", t("About"))
                            .debug_selector(|| "about-button".into())
                            .on_click(cx.listener(|this, _, _, cx| this.open_about(cx))),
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
                        button("new-connection", t("+ New connection"), true)
                            .w_full()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.new_profile(DEFAULT_PROTOCOL, None, cx);
                            })),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap_1()
                            .child(
                                small_button("dashboard", t("Dashboard"))
                                    .flex_1()
                                    .debug_selector(|| "dashboard-button".into())
                                    .on_click(cx.listener(|this, _, _, cx| this.open_dashboard(cx))),
                            )
                            .child(small_button("known-hosts", t("Trusted hosts")).flex_1().on_click(
                                cx.listener(|this, _, _, cx| {
                                    this.open_known_hosts(cx);
                                }),
                            )),
                    ),
            )
            .child(self.render_workspaces(cx))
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
                            .child(t("CONNECTIONS")),
                    )
                    .when(has_profiles && !no_match, |row| {
                        row.child(
                            small_button("batch-select", t("Edit…"))
                                .tooltip(tooltip(t("Edit multiple connections in the current results")))
                                .debug_selector(|| "batch-select".into())
                                .on_click(cx.listener(|this, _, _, cx| this.open_batch_selection(cx))),
                        )
                    })
                    .child(
                        small_button("new-group", t("+ Group"))
                            .debug_selector(|| "new-group".into())
                            .on_click(cx.listener(|this, _, _, cx| this.open_group_dialog(None, cx))),
                    ),
            )
            .child(self.render_search(searching, cx))
            .child(list)
            .child(background)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_none()
                    .gap_1()
                    .p_2()
                    .border_t_1()
                    .border_color(theme::border())
                    .child(
                        small_button("export", t("Export…"))
                            .flex_1()
                            .px_1()
                            .tooltip(tooltip(t("Export the connections to an encrypted archive")))
                            .debug_selector(|| "export-button".into())
                            .on_click(cx.listener(|this, _, _, cx| this.open_transfer(true, cx))),
                    )
                    .child(
                        small_button("bulk-import", t("RDP / CSV"))
                            .flex_1()
                            .px_1()
                            .tooltip(tooltip(t("Preview and import .rdp or CSV files")))
                            .debug_selector(|| "bulk-import-button".into())
                            .on_click(cx.listener(|this, _, _, cx| this.open_bulk_import(cx))),
                    )
                    .child(
                        small_button("import", t("Import…"))
                            .flex_1()
                            .px_1()
                            .tooltip(tooltip(t("Import connections from an archive")))
                            .debug_selector(|| "import-button".into())
                            .on_click(cx.listener(|this, _, _, cx| this.open_transfer(false, cx))),
                    ),
            )
            .into_any_element()
    }

    /// Renders a group. While `searching`, it only holds matching profiles
    /// and is shown expanded without changing its saved collapsed state.
    /// `selected`: position in the group of the row picked with the keys.
    fn render_group(
        &self,
        index: usize,
        section: Section,
        searching: bool,
        selected: Option<usize>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let group_id = section.group.as_ref().map(|g| g.id);
        let name = section
            .group
            .as_ref()
            .map_or_else(|| t("Ungrouped").to_owned(), |g| g.name.clone());
        let count = section.profiles.len() + section.pinned.len();
        let servers: Vec<_> = section
            .profiles
            .iter()
            .chain(&section.pinned)
            .filter(|p| p.protocol() != Protocol::Local)
            .map(|p| p.id)
            .collect();
        let collapsed = !searching && self.state.read(cx).is_group_collapsed(group_id);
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
                        .tooltip(tooltip(t("New connection in this group")))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.new_profile(DEFAULT_PROTOCOL, Some(group.id), cx);
                        })),
                )
                .child(
                    icon_button(("group-rename", index), "✎")
                        .tooltip(tooltip(t("Rename")))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.open_group_dialog(Some(rename.clone()), cx);
                        })),
                )
                .child(
                    icon_button(("group-delete", index), "×")
                        .tooltip(tooltip(t("Delete the group (connections are kept)")))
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
                // Groups are always expanded while searching.
                if this.search_query(cx).is_none() {
                    this.state.update(cx, |s, cx| s.toggle_group(group_id, cx));
                }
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
                    .when(!searching, |s| s.child(if collapsed { "▶" } else { "▼" })),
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
                    .child(name.clone()),
            )
            .child(actions)
            .when(!servers.is_empty(), |header| {
                header.child(
                    icon_button(("group-connect", index), "↗")
                        .debug_selector(move || format!("group-connect-{index}"))
                        .tooltip(tooltip(t("Choose servers to connect in this group")))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.open_group_connections(name.clone(), servers.clone(), cx);
                        })),
                )
            })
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
            if section.profiles.is_empty() && section.pinned.is_empty() {
                body = body.child(
                    div()
                        .py_2()
                        .pl(px(NESTED_INDENT + 4.0))
                        .text_xs()
                        .text_color(theme::muted())
                        .child(t("Drag connections here")),
                );
            }
            for (position, profile) in section.profiles.iter().enumerate() {
                let row = self.render_profile_row(
                    profile,
                    NESTED_INDENT - 8.0,
                    "profile",
                    selected == Some(position),
                    cx,
                );
                body = body.child(row);
            }
            column = column.child(body);
        }
        column.into_any_element()
    }

    /// A connection row. Each section uses a distinct ID prefix.
    /// `selected`: picked with the arrow keys of the search field.
    fn render_profile_row(
        &self,
        profile: &ConnectionProfile,
        indent: f32,
        prefix: &'static str,
        selected: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let state = self.state.read(cx);
        let session = state.profile_session(profile.id);
        let shown_here = session.is_some_and(|s| state.active_session(self.window_id) == Some(s.snapshot.id));
        let id = profile.id;
        let details = state.catalog.details.get(&id);
        let hover_group = SharedString::from(format!("{prefix}-row-{id}"));
        let edit_profile = profile.clone();
        let click_profile = profile.clone();
        let dragged = DraggedProfile {
            id,
            name: profile.name.clone(),
            protocol: profile.protocol(),
        };

        div()
            .id(SharedString::from(format!("{prefix}-{id}")))
            .debug_selector(move || format!("{prefix}-{id}"))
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
            .when(selected, |s| s.bg(theme::accent_soft()))
            .hover(|s| s.bg(theme::surface()))
            .cursor_pointer()
            .on_drag(dragged, |dragged: &DraggedProfile, _, _, cx: &mut App| {
                cx.new(|_| dragged.clone())
            })
            .on_click(cx.listener(move |this, _, _, cx| this.open_profile(click_profile.clone(), cx)))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                    this.open_profile_menu(id, event.position, cx);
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
                            .text_color(
                                details
                                    .and_then(|d| d.color)
                                    .map(theme::profile_color)
                                    .unwrap_or_else(|| theme::text().into()),
                            )
                            .truncate()
                            .child(if details.is_some_and(|d| d.favorite) {
                                format!("★ {}", profile.name)
                            } else {
                                profile.name.clone()
                            }),
                    )
                    .child(match session {
                        Some(info) => div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap_1()
                            .text_xs()
                            .text_color(theme::status_color(&info.snapshot.status))
                            .child(status_dot(&info.snapshot.status))
                            .when(info.bell_pending, |row| row.child(bell_badge("profile-bell")))
                            .child(div().truncate().child(status_display(&info.snapshot.status))),
                        None => div()
                            .text_xs()
                            .text_color(theme::muted())
                            .truncate()
                            .child(profile_detail(profile)),
                    })
                    .when(!profile.tags.is_empty(), |row| {
                        row.child(
                            div()
                                .debug_selector(move || format!("{prefix}-tags"))
                                .text_xs()
                                .text_color(theme::muted())
                                .truncate()
                                .child(format!("#{}", profile.tags.join("  #"))),
                        )
                    }),
            )
            .child(
                div()
                    .flex_none()
                    .opacity(0.0)
                    .group_hover(hover_group, |s| s.opacity(1.0))
                    .child(
                        icon_button(SharedString::from(format!("{prefix}-edit-{id}")), "✎")
                            .tooltip(tooltip(t("Edit")))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.edit_profile(edit_profile.clone(), cx);
                            })),
                    ),
            )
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
            state.expand_group(group, cx);
            let services = state.services.clone();
            state.run_async(
                cx,
                async move { services.move_profile_to_group(profile, group).await },
                |state, result, cx| {
                    if let Err(err) = result {
                        state.notify_user(
                            NoticeLevel::Error,
                            tf("Could not move the connection: {err}", &[("err", &err)]),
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
        let name = cx.new(|cx| TextInput::new(cx, t_key("Group name")).with_text(text));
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
            *error = Some(t("A group with this name already exists.").to_owned());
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
                        let text = if created {
                            tf("Could not create the group: {err}", &[("err", &err)])
                        } else {
                            tf("Could not rename the group: {err}", &[("err", &err)])
                        };
                        state.notify_user(NoticeLevel::Error, text, cx);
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
            state.expand_group(Some(id), cx);
            let services = state.services.clone();
            state.run_async(
                cx,
                async move { services.delete_group(id).await },
                |state, result, cx| {
                    if let Err(err) = result {
                        state.notify_user(
                            NoticeLevel::Error,
                            tf("Could not delete the group: {err}", &[("err", &err)]),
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
        self.profile_menu = None;
        self.keys_menu = None;
        self.session_menu = Some(SessionMenu {
            session,
            position,
            show_keys: false,
        });
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn matches(name: &str, host: &str, tags: &[&str], query: &str) -> bool {
        let tags: Vec<String> = tags.iter().map(|t| (*t).to_owned()).collect();
        let query = normalize_query(query).expect("query");
        text_matches(name, host, &tags, &query)
    }

    #[test]
    fn recent_connections_are_the_last_used_newest_first() {
        let start = time::OffsetDateTime::UNIX_EPOCH;
        let profile = |name: &str, used: Option<i64>| {
            let mut draft = domain::ProfileDraft::new(Protocol::Ssh);
            draft.name = name.to_owned();
            draft.host = "host.example.test".to_owned();
            draft.username = "tester".to_owned();
            let mut profile = draft.into_new_profile(start).expect("profile");
            profile.last_connected_at = used.map(|s| start + time::Duration::seconds(s));
            profile
        };
        let mut catalog = Catalog::default();
        let names = |list: Vec<ConnectionProfile>| list.into_iter().map(|p| p.name).collect::<Vec<_>>();

        // A short list is not repeated.
        catalog.profiles = (0..RECENT_COUNT as i64)
            .map(|i| profile(&format!("p{i}"), Some(i)))
            .collect();
        assert!(recent_profiles(&catalog, None).is_empty());

        // Never used ones are left out; the newest comes first; at most
        // RECENT_COUNT are kept.
        catalog.profiles.push(profile("never", None));
        catalog.profiles.push(profile("newest", Some(100)));
        catalog.profiles.push(profile("p-old", Some(-5)));
        assert_eq!(
            names(recent_profiles(&catalog, None)),
            ["newest", "p4", "p3", "p2", "p1"]
        );
        // Not while searching.
        assert!(recent_profiles(&catalog, Some("p")).is_empty());
    }

    #[test]
    fn query_is_trimmed_and_lowercased() {
        assert_eq!(normalize_query(""), None);
        assert_eq!(normalize_query("   "), None);
        assert_eq!(normalize_query("  Web "), Some("web".to_owned()));
    }

    #[test]
    fn search_matches_name_host_and_tags_case_insensitively() {
        let tags = ["Linux", "prod"];
        for query in ["build", "SERVER", "ci.example", "linux", "PROD", "d s"] {
            assert!(
                matches("Build Server", "ci.example.test", &tags, query),
                "{query} should match"
            );
        }
        for query in ["windows", "staging", "example.org"] {
            assert!(
                !matches("Build Server", "ci.example.test", &tags, query),
                "{query} should not match"
            );
        }
    }
}
