//! File explorer sessions (ADR 0021): both panes, selection, delete
//! confirmation, the transfer queue, and the session lifecycle next to a
//! terminal of the same profile.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use application::TransferOutcome;
use domain::{ProfileId, SessionKind};
use gpui::Modifiers;
use protocol_api::files::{FsError, Listing, ProgressFn, RemoteEntry, join_remote};
use protocol_api::{BoxFuture, EngineFactory, FileSlot, RemoteFs, SessionSurface};
use session_manager::testing::{MockBehavior, MockFactory};
use tokio_util::sync::CancellationToken;

use super::*;
use crate::file_explorer::{FileExplorer, Side};
use crate::state::SessionView;

/// A flat in-memory server folder `/`. Downloads never end by themselves:
/// they wait for their cancellation.
#[derive(Default)]
struct FakeFs {
    /// Name → (is a folder, size).
    entries: Mutex<BTreeMap<String, (bool, u64)>>,
    removed: Mutex<Vec<String>>,
}

impl FakeFs {
    fn with(entries: &[(&str, bool)]) -> Arc<Self> {
        let fs = Self::default();
        fs.entries.lock().expect("entries").extend(
            entries
                .iter()
                .map(|(name, dir)| ((*name).to_owned(), (*dir, 100))),
        );
        Arc::new(fs)
    }

    fn names(&self) -> Vec<String> {
        self.entries.lock().expect("entries").keys().cloned().collect()
    }

    fn remove(&self, name: &str) -> Result<(), FsError> {
        self.entries
            .lock()
            .expect("entries")
            .remove(name)
            .ok_or(FsError::NotFound)?;
        self.removed.lock().expect("removed").push(name.to_owned());
        Ok(())
    }
}

impl RemoteFs for FakeFs {
    fn home(&self) -> BoxFuture<'_, Result<String, FsError>> {
        Box::pin(async { Ok("/".to_owned()) })
    }

    fn list<'a>(&'a self, path: &'a str) -> BoxFuture<'a, Result<Listing, FsError>> {
        Box::pin(async move {
            if path != "/" {
                return Err(FsError::NotFound);
            }
            let entries = self
                .entries
                .lock()
                .expect("entries")
                .iter()
                .map(|(name, (is_dir, size))| RemoteEntry {
                    name: name.clone(),
                    is_dir: *is_dir,
                    is_symlink: false,
                    size: *size,
                    modified: None,
                })
                .collect();
            Ok(Listing {
                path: "/".into(),
                entries,
                truncated: false,
            })
        })
    }

    fn download<'a>(
        &'a self,
        _: &'a str,
        _: &'a str,
        _: &'a Path,
        cancel: &'a CancellationToken,
        _: ProgressFn<'a>,
    ) -> BoxFuture<'a, Result<PathBuf, FsError>> {
        Box::pin(async move {
            cancel.cancelled().await;
            Err(FsError::Cancelled)
        })
    }

    fn upload<'a>(
        &'a self,
        local: &'a Path,
        remote_dir: &'a str,
        _: &'a CancellationToken,
        _: ProgressFn<'a>,
    ) -> BoxFuture<'a, Result<String, FsError>> {
        Box::pin(async move {
            let name = local
                .file_name()
                .and_then(|n| n.to_str())
                .ok_or(FsError::UnsafeName)?
                .to_owned();
            self.entries
                .lock()
                .expect("entries")
                .insert(name.clone(), (false, 1));
            join_remote(remote_dir, &name)
        })
    }

    fn create_dir<'a>(&'a self, dir: &'a str, name: &'a str) -> BoxFuture<'a, Result<String, FsError>> {
        Box::pin(async move {
            self.entries
                .lock()
                .expect("entries")
                .insert(name.to_owned(), (true, 0));
            join_remote(dir, name)
        })
    }

    fn rename<'a>(&'a self, dir: &'a str, _: &'a str, to: &'a str) -> BoxFuture<'a, Result<String, FsError>> {
        Box::pin(async move { join_remote(dir, to) })
    }

    fn remove_file<'a>(&'a self, _: &'a str, name: &'a str) -> BoxFuture<'a, Result<(), FsError>> {
        Box::pin(async move { self.remove(name) })
    }

    fn remove_empty_dir<'a>(&'a self, _: &'a str, name: &'a str) -> BoxFuture<'a, Result<(), FsError>> {
        Box::pin(async move { self.remove(name) })
    }
}

