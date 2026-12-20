//! SFTP side panel of an SSH session: browse, download, upload (typed
//! path, files picked in the system dialog or dropped from the OS file
//! explorer), create folders, rename and delete.
//!
//! Every SFTP operation runs on the services' Tokio runtime; the panel
//! only keeps small view state. Names typed by the user are validated
//! with [`sftp_engine::normalize_new_name`] before anything is sent.

use std::path::{Path, PathBuf};

use application::Services;
use domain::SessionId;
use gpui::{
    Context, Entity, ExternalPaths, Focusable, PathPromptOptions, SharedString, Window, div, prelude::*, px,
};
use sftp_engine::{
    Listing, MAX_UPLOAD_BATCH, SftpError, UploadOutcome, join_remote, normalize_new_name, remote_parent,
};

use crate::i18n::{t, t_key, tf, tn};
use crate::state::spawn_then;
use crate::text_input::{Submitted, TextInput};
use crate::theme;
use crate::widgets::{button, danger_button, small_button, tooltip};

/// Maximum number of names listed in an upload summary.
const SUMMARY_NAMES: usize = 3;
/// Maximum length of a local file name shown in a message, in characters.
const DISPLAY_NAME_CHARS: usize = 60;

/// Inline operation waiting for user input or confirmation. Each one
/// remembers the directory it applies to.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Edit {
    /// Name of a new folder.
    NewFolder { dir: String },
    /// New name of an entry.
    Rename { dir: String, from: String },
    /// Delete confirmation.
    ConfirmDelete { dir: String, name: String, is_dir: bool },
}

impl Edit {
    fn dir(&self) -> &str {
        match self {
            Edit::NewFolder { dir } | Edit::Rename { dir, .. } | Edit::ConfirmDelete { dir, .. } => dir,
        }
    }
}

/// SFTP browser.
pub struct SftpPanel {
    session: SessionId,
    services: Services,
    listing: Option<Listing>,
    loading: bool,
    message: Option<(bool, String)>,
    upload_path: Entity<TextInput>,
    name_input: Entity<TextInput>,
    edit: Option<Edit>,
    /// Entry whose Rename/Delete actions are shown.
    actions_for: Option<String>,
    /// A create/rename/delete operation is running.
    busy: bool,
    _subscriptions: [gpui::Subscription; 2],
}

impl SftpPanel {
    /// Creates the panel and loads the home directory.
    pub fn new(session: SessionId, services: Services, cx: &mut Context<Self>) -> Self {
        let upload_path = cx.new(|cx| TextInput::new(cx, t_key("Local file to upload (full path)")));
        let name_input = cx.new(|cx| TextInput::new(cx, t_key("Name")));
        let subscriptions = [
            cx.subscribe(&upload_path, |this: &mut Self, _, _: &Submitted, cx| {
                this.upload(cx)
            }),
            cx.subscribe(&name_input, |this: &mut Self, _, _: &Submitted, cx| {
                this.submit_edit(cx)
            }),
        ];
        let mut panel = Self {
            session,
            services,
            listing: None,
            loading: false,
            message: None,
            upload_path,
            name_input,
            edit: None,
            actions_for: None,
            busy: false,
            _subscriptions: subscriptions,
        };
        panel.load(None, cx);
        panel
    }

    fn load(&mut self, path: Option<String>, cx: &mut Context<Self>) {
        self.loading = true;
        let services = self.services.clone();
        let session = self.session;
        spawn_then(
            &self.services,
            cx,
            async move { services.files_list(session, path).await },
            |panel, result, _| {
                panel.loading = false;
                match result {
                    Ok(listing) => {
                        if listing.truncated {
                            panel.message = Some((false, t("Listing truncated to 10000 entries.").into()));
                        }
                        // A pending operation never applies to another folder.
                        if panel.edit.as_ref().is_some_and(|e| e.dir() != listing.path) {
                            panel.edit = None;
                        }
                        if panel
                            .actions_for
                            .as_ref()
                            .is_some_and(|name| !listing.entries.iter().any(|e| &e.name == name))
                        {
                            panel.actions_for = None;
                        }
                        panel.listing = Some(listing);
                    }
                    Err(err) => panel.message = Some((false, tf("SFTP: {err}", &[("err", &err)]))),
                }
            },
        );
        cx.notify();
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        let dir = self.current_dir();
        self.load(dir, cx);
    }

