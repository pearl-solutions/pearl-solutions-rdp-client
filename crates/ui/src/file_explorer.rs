//! File explorer of a files session (ADR 0021): this computer on the left,
//! the server on the right, the session's transfers below.
//!
//! The view owns no connection. Listings, folder operations and transfers
//! go through the services on the Tokio runtime; the transfer queue lives
//! in the application layer and keeps running while the tab is hidden,
//! detached or moved. The session's status comes from the application
//! state ([`FileExplorer::set_status`]). The same view serves SFTP and FTP.

mod pane;

use std::collections::{HashMap, VecDeque};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use application::{
    AppError, LocalListing, Services, TransferDirection, TransferId, TransferInfo, TransferOutcome,
    TransferState,
};
use domain::{SessionId, SessionStatus};
use gpui::{
    App, ClickEvent, Context, Entity, ExternalPaths, FocusHandle, Focusable, Modifiers, SharedString,
    Subscription, Window, div, prelude::*, px, uniform_list,
};
use protocol_api::files::{Listing, join_remote, normalize_new_name, remote_parent};

pub(crate) use pane::Side;
use pane::{Entry, Pane, SortKey};

use crate::i18n::{status_name, t, t_key, tf, tn};
use crate::sftp_panel::{display_name, display_text, human_size, name_list};
use crate::state::spawn_then;
use crate::text_input::{Submitted, TextInput};
use crate::theme;
use crate::widgets::{button, danger_button, small_button, tooltip};

/// Finished transfers kept in the queue area.
const MAX_FINISHED: usize = 50;
/// Height of a pane or transfer row (`uniform_list` needs rows of equal height).
const ROW_HEIGHT: f32 = 26.0;

/// Inline operation waiting for a name or a confirmation. Each one
/// remembers its folder and is dropped when its pane shows another one.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Edit {
    LocalFolder {
        dir: PathBuf,
    },
    RemoteFolder {
        dir: String,
    },
    Rename {
        dir: String,
        from: String,
    },
    /// Names and whether each is a folder (not a link to one).
    Delete {
        dir: String,
        entries: Vec<(String, bool)>,
    },
}

/// Folder entries are dragged from.
#[derive(Clone)]
enum Source {
    Local(PathBuf),
    Remote(String),
}

/// Entries dragged from one pane to the other, with the folder they were
/// listed in when the drag started.
#[derive(Clone)]
pub(crate) struct DraggedEntries {
    session: SessionId,
    source: Source,
    names: Arc<[String]>,
}

impl DraggedEntries {
    fn from(&self) -> Side {
        match self.source {
            Source::Local(_) => Side::Local,
            Source::Remote(_) => Side::Remote,
        }
    }
}

impl Render for DraggedEntries {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let label = match &self.names[..] {
            [one] => display_text(one),
            names => tn("{count} item", "{count} items", names.len(), &[]),
        };
        div()
            .px_3()
            .py_1()
            .rounded_md()
            .bg(theme::surface())
            .border_1()
            .border_color(theme::accent())
            .shadow_lg()
            .text_sm()
            .text_color(theme::text())
            .child(label)
    }
}

/// The two panes and the transfer queue of one files session.
pub struct FileExplorer {
    session: SessionId,
    services: Services,
    /// The profile is plain FTP: shown with a "Not encrypted" badge.
    plain_ftp: bool,
    status: Option<SessionStatus>,
    local_dir: Option<PathBuf>,
    local: Pane,
    /// Hidden local entries (names that cannot be transferred).
    local_hidden: usize,
    remote_dir: Option<String>,
    remote: Pane,
    /// Number of the latest listing of each pane; older answers are
    /// ignored.
    local_loads: u64,
    remote_loads: u64,
    local_loading: bool,
    remote_loading: bool,
    /// Folder asked by the listing in flight (`None`: the default one).
    local_target: Option<PathBuf>,
    remote_target: Option<String>,
    /// `(ok, text)`.
    message: Option<(bool, String)>,
    edit: Option<Edit>,
    /// A folder operation is running.
    busy: bool,
    name_input: Entity<TextInput>,
    /// Transfers of this session until they finish (their names).
    pending: HashMap<TransferId, TransferInfo>,
    /// Finished transfers, latest first.
    finished: VecDeque<(TransferInfo, TransferOutcome)>,
    focus_handle: FocusHandle,
    _submit: Subscription,
}

impl FileExplorer {
    /// Creates the view; lists the local downloads folder, and the remote
    /// home folder once the session is connected.
    pub fn new(
        session: SessionId,
        services: Services,
        plain_ftp: bool,
        status: Option<SessionStatus>,
        cx: &mut Context<Self>,
    ) -> Self {
        let name_input = cx.new(|cx| TextInput::new(cx, t_key("Name")));
        let submit = cx.subscribe(&name_input, |this: &mut Self, _, _: &Submitted, cx| {
            this.submit_edit(cx)
        });
        let mut explorer = Self {
            session,
            services,
            plain_ftp,
            status,
            local_dir: None,
            local: Pane::default(),
            local_hidden: 0,
            remote_dir: None,
            remote: Pane::default(),
            local_loads: 0,
            remote_loads: 0,
            local_loading: false,
            remote_loading: false,
            local_target: None,
            remote_target: None,
            message: None,
            edit: None,
            busy: false,
            name_input,
            pending: HashMap::new(),
            finished: VecDeque::new(),
            focus_handle: cx.focus_handle(),
            _submit: submit,
        };
        explorer.load_local(None, cx);
        explorer.load_remote(None, cx);
        explorer
    }

    fn connected(&self) -> bool {
        self.status == Some(SessionStatus::Connected)
    }