/// Opens a connected mock session of `profile` and shows it. A files
/// session gets `fs` as its file system.
pub(super) fn open_session(
    h: &Harness,
    cx: &mut VisualTestContext,
    profile: ProfileId,
    protocol: Protocol,
    fs: Option<Arc<dyn RemoteFs>>,
) -> SessionId {
    let session = open_hidden(h, cx, profile, protocol, fs);
    h.root.update(cx, |r, cx| r.activate(session, cx));
    cx.run_until_parked();
    session
}

/// Like [`open_session`], without showing it.
fn open_hidden(
    h: &Harness,
    cx: &mut VisualTestContext,
    profile: ProfileId,
    protocol: Protocol,
    fs: Option<Arc<dyn RemoteFs>>,
) -> SessionId {
    let factory = MockFactory::new(MockBehavior::Echo);
    let (kind, surface) = match fs {
        Some(fs) => {
            let files = FileSlot::new();
            files.set(fs);
            (SessionKind::Files, SessionSurface::Files { files })
        }
        None => (SessionKind::Terminal, factory.surface()),
    };
    let session = {
        let _guard = h.runtime.enter();
        h.services
            .sessions()
            .open(session_manager::OpenSession {
                profile_id: profile,
                title: "Server".into(),
                protocol,
                kind,
                surface,
                factory: Arc::clone(&factory) as Arc<dyn EngineFactory>,
            })
            .expect("open")
    };
    wait_status(h, cx, session, &SessionStatus::Connected);
    session
}

fn explorer(h: &Harness, cx: &mut VisualTestContext, session: SessionId) -> Entity<FileExplorer> {
    match h.state.read_with(cx, |s, _| s.existing_view(session)) {
        Some(SessionView::Files(view)) => view,
        _ => panic!("no file explorer for the session"),
    }
}

fn wait_names(cx: &mut VisualTestContext, explorer: &Entity<FileExplorer>, side: Side, expected: &[&str]) {
    wait_until(cx, "pane listed", |cx| {
        explorer.read_with(cx, |e, _| e.names(side) == expected)
    });
}

fn local_files(h: &Harness, names: &[&str]) {
    let dir = h.dir.join("downloads");
    std::fs::create_dir_all(&dir).expect("downloads");
    for name in names {
        std::fs::write(dir.join(name), b"local").expect("write");
    }
}

fn shift() -> Modifiers {
    Modifiers {
        shift: true,
        ..Default::default()
    }
}

