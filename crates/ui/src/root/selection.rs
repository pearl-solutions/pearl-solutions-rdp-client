//! Explicit selection for a group launch or an atomic, opt-in profile edit.
//! Keep the displayed order stable across catalog reloads and virtualize rows.

use std::collections::{HashMap, HashSet};
use std::ops::Range;

use domain::{ConnectionProfile, MAX_PROFILE_BATCH, ProfileBatchEdit, ProfileColor, ProfileId, Protocol};
use gpui::{AnyElement, AppContext, Context, Entity, SharedString, div, prelude::*, px, uniform_list};

use super::sidebar::{profile_detail, profile_matches};
use super::{Dialog, RootView, actions_row, plain_modal, protocol_badge};
use crate::i18n::{color_name, t, t_key, tf, tn};
use crate::state::NoticeLevel;
use crate::text_input::TextInput;
use crate::theme;
use crate::widgets::{button, checkbox, small_button, tooltip};

struct Candidate {
    id: ProfileId,
    protocol: Protocol,
    label: String,
}

impl From<&ConnectionProfile> for Candidate {
    fn from(p: &ConnectionProfile) -> Self {
        let mut label = format!("{} · {}", p.name, profile_detail(p));
        if p.protocol() != Protocol::Local {
            label.push_str(&tf(" · port {port}", &[("port", &p.port)]));
            if !p.username.is_empty() {
                label.push_str(&format!(" · {}", p.username));
            }
        }
        Self {
            id: p.id,
            protocol: p.protocol(),
            label,
        }
    }
}

pub(crate) struct Selection {
    /// None selects profiles to edit. A group name selects servers to open.
    group: Option<String>,
    rows: Vec<Candidate>,
    chosen: HashSet<ProfileId>,
}

impl Selection {
    pub(crate) fn ids(&self) -> Vec<ProfileId> {
        self.rows
            .iter()
            .map(|p| p.id)
            .filter(|id| self.chosen.contains(id))
            .collect()
    }

    fn valid(&self) -> bool {
        !self.chosen.is_empty() && (self.group.is_some() || self.chosen.len() <= MAX_PROFILE_BATCH)
    }
}

pub(crate) struct BatchEdit {
    selection: Box<Selection>,
    changes: ProfileBatchEdit,
    pub(crate) tags: Entity<TextInput>,
}

impl RootView {
    pub(super) fn open_batch_selection(&mut self, cx: &mut Context<Self>) {
        let query = self.search_query(cx);
        let rows = self
            .state
            .read(cx)
            .catalog
            .profiles
            .iter()
            .filter(|p| query.as_deref().is_none_or(|q| profile_matches(p, q)))
            .map(Candidate::from)
            .collect();
        self.dialog = Some(Dialog::Selection(Box::new(Selection {
            group: None,
            rows,
            chosen: HashSet::new(),
        })));
        cx.notify();
    }

    pub(super) fn open_group_connections(
        &mut self,
        name: String,
        ids: Vec<ProfileId>,
        cx: &mut Context<Self>,
    ) {
        let chosen: HashSet<_> = ids.into_iter().collect();
        let rows = self
            .state
            .read(cx)
            .catalog
            .profiles
            .iter()
            .filter(|p| chosen.contains(&p.id) && p.protocol() != Protocol::Local)
            .map(Candidate::from)
            .collect::<Vec<_>>();
        let chosen = rows.iter().map(|p| p.id).collect();
        self.dialog = Some(Dialog::Selection(Box::new(Selection {
            group: Some(name),
            rows,
            chosen,
        })));
        cx.notify();
    }