    /// The session's status changed: the remote folder is listed again
    /// once it is connected.
    pub(crate) fn set_status(&mut self, status: Option<SessionStatus>, cx: &mut Context<Self>) {
        let was_connected = self.connected();
        self.status = status;
        if self.connected() && !was_connected {
            self.load_remote(self.remote_dir.clone(), cx);
        }
        cx.notify();
    }

    fn pane(&self, side: Side) -> &Pane {
        match side {
            Side::Local => &self.local,
            Side::Remote => &self.remote,
        }
    }

    // ----- listing ------------------------------------------------------

    /// Lists a local folder (the downloads folder when `None`).
    fn load_local(&mut self, dir: Option<PathBuf>, cx: &mut Context<Self>) {
        self.local_loads += 1;
        let number = self.local_loads;
        self.local_loading = true;
        self.local_target.clone_from(&dir);
        let services = self.services.clone();
        spawn_then(
            &self.services,
            cx,
            async move {
                let dir = match dir {
                    Some(dir) => dir,
                    None => services.local_home().await?,
                };
                services.list_local(dir).await
            },
            move |this, result: Result<LocalListing, AppError>, _| {
                if this.local_loads != number {
                    return;
                }
                this.local_loading = false;
                match result {
                    Ok(listing) => {
                        let same = this.local_dir.as_deref() == Some(listing.path.as_path());
                        if !same && matches!(this.edit, Some(Edit::LocalFolder { .. })) {
                            this.edit = None;
                        }
                        this.local
                            .set_entries(listing.entries.iter().map(Entry::from).collect(), same);
                        this.local_hidden = listing.hidden;
                        if listing.truncated {
                            this.message =
                                Some((false, t("Only the first 10,000 local entries are shown.").into()));
                        }
                        this.local_dir = Some(listing.path);
                    }
                    Err(err) => this.message = Some((false, tf("Local folder: {err}", &[("err", &err)]))),
                }
            },
        );
        cx.notify();
    }

    /// Lists a remote folder (the home folder when `None`).
    fn load_remote(&mut self, path: Option<String>, cx: &mut Context<Self>) {
        if !self.connected() {
            return;
        }
        self.remote_loads += 1;
        let number = self.remote_loads;
        self.remote_loading = true;
        self.remote_target.clone_from(&path);
        let services = self.services.clone();
        let session = self.session;
        spawn_then(
            &self.services,
            cx,
            async move { services.files_list(session, path).await },
            move |this, result: Result<Listing, AppError>, _| {
                if this.remote_loads != number {
                    return;
                }
                this.remote_loading = false;
                match result {
                    Ok(listing) => {
                        let same = this.remote_dir.as_deref() == Some(listing.path.as_str());
                        let other_folder = match &this.edit {
                            Some(
                                Edit::RemoteFolder { dir }
                                | Edit::Rename { dir, .. }
                                | Edit::Delete { dir, .. },
                            ) => *dir != listing.path,
                            _ => false,
                        };
                        if other_folder {
                            this.edit = None;
                        }
                        this.remote
                            .set_entries(listing.entries.iter().map(Entry::from).collect(), same);
                        if listing.truncated {
                            this.message =
                                Some((false, t("Only the first 10,000 remote entries are shown.").into()));
                        }
                        this.remote_dir = Some(listing.path);
                    }
                    Err(err) => this.message = Some((false, tf("Server folder: {err}", &[("err", &err)]))),
                }
            },
        );
        cx.notify();
    }

    /// Lists the folder of a pane again; while another folder is loading,
    /// that one, so the navigation is not undone.
    pub(crate) fn refresh(&mut self, side: Side, cx: &mut Context<Self>) {
        match side {
            Side::Local if self.local_loading => self.load_local(self.local_target.clone(), cx),
            Side::Local => self.load_local(self.local_dir.clone(), cx),
            Side::Remote if self.remote_loading => self.load_remote(self.remote_target.clone(), cx),
            Side::Remote => self.load_remote(self.remote_dir.clone(), cx),
        }
    }

    fn up(&mut self, side: Side, cx: &mut Context<Self>) {
        match side {
            Side::Local => {
                if let Some(parent) = self.local_dir.as_deref().and_then(Path::parent) {
                    self.load_local(Some(parent.to_path_buf()), cx);
                }
            }
            Side::Remote => {
                if let Some(dir) = &self.remote_dir {
                    let parent = remote_parent(dir);
                    if parent != *dir {
                        self.load_remote(Some(parent), cx);
                    }
                }
            }
        }
    }

    /// Opens the folder at `index` (does nothing for a file).
    pub(crate) fn open_entry(&mut self, side: Side, index: usize, cx: &mut Context<Self>) {
        let Some(entry) = self.pane(side).entries().get(index).filter(|e| e.is_dir) else {
            return;
        };
        let name = entry.name.clone();
        match side {
            Side::Local => {
                if let Some(dir) = &self.local_dir {
                    self.load_local(Some(dir.join(name)), cx);
                }
            }
            Side::Remote => {
                if let Some(path) = self
                    .remote_dir
                    .as_deref()
                    .and_then(|d| join_remote(d, &name).ok())
                {
                    self.load_remote(Some(path), cx);
                }
            }
        }
    }

    /// Selects like a click on the entry at `index` (see [`Pane::click`]).
    pub(crate) fn select(&mut self, side: Side, index: usize, modifiers: Modifiers, cx: &mut Context<Self>) {
        match side {
            Side::Local => self.local.click(index, modifiers),
            Side::Remote => {
                self.remote.click(index, modifiers);
                // The confirmation must name what is deleted: the selection
                // it was asked for.
                if matches!(self.edit, Some(Edit::Delete { .. })) {
                    self.edit = None;
                }
            }
        }
        cx.notify();
    }