#[gpui::test]
fn explorer_lists_both_panes_selects_and_confirms_the_delete_count(cx: &mut TestAppContext) {
    let (h, cx) = Harness::new(cx, "explorer-panes");
    cx.simulate_resize(size(px(1200.0), px(800.0)));
    local_files(&h, &["notes.txt", "photo.jpg"]);
    let fs = FakeFs::with(&[
        ("a.txt", false),
        ("b.txt", false),
        ("c.txt", false),
        ("docs", true),
    ]);
    let session = open_session(&h, cx, ProfileId::new(), Protocol::Ssh, Some(fs.clone()));
    let explorer = explorer(&h, cx, session);
    wait_names(cx, &explorer, Side::Local, &["notes.txt", "photo.jpg"]);
    wait_names(cx, &explorer, Side::Remote, &["docs", "a.txt", "b.txt", "c.txt"]);
    assert!(cx.debug_bounds("explorer-local-pane").is_some());
    assert!(cx.debug_bounds("explorer-remote-pane").is_some());
    assert!(cx.debug_bounds("explorer-not-encrypted").is_none());

    // The rows are drawn by the virtualized list; a click selects one.
    click_inside(cx, "explorer-remote-row-1");
    assert_eq!(explorer.read_with(cx, |e, _| e.selected(Side::Remote)), ["a.txt"]);
    explorer.update(cx, |e, cx| e.select(Side::Remote, 3, shift(), cx));
    assert_eq!(
        explorer.read_with(cx, |e, _| e.selected(Side::Remote)),
        ["a.txt", "b.txt", "c.txt"]
    );
    explorer.update(cx, |e, cx| {
        e.select(Side::Remote, 2, Modifiers::secondary_key(), cx)
    });
    assert_eq!(
        explorer.read_with(cx, |e, _| e.selected(Side::Remote)),
        ["a.txt", "c.txt"]
    );
    // Selecting on the server leaves the local pane alone.
    assert!(explorer.read_with(cx, |e, _| e.selected(Side::Local)).is_empty());

    // Changing the selection cancels a confirmation: it must delete what
    // it names.
    explorer.update(cx, |e, cx| e.start_delete(cx));
    explorer.update(cx, |e, cx| e.select(Side::Remote, 2, Modifiers::default(), cx));
    assert_eq!(explorer.read_with(cx, |e, _| e.delete_question()), None);
    explorer.update(cx, |e, cx| e.submit_edit(cx));
    cx.run_until_parked();
    assert!(fs.removed.lock().expect("removed").is_empty());
    explorer.update(cx, |e, cx| e.select(Side::Remote, 1, Modifiers::default(), cx));
    explorer.update(cx, |e, cx| {
        e.select(Side::Remote, 3, Modifiers::secondary_key(), cx)
    });

    explorer.update(cx, |e, cx| e.start_delete(cx));
    cx.run_until_parked();
    assert_eq!(
        explorer.read_with(cx, |e, _| e.delete_question()),
        Some("Delete 2 items?".to_owned())
    );
    assert!(cx.debug_bounds("explorer-edit").is_some());
    assert!(
        fs.removed.lock().expect("removed").is_empty(),
        "nothing before confirming"
    );
    explorer.update(cx, |e, cx| e.submit_edit(cx));
    wait_names(cx, &explorer, Side::Remote, &["docs", "b.txt"]);
    assert_eq!(*fs.removed.lock().expect("removed"), ["a.txt", "c.txt"]);
    assert_eq!(explorer.read_with(cx, |e, _| e.delete_question()), None);

    // A form opened while a deletion runs stays open when it ends.
    explorer.update(cx, |e, cx| e.select(Side::Remote, 1, Modifiers::default(), cx));
    explorer.update(cx, |e, cx| e.start_delete(cx));
    cx.update(|window, cx| {
        explorer.update(cx, |e, cx| {
            e.submit_edit(cx);
            e.start_new_folder(Side::Local, window, cx);
            e.submit_edit(cx);
        })
    });
    wait_names(cx, &explorer, Side::Remote, &["docs"]);
    cx.run_until_parked();
    assert!(cx.debug_bounds("explorer-edit").is_some(), "the new folder form");
    h.shutdown();
}