    fn submit_selection(&mut self, cx: &mut Context<Self>) {
        let Some(Dialog::Selection(selection)) = self.dialog.as_ref() else {
            return;
        };
        if !selection.valid() {
            return;
        }
        if let Some(name) = selection.group.clone() {
            // A profile may have changed in another window while the picker
            // was open. Do not silently substitute a different protocol.
            let profiles: HashMap<_, _> = self
                .state
                .read(cx)
                .catalog
                .profiles
                .iter()
                .map(|p| (p.id, p.protocol()))
                .collect();
            if selection
                .rows
                .iter()
                .any(|row| selection.chosen.contains(&row.id) && profiles.get(&row.id) != Some(&row.protocol))
            {
                self.dialog = None;
                self.state.update(cx, |s, cx| {
                    s.notify_user(
                        NoticeLevel::Error,
                        t("The selection changed. Open the group again to review it."),
                        cx,
                    )
                });
                cx.notify();
                return;
            }
            let ids = selection.ids();
            self.dialog = None;
            self.open_profiles(&name, &ids, cx);
        } else if let Some(Dialog::Selection(selection)) = self.dialog.take() {
            self.dialog = Some(Dialog::BatchEdit(Box::new(BatchEdit {
                selection,
                changes: ProfileBatchEdit::default(),
                tags: cx.new(|cx| TextInput::new(cx, t_key("Comma-separated tags (empty clears all tags)"))),
            })));
        }
        cx.notify();
    }