    fn click_row(&mut self, side: Side, index: usize, event: &ClickEvent, cx: &mut Context<Self>) {
        if event.click_count() >= 2 {
            self.open_entry(side, index, cx);
        } else {
            self.select(side, index, event.modifiers(), cx);
        }
    }

    fn sort_by(&mut self, side: Side, key: SortKey, cx: &mut Context<Self>) {
        match side {
            Side::Local => self.local.sort_by(key),
            Side::Remote => self.remote.sort_by(key),
        }
        cx.notify();
    }

    // ----- transfers ----------------------------------------------------

    /// Queues the upload of local files and folders into the remote
    /// folder shown.
    pub(crate) fn upload(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        if paths.is_empty() {
            return;
        }
        let Some(remote_dir) = self.remote_dir.clone().filter(|_| self.connected()) else {
            self.message = Some((false, t("Wait for the server folder to load.").into()));
            cx.notify();
            return;
        };
        let services = self.services.clone();
        let session = self.session;
        spawn_then(
            &self.services,
            cx,
            async move { services.enqueue_upload(session, paths, remote_dir).await },
            |this, result, _| this.queued(result, false),
        );
    }

    /// Queues the download of entries of the remote folder `remote_dir`
    /// into the local folder shown.
    pub(crate) fn download(&mut self, remote_dir: String, names: Vec<String>, cx: &mut Context<Self>) {
        if names.is_empty() {
            return;
        }
        let (true, Some(local_dir)) = (self.connected(), self.local_dir.clone()) else {
            self.message = Some((false, t("Wait for both folders to load.").into()));
            cx.notify();
            return;
        };
        let services = self.services.clone();
        let session = self.session;
        spawn_then(
            &self.services,
            cx,
            async move {
                services
                    .enqueue_download(session, remote_dir, names, local_dir)
                    .await
            },
            |this, result, _| this.queued(result, true),
        );
    }

    fn queued(&mut self, result: Result<Vec<TransferId>, AppError>, download: bool) {
        self.message = Some(match (result, download) {
            (Ok(ids), true) => (
                true,
                tn(
                    "{count} download queued.",
                    "{count} downloads queued.",
                    ids.len(),
                    &[],
                ),
            ),
            (Ok(ids), false) => (
                true,
                tn(
                    "{count} upload queued.",
                    "{count} uploads queued.",
                    ids.len(),
                    &[],
                ),
            ),
            (Err(err), true) => (false, tf("Could not queue the download: {err}", &[("err", &err)])),
            (Err(err), false) => (false, tf("Could not queue the upload: {err}", &[("err", &err)])),
        });
    }

    fn upload_selected(&mut self, cx: &mut Context<Self>) {
        let Some(dir) = self.local_dir.clone() else {
            return;
        };
        let paths = self.local.selection().iter().map(|e| dir.join(&e.name)).collect();
        self.upload(paths, cx);
    }

    fn download_selected(&mut self, cx: &mut Context<Self>) {
        let Some(dir) = self.remote_dir.clone() else {
            return;
        };
        let names = self.remote.selection().iter().map(|e| e.name.clone()).collect();
        self.download(dir, names, cx);
    }

    /// Entries dropped on the pane `to`.
    pub(crate) fn drop_entries(&mut self, dragged: &DraggedEntries, to: Side, cx: &mut Context<Self>) {
        if dragged.session != self.session {
            return;
        }
        match (&dragged.source, to) {
            (Source::Local(dir), Side::Remote) => {
                self.upload(dragged.names.iter().map(|n| dir.join(n)).collect(), cx)
            }
            (Source::Remote(dir), Side::Local) => self.download(dir.clone(), dragged.names.to_vec(), cx),
            _ => {}
        }
    }

    /// The application queued transfers of this session.
    pub(crate) fn transfers_queued(&mut self, transfers: Vec<TransferInfo>, cx: &mut Context<Self>) {
        self.pending.extend(transfers.into_iter().map(|t| (t.id, t)));
        cx.notify();
    }

    /// A transfer of this session ended: it moves to the finished list,
    /// and the destination folder is listed again once nothing else is on
    /// its way there.
    pub(crate) fn transfer_finished(
        &mut self,
        id: TransferId,
        outcome: TransferOutcome,
        cx: &mut Context<Self>,
    ) {
        let Some(info) = self.pending.remove(&id) else {
            return;
        };
        let more_to = |pending: &HashMap<TransferId, TransferInfo>| {
            pending.values().any(|t| {
                t.direction == info.direction
                    && match info.direction {
                        TransferDirection::Upload => t.remote_dir == info.remote_dir,
                        TransferDirection::Download => t.local == info.local,
                    }
            })
        };
        if !more_to(&self.pending) {
            match info.direction {
                TransferDirection::Upload if self.remote_dir.as_ref() == Some(&info.remote_dir) => {
                    self.refresh(Side::Remote, cx)
                }
                TransferDirection::Download if self.local_dir.as_ref() == Some(&info.local) => {
                    self.refresh(Side::Local, cx)
                }
                _ => {}
            }
        }
        self.finished.push_front((info, outcome));
        self.finished.truncate(MAX_FINISHED);
        cx.notify();
    }

    pub(crate) fn cancel_transfer(&mut self, id: TransferId, cx: &mut Context<Self>) {
        let services = self.services.clone();
        spawn_then(
            &self.services,
            cx,
            async move { services.cancel_transfer(id).await },
            |_, _, _| {},
        );
    }

    // ----- folder operations (inline forms) -----------------------------