#[gpui::test]
fn explorer_keeps_the_folder_being_opened_and_the_folder_dragged_from(cx: &mut TestAppContext) {
    let (h, cx) = Harness::new(cx, "explorer-folders");
    local_files(&h, &["notes.txt"]);
    std::fs::create_dir_all(h.dir.join("downloads").join("sub")).expect("sub");
    let fs = FakeFs::with(&[]);
    let session = open_session(&h, cx, ProfileId::new(), Protocol::Ssh, Some(fs.clone()));
    let explorer = explorer(&h, cx, session);
    wait_names(cx, &explorer, Side::Local, &["sub", "notes.txt"]);
    let dragged = explorer.read_with(cx, |e, _| e.dragged(Side::Local, 1));
    // An unselected entry drags alone.
    assert_eq!(FileExplorer::dragged_names(&dragged), ["notes.txt"]);

    // A refresh (a transfer ended) while a folder opens lists that folder.
    explorer.update(cx, |e, cx| {
        e.open_entry(Side::Local, 0, cx);
        e.refresh(Side::Local, cx);
    });
    wait_names(cx, &explorer, Side::Local, &[]);
    cx.run_until_parked();
    assert!(explorer.read_with(cx, |e, _| e.names(Side::Local)).is_empty());

    // The drop uploads from the folder of the drag, not the one shown.
    explorer.update(cx, |e, cx| e.drop_entries(&dragged, Side::Remote, cx));
    wait_until(cx, "upload done", |cx| {
        explorer.read_with(cx, |e, _| !e.finished().is_empty())
    });
    assert_eq!(
        explorer.read_with(cx, |e, _| e.finished()),
        [("notes.txt".to_owned(), TransferOutcome::Done)]
    );
    assert_eq!(fs.names(), ["notes.txt"]);
    h.shutdown();
}

#[gpui::test]
fn explorer_queues_transfers_dragged_between_panes_and_cancels_them(cx: &mut TestAppContext) {
    let (h, cx) = Harness::new(cx, "explorer-queue");
    cx.simulate_resize(size(px(1200.0), px(800.0)));
    local_files(&h, &["notes.txt"]);
    let fs = FakeFs::with(&[("big.bin", false)]);
    let session = open_session(&h, cx, ProfileId::new(), Protocol::Ssh, Some(fs.clone()));
    let explorer = explorer(&h, cx, session);
    wait_names(cx, &explorer, Side::Local, &["notes.txt"]);
    wait_names(cx, &explorer, Side::Remote, &["big.bin"]);

    // Server → this computer: the download waits until it is cancelled.
    explorer.update(cx, |e, cx| {
        let dragged = e.dragged(Side::Remote, 0);
        e.drop_entries(&dragged, Side::Remote, cx);
        assert!(h.services.transfers_of(session).is_empty(), "same pane: nothing");
        e.drop_entries(&dragged, Side::Local, cx);
    });
    let services = h.services.clone();
    wait_until(cx, "download queued", |_| {
        services.transfers_of(session).len() == 1
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("explorer-queue").is_some());
    let id = h.services.transfers_of(session)[0].id;
    explorer.update(cx, |e, cx| e.cancel_transfer(id, cx));
    wait_until(cx, "download cancelled", |cx| {
        explorer.read_with(cx, |e, _| e.finished()) == [("big.bin".to_owned(), TransferOutcome::Cancelled)]
    });
    assert!(h.services.transfers_of(session).is_empty());

    // This computer → server.
    explorer.update(cx, |e, cx| {
        let dragged = e.dragged(Side::Local, 0);
        e.drop_entries(&dragged, Side::Remote, cx);
    });
    wait_until(cx, "upload done", |cx| {
        explorer.read_with(cx, |e, _| e.finished().len() == 2)
    });
    assert_eq!(
        explorer.read_with(cx, |e, _| e.finished()[0].clone()),
        ("notes.txt".to_owned(), TransferOutcome::Done)
    );
    assert_eq!(fs.names(), ["big.bin", "notes.txt"]);
    // The server folder is listed again once the upload is done.
    wait_names(cx, &explorer, Side::Remote, &["big.bin", "notes.txt"]);
    // The global overlay does not repeat the explorer's queue.
    assert!(h.state.read_with(cx, |s, _| s.transfers.is_empty()));
    h.shutdown();
}

#[gpui::test]
fn scrolling_a_full_transfer_queue_reaches_the_last_cancel_button(cx: &mut TestAppContext) {
    let (h, cx) = Harness::new(cx, "explorer-long-queue");
    cx.simulate_resize(size(px(1200.0), px(800.0)));
    local_files(&h, &["local.txt"]);
    let fs = Arc::new(FakeFs::default());
    let names: Vec<_> = (0..1000).map(|i| format!("file-{i:03}.txt")).collect();
    fs.entries
        .lock()
        .unwrap()
        .extend(names.iter().map(|name| (name.clone(), (false, 100))));
    let id = open_session(&h, cx, ProfileId::new(), Protocol::Ssh, Some(fs));
    let explorer = explorer(&h, cx, id);
    wait_names(cx, &explorer, Side::Local, &["local.txt"]);
    explorer.update(cx, |e, cx| e.download("/".into(), names, cx));
    wait_until(cx, "first transfer row", |cx| {
        cx.debug_bounds("explorer-cancel-row-0").is_some()
    });
    assert_eq!(h.services.transfers_of(id).len(), 1000);
    assert!(cx.debug_bounds("explorer-cancel-row-999").is_none());
    let position = cx.debug_bounds("explorer-queue").unwrap().center();
    cx.simulate_event(gpui::ScrollWheelEvent {
        position,
        delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), px(-30000.))),
        ..Default::default()
    });
    cx.run_until_parked();
    click_inside(cx, "explorer-cancel-row-999");
    wait_until(cx, "last transfer cancelled", |cx| {
        explorer.read_with(cx, |e, _| e.finished()) == [("file-999.txt".into(), TransferOutcome::Cancelled)]
    });
    assert_eq!(h.services.transfers_of(id).len(), 999);
    h.shutdown();
}