    fn current_dir(&self) -> Option<String> {
        self.listing.as_ref().map(|l| l.path.clone())
    }

    fn download(&mut self, name: String, cx: &mut Context<Self>) {
        let Some(dir) = self.current_dir() else {
            return;
        };
        let services = self.services.clone();
        let session = self.session;
        let transfer = services.new_transfer_id();
        self.message = Some((true, tf("Downloading {name}…", &[("name", &name)])));
        spawn_then(
            &self.services,
            cx,
            async move { services.sftp_download(session, transfer, dir, name).await },
            |panel, result, _| {
                panel.message = Some(match result {
                    Ok(path) => (true, tf("Saved to {path}", &[("path", &path.display())])),
                    Err(err) => (false, tf("Download failed: {err}", &[("err", &err)])),
                });
            },
        );
        cx.notify();
    }

    fn upload(&mut self, cx: &mut Context<Self>) {
        let Some(dir) = self.current_dir() else {
            return;
        };
        let path = self.upload_path.read(cx).text().trim().to_owned();
        if path.is_empty() {
            return;
        }
        let services = self.services.clone();
        let session = self.session;
        let transfer = services.new_transfer_id();
        self.message = Some((true, t("Uploading…").into()));
        spawn_then(
            &self.services,
            cx,
            async move {
                services
                    .sftp_upload(session, transfer, PathBuf::from(path), dir)
                    .await
            },
            |panel, result, cx| match result {
                Ok(remote) => {
                    panel.message = Some((true, tf("Uploaded to {path}", &[("path", &remote)])));
                    panel.upload_path.update(cx, |input, cx| input.clear(cx));
                    panel.reload(cx);
                }
                Err(err) => panel.message = Some((false, tf("Upload failed: {err}", &[("err", &err)]))),
            },
        );
        cx.notify();
    }