    pub(crate) fn start_new_folder(&mut self, side: Side, window: &mut Window, cx: &mut Context<Self>) {
        self.edit = match side {
            Side::Local => self.local_dir.clone().map(|dir| Edit::LocalFolder { dir }),
            Side::Remote => self
                .remote_dir
                .clone()
                .filter(|_| self.connected())
                .map(|dir| Edit::RemoteFolder { dir }),
        };
        self.name_input.update(cx, |input, cx| input.clear(cx));
        window.focus(&self.name_input.focus_handle(cx));
        cx.notify();
    }

    fn start_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let selection = self.remote.selection();
        let dir = self.remote_dir.clone().filter(|_| self.connected());
        let (Some(dir), [entry]) = (dir, selection.as_slice()) else {
            return;
        };
        let from = entry.name.clone();
        self.name_input
            .update(cx, |input, cx| input.set_text(from.clone(), cx));
        self.edit = Some(Edit::Rename { dir, from });
        window.focus(&self.name_input.focus_handle(cx));
        cx.notify();
    }

    /// Asks to confirm the deletion of the selected remote entries.
    pub(crate) fn start_delete(&mut self, cx: &mut Context<Self>) {
        let Some(dir) = self.remote_dir.clone().filter(|_| self.connected()) else {
            return;
        };
        let entries: Vec<(String, bool)> = self
            .remote
            .selection()
            .iter()
            .map(|e| (e.name.clone(), e.is_dir && !e.is_symlink))
            .collect();
        if !entries.is_empty() {
            self.edit = Some(Edit::Delete { dir, entries });
            cx.notify();
        }
    }

    fn cancel_edit(&mut self, cx: &mut Context<Self>) {
        self.edit = None;
        self.name_input.update(cx, |input, cx| input.clear(cx));
        cx.notify();
    }

    /// Runs the pending inline operation.
    pub(crate) fn submit_edit(&mut self, cx: &mut Context<Self>) {
        if self.busy {
            self.message = Some((false, t("Wait for the current operation to finish.").into()));
            cx.notify();
            return;
        }
        let Some(edit) = self.edit.clone() else {
            return;
        };
        let services = self.services.clone();
        let session = self.session;
        let typed = normalize_new_name(self.name_input.read(cx).text());
        let name = match (&edit, typed) {
            (Edit::Delete { .. }, _) => String::new(),
            (_, Ok(name)) => name,
            (_, Err(err)) => {
                self.message = Some((false, tf("Invalid name: {err}.", &[("err", &err)])));
                cx.notify();
                return;
            }
        };
        self.busy = true;
        let submitted = edit.clone();
        match edit {
            Edit::LocalFolder { dir } => spawn_then(
                &self.services,
                cx,
                async move { services.create_local_dir(dir, name).await },
                move |this, result, cx| {
                    let result = result.map(|path| tf("Created {name}.", &[("name", &display_name(&path))]));
                    this.finish_edit(&submitted, result, Side::Local, cx)
                },
            ),
            Edit::RemoteFolder { dir } => spawn_then(
                &self.services,
                cx,
                async move { services.files_create_dir(session, dir, name).await },
                move |this, result, cx| {
                    let result = result.map(|_| t("Folder created.").to_owned());
                    this.finish_edit(&submitted, result, Side::Remote, cx)
                },
            ),
            Edit::Rename { from, .. } if from == name => {
                self.busy = false;
                self.cancel_edit(cx);
            }
            Edit::Rename { dir, from } => spawn_then(
                &self.services,
                cx,
                async move { services.files_rename(session, dir, from, name).await },
                move |this, result, cx| {
                    let result = result.map(|_| t("Renamed.").to_owned());
                    this.finish_edit(&submitted, result, Side::Remote, cx)
                },
            ),
            Edit::Delete { dir, entries } => {
                let count = entries.len();
                spawn_then(
                    &self.services,
                    cx,
                    async move {
                        let mut failed = Vec::new();
                        for (name, is_dir) in entries {
                            if let Err(err) = services
                                .files_remove(session, dir.clone(), name.clone(), is_dir)
                                .await
                            {
                                failed.push(format!("{} ({err})", display_text(&name)));
                            }
                        }
                        failed
                    },
                    move |this, failed, cx| {
                        this.busy = false;
                        if this.edit.as_ref() == Some(&submitted) {
                            this.edit = None;
                        }
                        this.message = Some(if failed.is_empty() {
                            (
                                true,
                                tn("Deleted {count} item.", "Deleted {count} items.", count, &[]),
                            )
                        } else {
                            (
                                false,
                                tn(
                                    "Deleted {deleted} of {count} item. Not deleted: {names}.",
                                    "Deleted {deleted} of {count} items. Not deleted: {names}.",
                                    count,
                                    &[
                                        ("deleted", &(count - failed.len())),
                                        ("names", &name_list(&failed)),
                                    ],
                                ),
                            )
                        });
                        this.refresh(Side::Remote, cx);
                    },
                );
            }
        }
        cx.notify();
    }

    /// Ends the folder operation `submitted`. On failure the form stays
    /// open so the name can be corrected; a form opened since is kept.
    fn finish_edit(
        &mut self,
        submitted: &Edit,
        result: Result<String, AppError>,
        side: Side,
        cx: &mut Context<Self>,
    ) {
        self.busy = false;
        match result {
            Ok(message) => {
                self.message = Some((true, message));
                if self.edit.as_ref() == Some(submitted) {
                    self.edit = None;
                    self.name_input.update(cx, |input, cx| input.clear(cx));
                }
                self.refresh(side, cx);
            }
            Err(err) => self.message = Some((false, err.to_string())),
        }
    }

    // ----- rendering ----------------------------------------------------

    /// Question of the delete confirmation, when one is open.
    pub(crate) fn delete_question(&self) -> Option<String> {
        match &self.edit {
            Some(Edit::Delete { entries, .. }) => Some(tn(
                "Delete {count} item?",
                "Delete {count} items?",
                entries.len(),
                &[],
            )),
            _ => None,
        }
    }

    fn render_edit(&self, edit: &Edit, cx: &mut Context<Self>) -> gpui::Div {
        let (title, confirm) = match edit {
            Edit::LocalFolder { .. } => (t("New folder on this computer").to_owned(), t("Create")),
            Edit::RemoteFolder { .. } => (t("New folder on the server").to_owned(), t("Create")),
            Edit::Rename { from, .. } => (
                tf("Rename “{name}”", &[("name", &display_text(from))]),
                t("Rename"),
            ),
            Edit::Delete { .. } => (self.delete_question().unwrap_or_default(), t("Delete")),
        };
        let is_delete = matches!(edit, Edit::Delete { .. });
        let confirm_button = if is_delete {
            danger_button("explorer-edit-confirm", confirm)
        } else {
            button("explorer-edit-confirm", confirm, true)
        };
        div()
            .debug_selector(|| "explorer-edit".into())
            .flex()
            .flex_row()
            .items_center()
            .gap_2()
            .mx_2()
            .mt_1()
            .p_2()
            .rounded_md()
            .border_1()
            .border_color(if is_delete {
                theme::danger()
            } else {
                theme::border()
            })
            .bg(theme::surface())
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w(px(0.0))
                    .child(div().text_sm().truncate().child(title))
                    .when(is_delete, |d| {
                        d.child(div().text_xs().text_color(theme::muted()).child(t(
                            "Only files and empty folders are deleted. This cannot be undone.",
                        )))
                    }),
            )
            .when(!is_delete, |d| {
                d.child(div().w(px(260.0)).child(self.name_input.clone()))
            })
            .child(
                button("explorer-edit-cancel", t("Cancel"), false)
                    .on_click(cx.listener(|this, _, _, cx| this.cancel_edit(cx))),
            )
            .child(
                confirm_button
                    .when(self.busy, |b| b.opacity(0.5))
                    .on_click(cx.listener(|this, _, _, cx| this.submit_edit(cx))),
            )
    }

    /// Labels of the clickable folders of the path of a pane, from the
    /// root.
    fn crumbs(&self, side: Side) -> Vec<String> {
        match side {
            Side::Local => self
                .local_dir
                .as_deref()
                .map(|dir| {
                    let mut parts: Vec<String> = dir.ancestors().map(display_name).collect();
                    parts.reverse();
                    parts
                })
                .unwrap_or_default(),
            Side::Remote => self
                .remote_dir
                .as_deref()
                .map(|dir| remote_crumbs(dir).into_iter().map(|(label, _)| label).collect())
                .unwrap_or_default(),
        }
    }

    /// Opens the `index`-th folder of the path of a pane.
    fn open_crumb(&mut self, side: Side, index: usize, cx: &mut Context<Self>) {
        match side {
            Side::Local => {
                let target = self.local_dir.as_deref().and_then(|dir| {
                    let ancestors: Vec<&Path> = dir.ancestors().collect();
                    ancestors
                        .len()
                        .checked_sub(index + 1)
                        .map(|i| ancestors[i].to_path_buf())
                });
                if let Some(target) = target {
                    self.load_local(Some(target), cx);
                }
            }
            Side::Remote => {
                let target = self
                    .remote_dir
                    .as_deref()
                    .and_then(|dir| remote_crumbs(dir).into_iter().nth(index))
                    .map(|(_, target)| target);
                if let Some(target) = target {
                    self.load_remote(Some(target), cx);
                }
            }
        }
    }

    fn render_rows(
        &mut self,
        side: Side,
        range: Range<usize>,
        cx: &mut Context<Self>,
    ) -> Vec<gpui::AnyElement> {
        let pane = self.pane(side);
        let mut rows = Vec::with_capacity(range.len());
        let mut selection = None;
        for index in range {
            let Some(entry) = pane.entries().get(index) else {
                break;
            };
            let selected = pane.is_selected(index);
            let dragged = self.dragged_at(side, index, &mut selection);
            let mut name = display_text(&entry.name);
            if entry.is_dir {
                name = format!("📁 {name}");
            }
            if entry.is_symlink {
                name.push_str(t(" (link)"));
            }
            let size = if entry.is_dir {
                String::new()
            } else {
                human_size(entry.size)
            };
            rows.push(
                div()
                    .id(SharedString::from(format!("{}-row-{index}", side.key())))
                    .debug_selector(move || format!("explorer-{}-row-{index}", side.key()))
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap_2()
                    .h(px(ROW_HEIGHT))
                    .px_2()
                    .text_sm()
                    .cursor_pointer()
                    .when(selected, |r| r.bg(theme::accent_soft()))
                    .when(!selected, |r| r.hover(|s| s.bg(theme::surface())))
                    .when_some(dragged, |row, dragged| {
                        row.on_drag(dragged, |dragged: &DraggedEntries, _, _, cx: &mut App| {
                            cx.new(|_| dragged.clone())
                        })
                    })
                    .on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
                        this.click_row(side, index, event, cx)
                    }))
                    .child(div().flex_1().min_w(px(0.0)).truncate().child(name))
                    .child(
                        div()
                            .w(px(80.0))
                            .flex_none()
                            .text_xs()
                            .text_color(theme::muted())
                            .child(size),
                    )
                    .child(
                        div()
                            .w(px(120.0))
                            .flex_none()
                            .text_xs()
                            .text_color(theme::muted())
                            .child(modified_text(entry.modified)),
                    )
                    .into_any_element(),
            );
        }
        rows
    }

    /// What dragging the row at `index` carries: the whole selection when
    /// the row is selected, otherwise only that row. `selection` keeps the
    /// selected names for the other rows of the same render.
    fn dragged_at(
        &self,
        side: Side,
        index: usize,
        selection: &mut Option<Arc<[String]>>,
    ) -> Option<DraggedEntries> {
        let pane = self.pane(side);
        let source = match side {
            Side::Local => Source::Local(self.local_dir.clone()?),
            Side::Remote => Source::Remote(self.remote_dir.clone()?),
        };
        let names = if pane.is_selected(index) {
            Arc::clone(
                selection.get_or_insert_with(|| pane.selection().iter().map(|e| e.name.clone()).collect()),
            )
        } else {
            Arc::from([pane.entries().get(index)?.name.clone()])
        };
        Some(DraggedEntries {
            session: self.session,
            source,
            names,
        })
    }

    fn render_pane(&self, side: Side, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        let key = side.key();
        let id = |name: &str| SharedString::from(format!("{key}-{name}"));
        let pane = self.pane(side);
        let has_selection = !pane.selection().is_empty();
        let connected = self.connected();
        let (title, loading) = match side {
            Side::Local => (t("This computer"), self.local_loading),
            Side::Remote => (t("Server"), self.remote_loading),
        };

        let mut header = div()
            .flex()
            .flex_row()
            .items_center()
            .gap_2()
            .px_2()
            .h(px(32.0))
            .flex_none()
            .child(
                div()
                    .text_sm()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .child(title),
            );
        if side == Side::Remote && self.plain_ftp {
            header = header.child(
                div()
                    .id("explorer-not-encrypted")
                    .debug_selector(|| "explorer-not-encrypted".into())
                    .px_2()
                    .rounded_sm()
                    .bg(theme::danger_soft())
                    .border_1()
                    .border_color(theme::danger())
                    .text_xs()
                    .child(t("Not encrypted"))
                    .tooltip(tooltip(t(
                        "Plain FTP: the password and the files travel in clear text.",
                    ))),
            );
        }
        header = header.child(div().text_xs().text_color(theme::muted()).child(if loading {
            t("loading…")
        } else {
            ""
        }));

        let mut path = div()
            .id(id("path"))
            .flex()
            .flex_row()
            .items_center()
            .gap_1()
            .px_2()
            .h(px(28.0))
            .flex_none()
            .overflow_x_scroll();
        for (index, label) in self.crumbs(side).into_iter().enumerate() {
            path = path.child(
                div()
                    .id(SharedString::from(format!("{key}-crumb-{index}")))
                    .flex_none()
                    .px_1()
                    .rounded_sm()
                    .text_xs()
                    .text_color(theme::muted())
                    .cursor_pointer()
                    .hover(|s| s.bg(theme::surface()).text_color(theme::text()))
                    .child(label)
                    .on_click(cx.listener(move |this, _, _, cx| this.open_crumb(side, index, cx))),
            );
        }

        let mut tools =
            div()
                .flex()
                .flex_row()
                .flex_wrap()
                .gap_1()
                .px_2()
                .pb_1()
                .flex_none()
                .child(
                    small_button(id("up"), t("Up"))
                        .on_click(cx.listener(move |this, _, _, cx| this.up(side, cx))),
                )
                .child(
                    small_button(id("refresh"), t("Refresh"))
                        .on_click(cx.listener(move |this, _, _, cx| this.refresh(side, cx))),
                )
                .child(small_button(id("new-folder"), t("New folder")).on_click(
                    cx.listener(move |this, _, window, cx| this.start_new_folder(side, window, cx)),
                ));
        let enabled = |b: gpui::Stateful<gpui::Div>, on: bool| if on { b } else { b.opacity(0.5) };
        tools = match side {
            Side::Local => tools.child(enabled(
                small_button("local-upload", t("Upload →"))
                    .tooltip(tooltip(t("Upload the selection to the server folder")))
                    .on_click(cx.listener(|this, _, _, cx| this.upload_selected(cx))),
                has_selection && connected,
            )),
            Side::Remote => {
                let one = pane.selection().len() == 1;
                tools
                    .child(enabled(
                        small_button("remote-download", t("← Download"))
                            .tooltip(tooltip(t("Download the selection to the local folder")))
                            .on_click(cx.listener(|this, _, _, cx| this.download_selected(cx))),
                        has_selection && connected,
                    ))
                    .child(enabled(
                        small_button("remote-rename", t("Rename"))
                            .on_click(cx.listener(|this, _, window, cx| this.start_rename(window, cx))),
                        one && connected,
                    ))
                    .child(enabled(
                        small_button("remote-delete", t("Delete"))
                            .text_color(theme::danger())
                            .on_click(cx.listener(|this, _, _, cx| this.start_delete(cx))),
                        has_selection && connected,
                    ))
            }
        };

        let (sort, descending) = pane.sort();
        let column = |name: &'static str, label: &'static str, key: SortKey, width: Option<f32>| {
            let arrow = match (sort == key, descending) {
                (false, _) => "",
                (true, false) => " ▲",
                (true, true) => " ▼",
            };
            let cell = div()
                .id(id(name))
                .text_xs()
                .text_color(theme::muted())
                .cursor_pointer()
                .hover(|s| s.text_color(theme::text()))
                .child(format!("{label}{arrow}"))
                .on_click(cx.listener(move |this, _, _, cx| this.sort_by(side, key, cx)));
            match width {
                Some(w) => cell.w(px(w)).flex_none(),
                None => cell.flex_1(),
            }
        };
        let columns = div()
            .flex()
            .flex_row()
            .gap_2()
            .px_2()
            .h(px(22.0))
            .flex_none()
            .items_center()
            .border_b_1()
            .border_color(theme::border())
            .child(column("sort-name", t("Name"), SortKey::Name, None))
            .child(column("sort-size", t("Size"), SortKey::Size, Some(80.0)))
            .child(column(
                "sort-modified",
                t("Modified (UTC)"),
                SortKey::Modified,
                Some(120.0),
            ));

        let count = pane.entries().len();
        let body: gpui::AnyElement = if side == Side::Remote && !connected {
            let text = match &self.status {
                Some(status) if status.is_active() => format!("{}…", status_name(status)),
                _ => t("Not connected.").to_owned(),
            };
            centered_note(text)
        } else if count == 0 {
            centered_note(if loading { "" } else { t("Empty folder") }.to_owned())
        } else {
            uniform_list(
                id("list"),
                count,
                cx.processor(move |this, range: Range<usize>, _, cx| this.render_rows(side, range, cx)),
            )
            .flex_1()
            .into_any_element()
        };

        let hidden = (side == Side::Local && self.local_hidden > 0).then(|| {
            div().px_2().py_1().text_xs().text_color(theme::muted()).child(tn(
                "{count} entry with a name that cannot be transferred is not shown.",
                "{count} entries with names that cannot be transferred are not shown.",
                self.local_hidden,
                &[],
            ))
        });

        let session = self.session;
        let mut pane_div = div()
            .id(id("pane"))
            .debug_selector(move || format!("explorer-{key}-pane"))
            .flex()
            .flex_col()
            .flex_1()
            .min_w(px(0.0))
            .h_full()
            .drag_over::<DraggedEntries>(move |style, dragged, _, _| {
                if dragged.from() != side && dragged.session == session {
                    style.bg(theme::accent_soft())
                } else {
                    style
                }
            })
            .on_drop(cx.listener(move |this, dragged: &DraggedEntries, _, cx| {
                this.drop_entries(dragged, side, cx);
            }))
            .child(header)
            .child(path)
            .child(tools)
            .child(columns)
            .child(div().flex().flex_col().flex_1().min_h(px(0.0)).child(body))
            .children(hidden);
        if side == Side::Remote {
            // Files dragged from the OS file manager are uploaded.
            pane_div = pane_div
                .drag_over::<ExternalPaths>(|style, _, _, _| style.bg(theme::accent_soft()))
                .on_drop(cx.listener(|this, paths: &ExternalPaths, _, cx| {
                    cx.stop_propagation();
                    this.upload(paths.paths().to_vec(), cx);
                }));
        }
        pane_div
    }

    fn render_queue(&self, cx: &mut Context<Self>) -> Option<gpui::Stateful<gpui::Div>> {
        let live = self.services.transfers_of(self.session);
        let count = live.len() + self.finished.len();
        if count == 0 {
            return None;
        }
        let header = div()
            .flex()
            .items_center()
            .justify_between()
            .h(px(24.0))
            .text_xs()
            .text_color(theme::muted())
            .child(tf("Transfers · {count} pending", &[("count", &live.len())]))
            .when(!self.finished.is_empty(), |row| {
                row.child(
                    small_button("explorer-clear-finished", t("Clear finished")).on_click(cx.listener(
                        |this, _, _, cx| {
                            this.finished.clear();
                            cx.notify();
                        },
                    )),
                )
            });
        let rows = uniform_list(
            "explorer-queue-rows",
            count,
            cx.processor(move |this, range: Range<usize>, _, cx| this.render_queue_rows(&live, range, cx)),
        )
        .h(px(ROW_HEIGHT * count.min(5) as f32));
        Some(
            div()
                .id("explorer-queue")
                .debug_selector(|| "explorer-queue".into())
                .flex()
                .flex_col()
                .overflow_hidden()
                .border_t_1()
                .border_color(theme::border())
                .px_2()
                .py(px(2.0))
                .child(header)
                .child(rows),
        )
    }

    fn render_queue_rows(
        &self,
        live: &[TransferInfo],
        range: Range<usize>,
        cx: &mut Context<Self>,
    ) -> Vec<gpui::Div> {
        let mut rows = Vec::with_capacity(range.len());
        for index in range {
            let Some(transfer) = live.get(index) else {
                if let Some((transfer, outcome)) = self.finished.get(index - live.len()) {
                    let (ok, text) = outcome_text(outcome);
                    rows.push(queue_row(
                        transfer,
                        text,
                        if ok { theme::muted() } else { theme::danger() },
                    ));
                }
                continue;
            };
            let id = transfer.id;
            let progress = match (transfer.state, transfer.total) {
                (TransferState::Queued, _) => t("queued").to_owned(),
                (TransferState::Running, Some(total)) => {
                    format!("{} / {}", human_size(transfer.done), human_size(total))
                }
                (TransferState::Running, None) => human_size(transfer.done),
            };
            rows.push(
                queue_row(transfer, progress, theme::muted()).child(
                    small_button(("explorer-cancel", id.0), t("Cancel"))
                        .debug_selector(move || format!("explorer-cancel-row-{index}"))
                        .on_click(cx.listener(move |this, _, _, cx| this.cancel_transfer(id, cx))),
                ),
            );
        }
        rows
    }

    #[cfg(test)]
    pub(crate) fn names(&self, side: Side) -> Vec<String> {
        self.pane(side).entries().iter().map(|e| e.name.clone()).collect()
    }

    #[cfg(test)]
    pub(crate) fn selected(&self, side: Side) -> Vec<String> {
        self.pane(side)
            .selection()
            .iter()
            .map(|e| e.name.clone())
            .collect()
    }

    #[cfg(test)]
    pub(crate) fn finished(&self) -> Vec<(String, TransferOutcome)> {
        self.finished
            .iter()
            .map(|(t, o)| (t.name.clone(), o.clone()))
            .collect()
    }

    #[cfg(test)]
    pub(crate) fn dragged(&self, side: Side, index: usize) -> DraggedEntries {
        self.dragged_at(side, index, &mut None).expect("a listed entry")
    }

    #[cfg(test)]
    pub(crate) fn dragged_names(dragged: &DraggedEntries) -> Vec<String> {
        dragged.names.to_vec()
    }

    #[cfg(test)]
    pub(crate) fn plain_ftp(&self) -> bool {
        self.plain_ftp
    }
}