#[gpui::test]
fn explorer_session_lives_beside_the_terminal_of_its_profile(cx: &mut TestAppContext) {
    let (h, cx) = Harness::new(cx, "explorer-lifecycle");
    let profile = h.add_profile(cx, "Server", "server.example.test", &[], None);
    let terminal = open_session(&h, cx, profile.id, Protocol::Ssh, None);
    let fs = FakeFs::with(&[("big.bin", false)]);
    let files = open_session(&h, cx, profile.id, Protocol::Ssh, Some(fs));
    let explorer = explorer(&h, cx, files);
    wait_names(cx, &explorer, Side::Remote, &["big.bin"]);
    explorer.update(cx, |e, cx| e.download("/".into(), vec!["big.bin".into()], cx));
    let services = h.services.clone();
    wait_until(cx, "download queued", |_| services.transfers_of(files).len() == 1);

    // "Open" and "Connect" of the profile lead to its terminal.
    let main = h
        .state
        .read_with(cx, |s, _| s.profile_session(profile.id).map(|i| i.snapshot.id));
    assert_eq!(main, Some(terminal));

    // Hiding, detaching and moving the explorer keep its session and its
    // transfer.
    h.root.update(cx, |r, cx| r.activate(terminal, cx));
    cx.run_until_parked();
    h.root.update(cx, |r, cx| r.detach(terminal, cx));
    h.root.update(cx, |r, cx| r.activate(files, cx));
    // A window showing only the explorer of an SSH profile saves nothing.
    assert!(h.root.read_with(cx, |r, cx| r.tab_profiles(cx)).is_empty());
    h.root.update(cx, |r, cx| r.detach(files, cx));
    cx.run_until_parked();
    let other = h.state.update(cx, |s, _| s.workspace.add_window());
    h.state.update(cx, |s, _| s.workspace.move_tab(files, other));
    cx.run_until_parked();
    assert!(h.sessions_alive(&[terminal, files]));
    assert_eq!(h.services.transfers_of(files).len(), 1);

    // Closing the explorer's session leaves the terminal alone.
    h.state.update(cx, |s, cx| s.close_session(files, cx));
    wait_until(cx, "explorer closed", |cx| {
        h.state.read_with(cx, |s, _| s.session(files).is_none())
    });
    assert!(h.sessions_alive(&[terminal]));
    assert!(h.services.transfers_of(files).is_empty(), "its transfers stop");
    h.shutdown();
}