    /// Picks files in the system dialog and uploads them like dropped ones.
    fn choose_files(&mut self, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: None,
        });
        cx.spawn(async move |this, cx| {
            let picked = picked.await;
            let _ = this.update(cx, |panel, cx| match picked {
                Ok(Ok(Some(paths))) => panel.upload_dropped(&paths, cx),
                Ok(Err(err)) => {
                    panel.message = Some((
                        false,
                        tf(
                            "Cannot open the file dialog ({err}); type the path instead.",
                            &[("err", &err)],
                        ),
                    ));
                    cx.notify();
                }
                // Cancelled, or the panel went away.
                Ok(Ok(None)) | Err(_) => {}
            });
        })
        .detach();
    }

    /// Uploads files dropped from the OS file explorer into the current
    /// folder. The file system is only inspected on the runtime.
    fn upload_dropped(&mut self, paths: &[PathBuf], cx: &mut Context<Self>) {
        if paths.is_empty() {
            return;
        }
        let Some(dir) = self.current_dir() else {
            self.message = Some((
                false,
                t("Wait for the folder to load before dropping files.").into(),
            ));
            cx.notify();
            return;
        };
        if paths.len() > MAX_UPLOAD_BATCH {
            self.message = Some((
                false,
                tf(
                    "Too many files dropped (maximum {max} at once).",
                    &[("max", &MAX_UPLOAD_BATCH)],
                ),
            ));
            cx.notify();
            return;
        }
        let locals = paths.to_vec();
        let services = self.services.clone();
        let session = self.session;
        self.message = Some((
            true,
            tn(
                "Uploading {count} item…",
                "Uploading {count} items…",
                locals.len(),
                &[],
            ),
        ));
        spawn_then(
            &self.services,
            cx,
            async move { services.sftp_upload_files(session, locals, dir).await },
            |panel, result, cx| match result {
                Ok(outcomes) => {
                    panel.message = Some(upload_summary(&outcomes));
                    if outcomes.iter().any(|o| o.result.is_ok()) {
                        panel.reload(cx);
                    }
                }
                Err(err) => panel.message = Some((false, tf("Upload failed: {err}", &[("err", &err)]))),
            },
        );
        cx.notify();
    }

    fn start_new_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dir) = self.current_dir() else {
            return;
        };
        self.edit = Some(Edit::NewFolder { dir });
        self.name_input.update(cx, |input, cx| input.clear(cx));
        window.focus(&self.name_input.focus_handle(cx));
        cx.notify();
    }

    fn start_rename(&mut self, name: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dir) = self.current_dir() else {
            return;
        };
        self.name_input
            .update(cx, |input, cx| input.set_text(name.clone(), cx));
        self.edit = Some(Edit::Rename { dir, from: name });
        window.focus(&self.name_input.focus_handle(cx));
        cx.notify();
    }

    fn start_delete(&mut self, name: String, is_dir: bool, cx: &mut Context<Self>) {
        let Some(dir) = self.current_dir() else {
            return;
        };
        self.edit = Some(Edit::ConfirmDelete { dir, name, is_dir });
        cx.notify();
    }

    fn cancel_edit(&mut self, cx: &mut Context<Self>) {
        self.edit = None;
        self.name_input.update(cx, |input, cx| input.clear(cx));
        cx.notify();
    }

    fn toggle_actions(&mut self, name: String, cx: &mut Context<Self>) {
        self.actions_for = if self.actions_for.as_ref() == Some(&name) {
            None
        } else {
            Some(name)
        };
        cx.notify();
    }

    /// Runs the pending inline operation.
    fn submit_edit(&mut self, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let Some(edit) = self.edit.clone() else {
            return;
        };
        let services = self.services.clone();
        let session = self.session;
        match edit {
            Edit::NewFolder { dir } => {
                let name = match normalize_new_name(self.name_input.read(cx).text()) {
                    Ok(name) => name,
                    Err(err) => return self.invalid_name(&err, cx),
                };
                self.start_busy(tf("Creating {name}…", &[("name", &name)]), cx);
                spawn_then(
                    &self.services,
                    cx,
                    async move { services.files_create_dir(session, dir, name).await },
                    |panel, result, cx| {
                        panel.finish_busy(
                            result.map(|path| tf("Created {path}", &[("path", &path)])),
                            t("Create folder"),
                            cx,
                        )
                    },
                );
            }
            Edit::Rename { dir, from } => {
                let to = match normalize_new_name(self.name_input.read(cx).text()) {
                    Ok(name) => name,
                    Err(err) => return self.invalid_name(&err, cx),
                };
                if to == from {
                    return self.cancel_edit(cx);
                }
                self.start_busy(tf("Renaming {name}…", &[("name", &from)]), cx);
                spawn_then(
                    &self.services,
                    cx,
                    async move { services.files_rename(session, dir, from, to).await },
                    |panel, result, cx| {
                        panel.finish_busy(
                            result.map(|path| tf("Renamed to {path}", &[("path", &path)])),
                            t("Rename"),
                            cx,
                        )
                    },
                );
            }
            Edit::ConfirmDelete { dir, name, is_dir } => {
                self.start_busy(tf("Deleting {name}…", &[("name", &name)]), cx);
                let done = tf("Deleted {name}", &[("name", &name)]);
                spawn_then(
                    &self.services,
                    cx,
                    async move { services.files_remove(session, dir, name, is_dir).await },
                    |panel, result, cx| panel.finish_busy(result.map(|()| done), t("Delete"), cx),
                );
            }
        }
    }

    fn invalid_name(&mut self, err: &sftp_engine::NameError, cx: &mut Context<Self>) {
        self.message = Some((false, tf("Invalid name: {err}.", &[("err", err)])));
        cx.notify();
    }

    fn start_busy(&mut self, message: String, cx: &mut Context<Self>) {
        self.busy = true;
        self.message = Some((true, message));
        cx.notify();
    }

    /// Ends a create/rename/delete operation. On failure the inline form
    /// stays open so the user can correct the name or cancel.
    fn finish_busy(
        &mut self,
        result: Result<String, application::AppError>,
        action: &str,
        cx: &mut Context<Self>,
    ) {
        self.busy = false;
        match result {
            Ok(message) => {
                self.message = Some((true, message));
                self.edit = None;
                self.actions_for = None;
                self.name_input.update(cx, |input, cx| input.clear(cx));
                self.reload(cx);
            }
            Err(err) => {
                self.message = Some((
                    false,
                    tf("{action} failed: {err}", &[("action", &action), ("err", &err)]),
                ))
            }
        }
    }

    fn render_edit(&self, edit: &Edit, cx: &mut Context<Self>) -> gpui::Div {
        let busy = self.busy;
        let (title, confirm, body): (String, &str, Option<String>) = match edit {
            Edit::NewFolder { .. } => (t("New folder in this directory").into(), t("Create"), None),
            Edit::Rename { from, .. } => (tf("Rename “{name}”", &[("name", from)]), t("Rename"), None),
            Edit::ConfirmDelete { name, is_dir, .. } => (
                tf("Delete “{name}”?", &[("name", name)]),
                t("Delete"),
                Some(if *is_dir {
                    t("Only empty folders can be deleted.").into()
                } else {
                    t("This cannot be undone.").into()
                }),
            ),
        };
        let is_delete = matches!(edit, Edit::ConfirmDelete { .. });
        let confirm_button = if is_delete {
            danger_button("sftp-edit-confirm", confirm)
        } else {
            button("sftp-edit-confirm", confirm, true)
        };
        div()
            .flex()
            .flex_col()
            .gap_2()
            .mx_2()
            .mb_1()
            .p_2()
            .rounded_md()
            .border_1()
            .border_color(if is_delete {
                theme::danger()
            } else {
                theme::border()
            })
            .bg(theme::surface())
            .child(div().text_sm().truncate().child(title))
            .when_some(body, |d, body| {
                d.child(div().text_xs().text_color(theme::muted()).child(body))
            })
            .when(!is_delete, |d| d.child(self.name_input.clone()))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .gap_2()
                    .justify_end()
                    .child(
                        button("sftp-edit-cancel", t("Cancel"), false)
                            .on_click(cx.listener(|this, _, _, cx| this.cancel_edit(cx))),
                    )
                    .child(
                        confirm_button
                            .when(busy, |b| b.opacity(0.5))
                            .on_click(cx.listener(|this, _, _, cx| this.submit_edit(cx))),
                    ),
            )
    }
}