/// A row of the queue: direction, name and `text` (progress or outcome).
fn queue_row(transfer: &TransferInfo, text: String, color: gpui::Rgba) -> gpui::Div {
    let arrow = match transfer.direction {
        TransferDirection::Upload => "↑",
        TransferDirection::Download => "↓",
    };
    div()
        .flex()
        .flex_row()
        .items_center()
        .gap_2()
        .h(px(ROW_HEIGHT))
        .text_xs()
        .child(div().flex_none().child(arrow))
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .truncate()
                .child(display_text(&transfer.name)),
        )
        .child(div().flex_none().text_color(color).child(text))
}

/// `(ok, text)` of a finished transfer.
fn outcome_text(outcome: &TransferOutcome) -> (bool, String) {
    match outcome {
        TransferOutcome::Done => (true, t("done").into()),
        TransferOutcome::Cancelled => (true, t("cancelled").into()),
        TransferOutcome::Failed(message) => (false, tf("failed: {message}", &[("message", message)])),
        TransferOutcome::Partial { skipped } => (
            false,
            tn(
                "partly done, {count} entry skipped",
                "partly done, {count} entries skipped",
                *skipped,
                &[],
            ),
        ),
    }
}

fn centered_note(text: String) -> gpui::AnyElement {
    div()
        .flex()
        .flex_1()
        .items_center()
        .justify_center()
        .text_sm()
        .text_color(theme::muted())
        .child(text)
        .into_any_element()
}