    fn selection_rows(&self, range: Range<usize>, cx: &mut Context<Self>) -> Vec<gpui::Div> {
        let Some(Dialog::Selection(selection)) = self.dialog.as_ref() else {
            return Vec::new();
        };
        range
            .filter_map(|index| {
                let row = selection.rows.get(index)?;
                let id = row.id;
                let selected = selection.chosen.contains(&id);
                let open = self.state.read(cx).profile_session(id).is_some();
                Some(
                    div().h(px(34.)).child(
                        checkbox(("select", index), "", selected)
                            .debug_selector(move || format!("selection-row-{index}"))
                            .tooltip(tooltip(row.label.clone()))
                            .h_full()
                            .px_2()
                            .rounded_md()
                            .hover(|s| s.bg(theme::surface()))
                            .child(protocol_badge(row.protocol))
                            .child(div().flex_1().min_w(px(0.)).truncate().child(row.label.clone()))
                            .when(open, |row| {
                                row.child(
                                    div()
                                        .text_xs()
                                        .text_color(theme::muted())
                                        .child(t("selection row|Open")),
                                )
                            })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if let Some(Dialog::Selection(s)) = &mut this.dialog {
                                    if !s.chosen.remove(&id) {
                                        s.chosen.insert(id);
                                    }
                                    cx.notify();
                                }
                            })),
                    ),
                )
            })
            .collect()
    }

    pub(super) fn render_selection(&self, selection: &Selection, cx: &mut Context<Self>) -> AnyElement {
        let n = selection.chosen.len();
        let total = selection.rows.len();
        let (title, label, detail) = match &selection.group {
            Some(name) => (
                t("Connect group"),
                tf("Connect ({count})", &[("count", &n)]),
                tf(
                    "{name} · Open sessions move here. Local terminals are excluded.",
                    &[("name", name)],
                ),
            ),
            None => (
                t("Edit connections"),
                t("Next").to_owned(),
                tf(
                    "Choose up to {max} connections from the current results.",
                    &[("max", &MAX_PROFILE_BATCH)],
                ),
            ),
        };
        let mut tools = div()
            .flex()
            .gap_2()
            .items_center()
            .child(div().flex_1().text_sm().child(tf(
                "{count} of {total} selected",
                &[("count", &n), ("total", &total)],
            )));
        for (id, label, all) in [("select-all", t("All"), true), ("select-none", t("None"), false)] {
            tools = tools.child(
                small_button(id, label)
                    .debug_selector(move || id.into())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(Dialog::Selection(s)) = &mut this.dialog {
                            s.chosen.clear();
                            if all {
                                s.chosen.extend(s.rows.iter().map(|r| r.id));
                            }
                            cx.notify();
                        }
                    })),
            );
        }
        let rows = uniform_list(
            "selection-rows",
            total,
            cx.processor(|this, range, _, cx| this.selection_rows(range, cx)),
        )
        .h(px(34. * total.min(7) as f32));
        let body = div()
            .flex()
            .flex_col()
            .gap_2()
            .child(div().text_xs().text_color(theme::muted()).child(detail))
            .child(tools)
            .child(rows)
            .child(
                actions_row()
                    .child(
                        button("selection-cancel", t("Cancel"), false)
                            .debug_selector(|| "selection-cancel".into())
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.dialog = None;
                                cx.notify();
                            })),
                    )
                    .child(
                        button("selection-submit", label, true)
                            .debug_selector(|| "selection-submit".into())
                            .when(!selection.valid(), |b| b.opacity(0.45))
                            .when(selection.valid(), |b| {
                                b.on_click(cx.listener(|this, _, _, cx| this.submit_selection(cx)))
                            }),
                    ),
            );
        plain_modal(title, body.into_any_element())
    }

    fn apply_batch_edit(&mut self, cx: &mut Context<Self>) {
        let Some(Dialog::BatchEdit(edit)) = self.dialog.as_ref() else {
            return;
        };
        if edit.changes.is_empty() {
            return;
        }
        let ids = edit.selection.ids();
        let count = ids.len();
        let mut changes = edit.changes.clone();
        if changes.tags.is_some() {
            changes.tags = Some(
                edit.tags
                    .read(cx)
                    .text()
                    .split(',')
                    .map(str::trim)
                    .filter(|tag| !tag.is_empty())
                    .map(str::to_owned)
                    .collect(),
            );
        }
        self.dialog = None;
        self.state.update(cx, |state, cx| {
            let services = state.services.clone();
            state.run_async(
                cx,
                async move { services.edit_profiles(ids, changes).await },
                move |state, result, cx| {
                    match result {
                        Ok(()) => state.notify_user(
                            NoticeLevel::Info,
                            tn(
                                "Applied settings to {count} connection.",
                                "Applied settings to {count} connections.",
                                count,
                                &[],
                            ),
                            cx,
                        ),
                        Err(err) => state.notify_user(
                            NoticeLevel::Error,
                            tf("No connections changed. {err}", &[("err", &err)]),
                            cx,
                        ),
                    }
                    state.reload_catalog(cx);
                },
            );
        });
        cx.notify();
    }

    pub(super) fn render_batch_edit(&self, edit: &BatchEdit, cx: &mut Context<Self>) -> AnyElement {
        let selected = &edit.selection.chosen;
        let rdp_only = edit
            .selection
            .rows
            .iter()
            .filter(|r| selected.contains(&r.id))
            .all(|r| r.protocol == Protocol::Rdp);
        let changes = &edit.changes;
        let mut favorites = options();
        for (id, label, value) in [
            ("keep-favorite", t("Keep"), None),
            ("pin", t("Pin"), Some(true)),
            ("unpin", t("Unpin"), Some(false)),
        ] {
            favorites = favorites.child(choice(
                id,
                label,
                changes.favorite == value,
                move |c| c.favorite = value,
                cx,
            ));
        }
        let mut colors = options()
            .child(choice(
                "keep-color",
                t("Keep"),
                changes.color.is_none(),
                |c| c.color = None,
                cx,
            ))
            .child(choice(
                "clear-color",
                t("None"),
                changes.color == Some(None),
                |c| c.color = Some(None),
                cx,
            ));
        for color in ProfileColor::ALL {
            let value = Some(Some(color));
            colors = colors.child(
                choice(
                    color.as_str(),
                    "●",
                    changes.color == value,
                    move |c| c.color = value,
                    cx,
                )
                .text_color(theme::profile_color(color))
                .tooltip(tooltip(color_name(color))),
            );
        }
        let mut groups = options()
            .child(choice(
                "keep-group",
                t("Keep"),
                changes.group_id.is_none(),
                |c| c.group_id = None,
                cx,
            ))
            .child(choice(
                "ungroup",
                t("Ungrouped"),
                changes.group_id == Some(None),
                |c| c.group_id = Some(None),
                cx,
            ));
        for (index, group) in self.state.read(cx).catalog.groups.iter().enumerate() {
            let value = Some(Some(group.id));
            groups = groups.child(
                choice(
                    format!("batch-group-{index}"),
                    group.name.clone(),
                    changes.group_id == value,
                    move |c| c.group_id = value,
                    cx,
                )
                .max_w(px(375.))
                .overflow_hidden(),
            );
        }
        let mut body = div()
            .flex()
            .flex_col()
            .gap_2()
            .child(div().text_xs().text_color(theme::muted()).child(tf(
                "{count} selected · Open sessions keep their settings.",
                &[("count", &selected.len())],
            )))
            .child(option_row(
                t("Group"),
                div()
                    .id("batch-groups")
                    .max_h(px(54.))
                    .overflow_y_scroll()
                    .child(groups),
            ))
            .child(option_row(t("Favorite"), favorites))
            .child(option_row(t("Color"), colors));
        if rdp_only {
            let mut sizes = options();
            for (id, label, value) in [
                ("keep-size", t("Keep"), None),
                ("hd", "1280 × 720", Some((1280, 720))),
                ("full-hd", "1920 × 1080", Some((1920, 1080))),
                ("qhd", "2560 × 1440", Some((2560, 1440))),
            ] {
                sizes = sizes.child(choice(
                    id,
                    label,
                    changes.rdp_size == value,
                    move |c| c.rdp_size = value,
                    cx,
                ));
            }
            body = body.child(option_row(t("RDP resolution"), sizes));
        }
        let body = body
            .child(
                checkbox(
                    "replace-tags",
                    t("Replace tags on all selected connections"),
                    changes.tags.is_some(),
                )
                .debug_selector(|| "replace-tags".into())
                .on_click(cx.listener(|this, _, _, cx| {
                    if let Some(Dialog::BatchEdit(edit)) = &mut this.dialog {
                        edit.changes.tags = edit.changes.tags.is_none().then(Vec::new);
                        cx.notify();
                    }
                })),
            )
            .when(changes.tags.is_some(), |body| body.child(edit.tags.clone()));
        // Keep the action row visible at the minimum window size, including
        // when the groups wrap onto multiple lines.
        let body = div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .id("batch-options")
                    .debug_selector(|| "batch-options".into())
                    .max_h(px(310.))
                    .overflow_y_scroll()
                    .child(body),
            )
            .child(
                actions_row()
                    .child(
                        button("batch-cancel", t("Cancel"), false)
                            .debug_selector(|| "batch-cancel".into())
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.dialog = None;
                                cx.notify();
                            })),
                    )
                    .child(
                        button("batch-back", t("Back"), false)
                            .debug_selector(|| "batch-back".into())
                            .on_click(cx.listener(|this, _, _, cx| {
                                if let Some(Dialog::BatchEdit(edit)) = this.dialog.take() {
                                    this.dialog = Some(Dialog::Selection(edit.selection));
                                    cx.notify();
                                }
                            })),
                    )
                    .child(
                        button(
                            "batch-apply",
                            tf("Apply to {count}", &[("count", &selected.len())]),
                            true,
                        )
                        .debug_selector(|| "batch-apply".into())
                        .when(changes.is_empty(), |b| b.opacity(0.45))
                        .when(!changes.is_empty(), |b| {
                            b.on_click(cx.listener(|this, _, _, cx| this.apply_batch_edit(cx)))
                        }),
                    ),
            );
        plain_modal(t("Edit connections"), body.into_any_element())
    }
}

fn option_row(label: &'static str, controls: impl IntoElement) -> gpui::Div {
    div()
        .flex()
        .items_center()
        .gap_1()
        .child(
            div()
                .w(px(100.))
                .flex_none()
                .text_xs()
                .text_color(theme::muted())
                .child(label),
        )
        .child(div().min_w(px(0.)).flex_1().child(controls))
}

fn options() -> gpui::Div {
    div().flex().flex_wrap().gap_1()
}

fn choice(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    selected: bool,
    apply: impl Fn(&mut ProfileBatchEdit) + 'static,
    cx: &Context<RootView>,
) -> gpui::Stateful<gpui::Div> {
    let id = id.into();
    small_button(id.clone(), label)
        .debug_selector(move || id.to_string())
        .when(selected, |b| {
            b.border_color(theme::accent()).bg(theme::accent_soft())
        })
        .on_click(cx.listener(move |this, _, _, cx| {
            if let Some(Dialog::BatchEdit(edit)) = &mut this.dialog {
                apply(&mut edit.changes);
                cx.notify();
            }
        }))
}