/// Display form of a local path's file name (lossy, without control
/// characters, bounded).
pub(crate) fn display_name(path: &Path) -> String {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string_lossy().into_owned());
    display_text(&name)
}

/// Display form of a name: without control characters, bounded.
pub(crate) fn display_text(name: &str) -> String {
    let mut shown: String = name
        .chars()
        .filter(|c| !c.is_control())
        .take(DISPLAY_NAME_CHARS)
        .collect();
    if name.chars().count() > DISPLAY_NAME_CHARS {
        shown.push('…');
    }
    shown
}

/// "a, b, c and 2 more".
pub(crate) fn name_list(names: &[String]) -> String {
    let shown = names
        .iter()
        .take(SUMMARY_NAMES)
        .cloned()
        .collect::<Vec<_>>()
        .join(", ");
    if names.len() > SUMMARY_NAMES {
        tn(
            "{names} and {count} more",
            "{names} and {count} more",
            names.len() - SUMMARY_NAMES,
            &[("names", &shown)],
        )
    } else {
        shown
    }
}

/// Message shown after a multi-file upload: `(ok, text)`, `ok` when every
/// file was uploaded.
fn upload_summary(outcomes: &[UploadOutcome]) -> (bool, String) {
    let mut uploaded = 0usize;
    let mut folders = Vec::new();
    let mut existing = Vec::new();
    let mut failed = Vec::new();
    for outcome in outcomes {
        let name = display_name(&outcome.local);
        match &outcome.result {
            Ok(_) => uploaded += 1,
            Err(SftpError::WrongType) => folders.push(name),
            Err(SftpError::AlreadyExists) => existing.push(name),
            Err(err) => failed.push(format!("{name} ({err})")),
        }
    }
    let mut parts = Vec::new();
    if uploaded > 0 || outcomes.is_empty() {
        parts.push(tn(
            "Uploaded {count} file.",
            "Uploaded {count} files.",
            uploaded,
            &[],
        ));
    }
    if !folders.is_empty() {
        parts.push(tf(
            "Skipped folders (not supported): {names}.",
            &[("names", &name_list(&folders))],
        ));
    }
    if !existing.is_empty() {
        parts.push(tf(
            "Already on the server, not overwritten: {names}.",
            &[("names", &name_list(&existing))],
        ));
    }
    if !failed.is_empty() {
        parts.push(tf("Failed: {names}.", &[("names", &name_list(&failed))]));
    }
    let ok = folders.is_empty() && existing.is_empty() && failed.is_empty();
    (ok, parts.join(" "))
}