#[gpui::test]
fn open_file_explorer_opens_a_files_tab_and_connect_still_opens_the_terminal(cx: &mut TestAppContext) {
    let (h, cx) = Harness::new(cx, "explorer-open");
    let profile = h.add_closed_profile(cx, "Closed", "saved-test-secret");
    let kinds = |h: &Harness, cx: &mut VisualTestContext| {
        h.state.read_with(cx, |s, _| {
            s.sessions
                .iter()
                .map(|i| (i.snapshot.id, i.snapshot.kind))
                .collect::<Vec<_>>()
        })
    };
    h.root
        .update(cx, |r, cx| r.open_file_explorer(profile.clone(), cx));
    wait_until(cx, "explorer session", |cx| kinds(&h, cx).len() == 1);
    let (files, kind) = kinds(&h, cx)[0];
    assert_eq!(kind, SessionKind::Files);
    assert_eq!(h.active_tab(cx), Some(files));
    cx.run_until_parked();
    assert!(matches!(
        h.state.read_with(cx, |s, _| s.existing_view(files)),
        Some(SessionView::Files(_))
    ));

    // The profile has no terminal yet: Connect opens one.
    assert!(
        h.state
            .read_with(cx, |s, _| s.profile_session(profile.id).is_none())
    );
    h.root.update(cx, |r, cx| r.connect(profile.clone(), cx));
    wait_until(cx, "terminal session", |cx| kinds(&h, cx).len() == 2);
    let (terminal, kind) = kinds(&h, cx)[1];
    assert_eq!(kind, SessionKind::Terminal);

    // The explorer is reused, not opened twice.
    h.root
        .update(cx, |r, cx| r.open_file_explorer(profile.clone(), cx));
    cx.run_until_parked();
    assert_eq!(kinds(&h, cx).len(), 2);
    assert_eq!(h.active_tab(cx), Some(files));
    assert!(h.sessions_alive(&[files, terminal]));
    h.shutdown();
}

#[gpui::test]
fn plain_ftp_explorer_says_it_is_not_encrypted(cx: &mut TestAppContext) {
    use domain::{FtpOptions, FtpSecurity};

    let (h, cx) = Harness::new(cx, "explorer-plain-ftp");
    cx.simulate_resize(size(px(1200.0), px(800.0)));
    let mut draft = ProfileDraft::new(Protocol::Ftp);
    draft.name = "Files".into();
    draft.host = "ftp.example.test".into();
    draft.username = "tester".into();
    draft.options = ConnectionOptions::Ftp(FtpOptions {
        security: FtpSecurity::Plain,
        ..FtpOptions::default()
    });
    let profile = h
        .runtime
        .block_on(h.services.save_profile(None, draft, SecretUpdate::Keep))
        .expect("save profile");
    h.reload(cx);
    let session = open_hidden(&h, cx, profile.id, Protocol::Ftp, Some(FakeFs::with(&[])));
    // The explorer is the main (only) session of an FTP profile.
    let main = h
        .state
        .read_with(cx, |s, _| s.profile_session(profile.id).map(|i| i.snapshot.id));
    assert_eq!(main, Some(session));

    // The profile is deleted before the tab is first shown: the running
    // session still sends everything in clear text.
    assert!(h.state.read_with(cx, |s, _| s.existing_view(session)).is_none());
    h.runtime
        .block_on(h.services.delete_profile(profile.id))
        .expect("delete profile");
    h.reload(cx);
    h.root.update(cx, |r, cx| r.activate(session, cx));
    cx.run_until_parked();
    let explorer = explorer(&h, cx, session);
    assert!(explorer.read_with(cx, |e, _| e.plain_ftp()));
    assert!(cx.debug_bounds("explorer-not-encrypted").is_some());
    h.shutdown();
}