/// `YYYY-MM-DD HH:MM` in UTC, or nothing when unknown.
fn modified_text(modified: Option<i64>) -> String {
    modified
        .and_then(|secs| time::OffsetDateTime::from_unix_timestamp(secs).ok())
        .map(|t| {
            format!(
                "{:04}-{:02}-{:02} {:02}:{:02}",
                t.year(),
                u8::from(t.month()),
                t.day(),
                t.hour(),
                t.minute()
            )
        })
        .unwrap_or_default()
}

/// The folders of a remote path, from the root: `(label, path)`. Labels
/// are sanitized for display.
fn remote_crumbs(path: &str) -> Vec<(String, String)> {
    let mut crumbs = Vec::new();
    let mut target = String::new();
    if path.starts_with('/') {
        target.push('/');
        crumbs.push(("/".to_owned(), "/".to_owned()));
    }
    for part in path.split('/').filter(|p| !p.is_empty()) {
        if !target.is_empty() && !target.ends_with('/') {
            target.push('/');
        }
        target.push_str(part);
        crumbs.push((display_text(part), target.clone()));
    }
    crumbs
}

impl Focusable for FileExplorer {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for FileExplorer {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let edit = self.edit.clone().map(|edit| self.render_edit(&edit, cx));
        let queue = self.render_queue(cx);
        let message = self.message.clone().map(|(ok, text)| {
            div()
                .px_3()
                .py_1()
                .text_xs()
                .text_color(if ok { theme::muted() } else { theme::danger() })
                .child(text)
        });
        div()
            .track_focus(&self.focus_handle)
            .flex()
            .flex_col()
            .size_full()
            .bg(theme::background())
            .text_color(theme::text())
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_1()
                    .min_h(px(0.0))
                    .child(self.render_pane(Side::Local, cx))
                    .child(div().w(px(1.0)).h_full().bg(theme::border()))
                    .child(self.render_pane(Side::Remote, cx)),
            )
            .children(edit)
            .children(queue)
            .children(message)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_paths_become_clickable_folders() {
        assert_eq!(
            remote_crumbs("/home/user"),
            [
                ("/".to_owned(), "/".to_owned()),
                ("home".to_owned(), "/home".to_owned()),
                ("user".to_owned(), "/home/user".to_owned()),
            ]
        );
        assert_eq!(remote_crumbs("/"), [("/".to_owned(), "/".to_owned())]);
        let crumbs = remote_crumbs("C:/data\u{1b}[31m");
        assert_eq!(crumbs[0], ("C:".to_owned(), "C:".to_owned()));
        assert_eq!(crumbs[1].0, "data[31m", "control characters are not shown");
        assert_eq!(crumbs[1].1, "C:/data\u{1b}[31m");
    }

    #[test]
    fn dates_and_outcomes_are_readable() {
        assert_eq!(modified_text(Some(0)), "1970-01-01 00:00");
        assert_eq!(modified_text(None), "");
        assert_eq!(outcome_text(&TransferOutcome::Done), (true, "done".into()));
        assert_eq!(
            outcome_text(&TransferOutcome::Partial { skipped: 2 }),
            (false, "partly done, 2 entries skipped".into())
        );
    }
}