pub(crate) fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

impl Render for SftpPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let path = self.current_dir().unwrap_or_else(|| "…".into());
        let mut list = div()
            .id(SharedString::from(format!("sftp-list-{}", self.session)))
            .flex()
            .flex_col()
            .flex_1()
            .overflow_y_scroll();
        if let Some(listing) = &self.listing {
            for (index, entry) in listing.entries.iter().enumerate() {
                let name = entry.name.clone();
                let is_dir = entry.is_dir;
                let label = if is_dir {
                    format!("📁 {name}")
                } else {
                    name.clone()
                };
                let expanded = self.actions_for.as_ref() == Some(&name);
                let mut title = div()
                    .id(("sftp-name", index))
                    .flex()
                    .flex_row()
                    .flex_1()
                    .min_w(px(0.0))
                    .items_center()
                    .gap_2()
                    .min_h(px(28.0))
                    .child(div().flex_1().min_w(px(0.0)).text_sm().truncate().child(label))
                    .child(if is_dir {
                        div().text_xs().text_color(theme::muted()).child(t("open"))
                    } else {
                        div()
                            .text_xs()
                            .text_color(theme::muted())
                            .child(human_size(entry.size))
                    });
                if is_dir {
                    let target = join_remote(&listing.path, &name).ok();
                    title = title
                        .cursor_pointer()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(target) = target.clone() {
                                this.load(Some(target), cx);
                            }
                        }));
                }
                let mut row = div()
                    .id(("sftp-row", index))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_1()
                    .px_2()
                    .rounded_md()
                    .hover(|s| s.bg(theme::surface()))
                    .child(title);
                if !is_dir {
                    let download = name.clone();
                    row = row
                        .child(small_button(("sftp-dl", index), t("Download")).on_click(
                            cx.listener(move |this, _, _, cx| this.download(download.clone(), cx)),
                        ));
                }
                let toggle = name.clone();
                row = row.child(
                    small_button(("sftp-more", index), "…")
                        .tooltip(tooltip(t("Rename or delete")))
                        .on_click(cx.listener(move |this, _, _, cx| this.toggle_actions(toggle.clone(), cx))),
                );
                let mut item = div()
                    .id(("sftp-entry", index))
                    .flex()
                    .flex_col()
                    .mx_1()
                    .child(row);
                if expanded {
                    let rename = name.clone();
                    let delete = name.clone();
                    item = item.child(
                        div()
                            .flex()
                            .flex_row()
                            .gap_1()
                            .justify_end()
                            .px_2()
                            .pb_1()
                            .child(
                                small_button(("sftp-rename", index), t("Rename")).on_click(cx.listener(
                                    move |this, _, window, cx| this.start_rename(rename.clone(), window, cx),
                                )),
                            )
                            .child(
                                small_button(("sftp-delete", index), t("Delete"))
                                    .text_color(theme::danger())
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.start_delete(delete.clone(), is_dir, cx)
                                    })),
                            ),
                    );
                }
                list = list.child(item);
            }
        }
        let parent = self.current_dir().map(|p| remote_parent(&p));
        let edit = self.edit.clone().map(|edit| self.render_edit(&edit, cx));
        let mut panel = div()
            .flex()
            .flex_col()
            .flex_none()
            .w(px(320.0))
            .h_full()
            .border_l_1()
            .border_color(theme::border())
            .bg(theme::panel())
            .text_color(theme::text())
            // Files dragged from the OS file explorer.
            .drag_over::<ExternalPaths>(|style, _, _, _| style.bg(theme::accent_soft()))
            .on_drop(cx.listener(|this, paths: &ExternalPaths, _, cx| {
                cx.stop_propagation();
                this.upload_dropped(paths.paths(), cx);
            }))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .gap_1()
                    .px_2()
                    .h(px(40.0))
                    .flex_none()
                    .items_center()
                    .border_b_1()
                    .border_color(theme::border())
                    .child(
                        small_button("sftp-up", t("Up")).on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(parent) = parent.clone() {
                                this.load(Some(parent), cx);
                            }
                        })),
                    )
                    .child(
                        small_button("sftp-refresh", t("Refresh"))
                            .on_click(cx.listener(|this, _, _, cx| this.reload(cx))),
                    )
                    .child(
                        small_button("sftp-new-folder", t("New folder"))
                            .on_click(cx.listener(|this, _, window, cx| this.start_new_folder(window, cx))),
                    )
                    .child(div().text_xs().text_color(theme::muted()).child(if self.loading {
                        t("loading…").to_owned()
                    } else {
                        String::new()
                    })),
            )
            .child(
                div()
                    .px_3()
                    .py_1()
                    .text_xs()
                    .text_color(theme::muted())
                    .truncate()
                    .child(path),
            )
            .children(edit)
            .child(list)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .p_2()
                    .border_t_1()
                    .border_color(theme::border())
                    .child(self.upload_path.clone())
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap_1()
                            .child(
                                button("sftp-upload", t("Upload to this folder"), true)
                                    .flex_1()
                                    .on_click(cx.listener(|this, _, _, cx| this.upload(cx))),
                            )
                            .child(
                                small_button("sftp-choose", t("Choose files…"))
                                    .tooltip(tooltip(t("Pick files to upload to this folder")))
                                    .on_click(cx.listener(|this, _, _, cx| this.choose_files(cx))),
                            ),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme::muted())
                            .text_center()
                            .child(t("or drop files on this panel")),
                    ),
            );
        if let Some((ok, message)) = &self.message {
            panel = panel.child(
                div()
                    .p_2()
                    .text_xs()
                    .text_center()
                    .text_color(if *ok { theme::muted() } else { theme::danger() })
                    .child(message.clone()),
            );
        }
        panel
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use sftp_engine::{SftpError, UploadOutcome};

    use super::{Edit, display_name, human_size, name_list, upload_summary};

    #[test]
    fn sizes_are_human_readable() {
        assert_eq!(human_size(10), "10 B");
        assert_eq!(human_size(2048), "2.0 KiB");
        assert_eq!(human_size(5 * 1024 * 1024), "5.0 MiB");
    }

    fn outcome(name: &str, result: Result<String, SftpError>) -> UploadOutcome {
        UploadOutcome {
            local: PathBuf::from("local").join(name),
            result,
        }
    }

    #[test]
    fn upload_summary_reports_each_case() {
        let (ok, text) = upload_summary(&[
            outcome("a.txt", Ok("/srv/a.txt".into())),
            outcome("b.txt", Ok("/srv/b.txt".into())),
        ]);
        assert!(ok);
        assert_eq!(text, "Uploaded 2 files.");

        let (ok, text) = upload_summary(&[
            outcome("a.txt", Ok("/srv/a.txt".into())),
            outcome("photos", Err(SftpError::WrongType)),
            outcome("b.txt", Err(SftpError::AlreadyExists)),
            outcome("c.txt", Err(SftpError::PermissionDenied)),
        ]);
        assert!(!ok);
        assert_eq!(
            text,
            "Uploaded 1 file. Skipped folders (not supported): photos. \
             Already on the server, not overwritten: b.txt. \
             Failed: c.txt (permission denied)."
        );

        let (ok, text) = upload_summary(&[outcome("dir", Err(SftpError::WrongType))]);
        assert!(!ok);
        assert_eq!(text, "Skipped folders (not supported): dir.");
    }

    #[test]
    fn summary_names_are_bounded_and_sanitized() {
        let names: Vec<String> = (1..=5).map(|i| format!("f{i}")).collect();
        assert_eq!(name_list(&names), "f1, f2, f3 and 2 more");
        assert_eq!(name_list(&names[..2]), "f1, f2");
        assert_eq!(
            display_name(&PathBuf::from("dir").join("bad\u{1b}[31mname")),
            "bad[31mname"
        );
        let long = "x".repeat(100);
        let shown = display_name(&PathBuf::from(&long));
        assert_eq!(shown.chars().count(), 61);
        assert!(shown.ends_with('…'));
    }

    #[test]
    fn edits_remember_their_directory() {
        assert_eq!(Edit::NewFolder { dir: "/a".into() }.dir(), "/a");
        assert_eq!(
            Edit::Rename {
                dir: "/b".into(),
                from: "x".into()
            }
            .dir(),
            "/b"
        );
        assert_eq!(
            Edit::ConfirmDelete {
                dir: "/c".into(),
                name: "x".into(),
                is_dir: false
            }
            .dir(),
            "/c"
        );
    }
}
