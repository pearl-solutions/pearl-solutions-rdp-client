use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::AtomicUsize;

use protocol_api::BoxFuture;
use protocol_api::files::{Listing, ProgressFn, create_free_local_file, join_remote};
use tokio::sync::Semaphore;

use super::*;

const WAIT: Duration = Duration::from_secs(10);

/// A remote node of the in-memory file system.
#[derive(Clone)]
enum Node {
    Dir,
    File(Vec<u8>),
    Link,
}

/// In-memory [`RemoteFs`]. When gated, every file transfer waits for a
/// permit (or its cancellation) before it runs.
struct MockFs {
    nodes: Mutex<BTreeMap<String, Node>>,
    gate: Option<Arc<Semaphore>>,
    /// Bytes per progress report of a download.
    chunk: usize,
    in_flight: AtomicUsize,
    max_in_flight: AtomicUsize,
    /// Names of the file transfers, in start order.
    started: Mutex<Vec<String>>,
}

/// Decrements the in-flight count, even when the transfer is dropped.
struct InFlight<'a>(&'a AtomicUsize);

impl Drop for InFlight<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

impl MockFs {
    fn new(nodes: &[(&str, Node)], gate: Option<Arc<Semaphore>>) -> Arc<Self> {
        let mut map: BTreeMap<String, Node> =
            nodes.iter().map(|(p, n)| ((*p).to_owned(), n.clone())).collect();
        map.insert("/".to_owned(), Node::Dir);
        Arc::new(Self {
            nodes: Mutex::new(map),
            gate,
            chunk: usize::MAX,
            in_flight: AtomicUsize::new(0),
            max_in_flight: AtomicUsize::new(0),
            started: Mutex::new(Vec::new()),
        })
    }

    fn nodes(&self) -> MutexGuard<'_, BTreeMap<String, Node>> {
        self.nodes.lock().expect("nodes")
    }

    fn started(&self) -> Vec<String> {
        self.started.lock().expect("started").clone()
    }

    /// Records the start, then waits for the gate.
    async fn begin<'a>(&'a self, name: &str, cancel: &CancellationToken) -> Result<InFlight<'a>, FsError> {
        self.started.lock().expect("started").push(name.to_owned());
        let now = self.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
        self.max_in_flight.fetch_max(now, Ordering::SeqCst);
        let guard = InFlight(&self.in_flight);
        if let Some(gate) = &self.gate {
            tokio::select! {
                permit = gate.acquire() => permit.expect("gate").forget(),
                () = cancel.cancelled() => return Err(FsError::Cancelled),
            }
        }
        Ok(guard)
    }
}

impl RemoteFs for MockFs {
    fn home(&self) -> BoxFuture<'_, Result<String, FsError>> {
        Box::pin(async { Ok("/".to_owned()) })
    }

    fn list<'a>(&'a self, path: &'a str) -> BoxFuture<'a, Result<Listing, FsError>> {
        Box::pin(async move {
            let nodes = self.nodes();
            if !matches!(nodes.get(path), Some(Node::Dir)) {
                return Err(FsError::NotFound);
            }
            let prefix = if path == "/" {
                "/".to_owned()
            } else {
                format!("{path}/")
            };
            let mut entries: Vec<RemoteEntry> = nodes
                .iter()
                .filter_map(|(p, node)| {
                    let name = p.strip_prefix(&prefix)?;
                    (!name.is_empty() && !name.contains('/')).then(|| RemoteEntry {
                        name: name.to_owned(),
                        is_dir: matches!(node, Node::Dir),
                        is_symlink: matches!(node, Node::Link),
                        size: match node {
                            Node::File(data) => data.len() as u64,
                            _ => 0,
                        },
                        modified: None,
                    })
                })
                .collect();
            entries.sort_by(|a, b| b.is_dir.cmp(&a.is_dir).then_with(|| a.name.cmp(&b.name)));
            Ok(Listing {
                path: path.to_owned(),
                entries,
                truncated: false,
            })
        })
    }

    fn download<'a>(
        &'a self,
        remote_dir: &'a str,
        name: &'a str,
        local_dir: &'a Path,
        cancel: &'a CancellationToken,
        progress: ProgressFn<'a>,
    ) -> BoxFuture<'a, Result<PathBuf, FsError>> {
        Box::pin(async move {
            let _guard = self.begin(name, cancel).await?;
            let path = join_remote(remote_dir, name)?;
            let node = self.nodes().get(&path).cloned();
            let data = match node {
                Some(Node::File(data)) => data,
                Some(_) => return Err(FsError::WrongType),
                None => return Err(FsError::NotFound),
            };
            let total = data.len() as u64;
            let mut done = 0usize;
            while done < data.len() {
                done = done.saturating_add(self.chunk).min(data.len());
                progress(TransferProgress {
                    done: done as u64,
                    total: Some(total),
                });
            }
            let target = create_free_local_file(local_dir, name)?;
            std::fs::write(&target, &data).map_err(|e| FsError::local(&e))?;
            Ok(target)
        })
    }

    fn upload<'a>(
        &'a self,
        local: &'a Path,
        remote_dir: &'a str,
        cancel: &'a CancellationToken,
        progress: ProgressFn<'a>,
    ) -> BoxFuture<'a, Result<String, FsError>> {
        Box::pin(async move {
            let name = local
                .file_name()
                .and_then(|n| n.to_str())
                .ok_or(FsError::UnsafeName)?
                .to_owned();
            let _guard = self.begin(&name, cancel).await?;
            let path = join_remote(remote_dir, &name)?;
            if self.nodes().contains_key(&path) {
                return Err(FsError::AlreadyExists);
            }
            let data = std::fs::read(local).map_err(|e| FsError::local(&e))?;
            progress(TransferProgress {
                done: data.len() as u64,
                total: Some(data.len() as u64),
            });
            self.nodes().insert(path.clone(), Node::File(data));
            Ok(path)
        })
    }

    fn create_dir<'a>(&'a self, dir: &'a str, name: &'a str) -> BoxFuture<'a, Result<String, FsError>> {
        Box::pin(async move {
            let path = join_remote(dir, name)?;
            let mut nodes = self.nodes();
            if nodes.contains_key(&path) {
                return Err(FsError::AlreadyExists);
            }
            nodes.insert(path.clone(), Node::Dir);
            Ok(path)
        })
    }

    fn rename<'a>(&'a self, _: &'a str, _: &'a str, _: &'a str) -> BoxFuture<'a, Result<String, FsError>> {
        Box::pin(async { Err(FsError::Protocol("unsupported".into())) })
    }

    fn remove_file<'a>(&'a self, _: &'a str, _: &'a str) -> BoxFuture<'a, Result<(), FsError>> {
        Box::pin(async { Err(FsError::Protocol("unsupported".into())) })
    }

    fn remove_empty_dir<'a>(&'a self, _: &'a str, _: &'a str) -> BoxFuture<'a, Result<(), FsError>> {
        Box::pin(async { Err(FsError::Protocol("unsupported".into())) })
    }
}

fn file(data: &str) -> Node {
    Node::File(data.as_bytes().to_vec())
}

fn queues_with(limits: TreeLimits, interval: Duration) -> (TransferQueues, mpsc::Receiver<AppEvent>) {
    let (tx, rx) = mpsc::channel(4096);
    let queues =
        TransferQueues::with_limits(tx, CancellationToken::new(), Handle::current(), limits, interval);
    (queues, rx)
}

fn queues() -> (TransferQueues, mpsc::Receiver<AppEvent>) {
    queues_with(TreeLimits::default(), PROGRESS_INTERVAL)
}

fn download(fs: &MockFs, path: &str, local_dir: &Path) -> NewTransfer {
    let (dir, name) = path.rsplit_once('/').expect("path");
    let dir = if dir.is_empty() { "/" } else { dir };
    let node = fs.nodes().get(path).cloned().expect("node");
    let entry = RemoteEntry {
        name: name.to_owned(),
        is_dir: matches!(node, Node::Dir),
        is_symlink: matches!(node, Node::Link),
        size: match &node {
            Node::File(data) => data.len() as u64,
            _ => 0,
        },
        modified: None,
    };
    NewTransfer {
        name: name.to_owned(),
        is_dir: entry.is_dir,
        total: None,
        job: TransferJob::Download {
            remote_dir: dir.to_owned(),
            entry,
            local_dir: local_dir.to_path_buf(),
        },
    }
}

fn upload(local: &Path, remote_dir: &str) -> NewTransfer {
    NewTransfer {
        name: local.file_name().expect("name").to_string_lossy().into_owned(),
        is_dir: local.is_dir(),
        total: None,
        job: TransferJob::Upload {
            local: local.to_path_buf(),
            remote_dir: remote_dir.to_owned(),
        },
    }
}

/// Waits for `count` finished events and returns their outcomes, in the
/// order received. Panics if a transfer finishes twice or before it was
/// queued.
async fn finished(
    rx: &mut mpsc::Receiver<AppEvent>,
    queued: &mut Vec<TransferId>,
    count: usize,
) -> Vec<(TransferId, TransferOutcome)> {
    let mut out = Vec::new();
    tokio::time::timeout(WAIT, async {
        while out.len() < count {
            match rx.recv().await.expect("events") {
                AppEvent::TransferQueued { transfers, .. } => queued.extend(transfers.iter().map(|t| t.id)),
                AppEvent::TransferFinished { id, outcome, .. } => {
                    assert!(queued.contains(&id), "finished before queued");
                    assert!(out.iter().all(|(got, _)| *got != id), "finished twice");
                    out.push((id, outcome));
                }
                _ => {}
            }
        }
    })
    .await
    .expect("transfers finish in time");
    out
}

async fn wait_until(what: impl Fn() -> bool) {
    tokio::time::timeout(WAIT, async {
        while !what() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("condition in time");
}

fn outcome_of(results: &[(TransferId, TransferOutcome)], id: TransferId) -> TransferOutcome {
    results
        .iter()
        .find(|(got, _)| *got == id)
        .map(|(_, outcome)| outcome.clone())
        .expect("outcome")
}

#[tokio::test]
async fn transfers_run_in_queue_order_two_at_a_time() {
    let gate = Arc::new(Semaphore::new(0));
    let fs = MockFs::new(
        &[
            ("/f0", file("zero")),
            ("/f1", file("one")),
            ("/f2", file("two")),
            ("/f3", file("three")),
            ("/f4", file("four")),
        ],
        Some(Arc::clone(&gate)),
    );
    let local = tempfile::tempdir().expect("tempdir");
    let (queues, mut rx) = queues();
    let session = SessionId::new();
    let transfers = (0..5)
        .map(|i| download(&fs, &format!("/f{i}"), local.path()))
        .collect();
    let ids = queues
        .enqueue(session, fs.clone(), 2, transfers)
        .await
        .expect("queued");
    assert_eq!(ids.len(), 5);

    let Some(AppEvent::TransferQueued {
        session: got,
        transfers,
    }) = rx.recv().await
    else {
        panic!("queued event first");
    };
    assert_eq!(got, session);
    assert_eq!(transfers.iter().map(|t| t.id).collect::<Vec<_>>(), ids);
    assert_eq!(
        transfers.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(),
        ["f0", "f1", "f2", "f3", "f4"]
    );
    assert!(
        transfers
            .iter()
            .all(|t| t.state == TransferState::Queued && t.direction == TransferDirection::Download)
    );
    assert!(!format!("{transfers:?}").contains("name"), "Debug hides names");
    let mut queued = ids.clone();

    wait_until(|| fs.in_flight.load(Ordering::SeqCst) == 2).await;
    let snapshot = queues.of(session);
    let states: Vec<_> = snapshot.iter().map(|t| (t.id, t.state)).collect();
    assert_eq!(
        states,
        [
            (ids[0], TransferState::Running),
            (ids[1], TransferState::Running),
            (ids[2], TransferState::Queued),
            (ids[3], TransferState::Queued),
            (ids[4], TransferState::Queued),
        ]
    );

    // One permit at a time: each end starts the next queued transfer.
    let mut results = Vec::new();
    for _ in 0..5 {
        gate.add_permits(1);
        results.extend(finished(&mut rx, &mut queued, 1).await);
    }
    assert!(results.iter().all(|(_, o)| *o == TransferOutcome::Done));
    assert_eq!(fs.started(), ["f0", "f1", "f2", "f3", "f4"]);
    assert_eq!(fs.max_in_flight.load(Ordering::SeqCst), 2);
    assert_eq!(std::fs::read(local.path().join("f3")).expect("f3"), b"three");
    assert!(queues.of(session).is_empty());
}

#[tokio::test]
async fn one_transfer_can_be_cancelled_queued_or_running() {
    let gate = Arc::new(Semaphore::new(0));
    let fs = MockFs::new(
        &[("/a", file("a")), ("/b", file("b")), ("/c", file("c"))],
        Some(Arc::clone(&gate)),
    );
    let local = tempfile::tempdir().expect("tempdir");
    let (queues, mut rx) = queues();
    let session = SessionId::new();
    let transfers = ["/a", "/b", "/c"]
        .iter()
        .map(|p| download(&fs, p, local.path()))
        .collect();
    let ids = queues
        .enqueue(session, fs.clone(), 1, transfers)
        .await
        .expect("queued");
    let mut queued = Vec::new();
    wait_until(|| fs.in_flight.load(Ordering::SeqCst) == 1).await;

    // Queued: ends at once and never starts.
    assert!(queues.cancel(ids[1]).await);
    let results = finished(&mut rx, &mut queued, 1).await;
    assert_eq!(results, [(ids[1], TransferOutcome::Cancelled)]);
    // Running: stops, and the next one starts.
    assert!(queues.cancel(ids[0]).await);
    let results = finished(&mut rx, &mut queued, 1).await;
    assert_eq!(results, [(ids[0], TransferOutcome::Cancelled)]);
    gate.add_permits(1);
    let results = finished(&mut rx, &mut queued, 1).await;
    assert_eq!(results, [(ids[2], TransferOutcome::Done)]);

    assert_eq!(fs.started(), ["a", "c"]);
    assert!(!local.path().join("a").exists());
    assert!(!local.path().join("b").exists());
    assert!(local.path().join("c").exists());
    assert!(!queues.cancel(ids[2]).await, "already finished");
    assert!(!queues.cancel(TransferId(u64::MAX)).await, "unknown");
}

#[tokio::test]
async fn cancelling_a_session_cancels_only_its_transfers() {
    let gate = Arc::new(Semaphore::new(0));
    let fs = MockFs::new(&[("/f", file("data"))], Some(Arc::clone(&gate)));
    let local = tempfile::tempdir().expect("tempdir");
    let (queues, mut rx) = queues();
    let closed = SessionId::new();
    let other = SessionId::new();
    let mut queued = Vec::new();
    let closed_ids = queues
        .enqueue(
            closed,
            fs.clone(),
            2,
            (0..4).map(|_| download(&fs, "/f", local.path())).collect(),
        )
        .await
        .expect("queued");
    let other_ids = queues
        .enqueue(other, fs.clone(), 2, vec![download(&fs, "/f", local.path())])
        .await
        .expect("queued");
    wait_until(|| fs.in_flight.load(Ordering::SeqCst) == 3).await;

    queues.cancel_session(closed).await;
    let results = finished(&mut rx, &mut queued, 4).await;
    for id in &closed_ids {
        assert_eq!(outcome_of(&results, *id), TransferOutcome::Cancelled);
    }
    assert!(queues.of(closed).is_empty());
    assert_eq!(queues.of(other).len(), 1);

    // The other session goes on.
    gate.add_permits(1);
    let results = finished(&mut rx, &mut queued, 1).await;
    assert_eq!(results, [(other_ids[0], TransferOutcome::Done)]);

    // A later transfer of the cancelled session gets a new queue.
    let again = queues
        .enqueue(closed, fs.clone(), 2, vec![download(&fs, "/f", local.path())])
        .await
        .expect("queued");
    gate.add_permits(1);
    let results = finished(&mut rx, &mut queued, 1).await;
    assert_eq!(results, [(again[0], TransferOutcome::Done)]);
    // Never overwritten: the same file was saved under two free names.
    assert!(local.path().join("f").exists());
    assert!(local.path().join("f (1)").exists());
}

#[tokio::test]
async fn shutdown_cancels_every_transfer() {
    let gate = Arc::new(Semaphore::new(0));
    let fs = MockFs::new(&[("/f", file("data"))], Some(gate));
    let local = tempfile::tempdir().expect("tempdir");
    let (tx, mut rx) = mpsc::channel(64);
    let shutdown = CancellationToken::new();
    let queues = TransferQueues::new(tx, shutdown.clone(), Handle::current());
    let ids = queues
        .enqueue(
            SessionId::new(),
            fs.clone(),
            2,
            vec![download(&fs, "/f", local.path())],
        )
        .await
        .expect("queued");
    wait_until(|| fs.in_flight.load(Ordering::SeqCst) == 1).await;
    shutdown.cancel();
    let results = finished(&mut rx, &mut Vec::new(), 1).await;
    assert_eq!(results, [(ids[0], TransferOutcome::Cancelled)]);
}

#[tokio::test]
async fn nothing_starts_after_shutdown() {
    let gate = Arc::new(Semaphore::new(0));
    let fs = MockFs::new(&[("/f", file("data"))], Some(gate));
    let local = tempfile::tempdir().expect("tempdir");
    let (tx, mut rx) = mpsc::channel(64);
    let shutdown = CancellationToken::new();
    let queues = TransferQueues::new(tx, shutdown.clone(), Handle::current());
    let session = SessionId::new();
    let ids = queues
        .enqueue(
            session,
            fs.clone(),
            1,
            (0..3).map(|_| download(&fs, "/f", local.path())).collect(),
        )
        .await
        .expect("queued");
    wait_until(|| fs.in_flight.load(Ordering::SeqCst) == 1).await;
    shutdown.cancel();
    let mut queued = Vec::new();
    let first = finished(&mut rx, &mut queued, 1).await;
    assert_eq!(first, [(ids[0], TransferOutcome::Cancelled)]);
    // The queued ones never start; closing the session reports them.
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(fs.started().len(), 1);
    queues.cancel_session(session).await;
    let rest = finished(&mut rx, &mut queued, 2).await;
    assert_eq!(
        rest,
        [
            (ids[1], TransferOutcome::Cancelled),
            (ids[2], TransferOutcome::Cancelled)
        ]
    );
    assert_eq!(fs.started().len(), 1);
}

#[tokio::test]
async fn a_full_queue_refuses_new_transfers_as_a_whole() {
    let gate = Arc::new(Semaphore::new(0));
    let fs = MockFs::new(&[("/f", file("data"))], Some(gate));
    let local = tempfile::tempdir().expect("tempdir");
    let (queues, mut rx) = queues();
    let session = SessionId::new();
    let many = |n: usize| {
        (0..n)
            .map(|_| download(&fs, "/f", local.path()))
            .collect::<Vec<_>>()
    };

    queues
        .enqueue(session, fs.clone(), 2, many(MAX_QUEUED_TRANSFERS - 1))
        .await
        .expect("queued");
    assert_eq!(
        queues.enqueue(session, fs.clone(), 2, many(2)).await,
        Err(QueueFull)
    );
    assert_eq!(queues.of(session).len(), MAX_QUEUED_TRANSFERS - 1);
    queues
        .enqueue(session, fs.clone(), 2, many(1))
        .await
        .expect("the last place");
    assert_eq!(
        queues.enqueue(session, fs.clone(), 2, many(1)).await,
        Err(QueueFull)
    );
    // Another session has its own queue.
    queues
        .enqueue(SessionId::new(), fs.clone(), 2, many(1))
        .await
        .expect("other session");

    queues.cancel_session(session).await;
    let mut queued = Vec::new();
    let results = finished(&mut rx, &mut queued, MAX_QUEUED_TRANSFERS).await;
    assert!(results.iter().all(|(_, o)| *o == TransferOutcome::Cancelled));
    assert!(queues.of(session).is_empty());
}

#[test]
fn progress_throttle_allows_one_event_per_interval() {
    let mut throttle = ProgressThrottle::new(Duration::from_millis(250));
    let t0 = Instant::now();
    let at = |ms: u64| t0 + Duration::from_millis(ms);
    assert!(throttle.should_emit(at(0)), "the first one is sent");
    assert!(!throttle.should_emit(at(100)));
    assert!(!throttle.should_emit(at(249)));
    assert!(throttle.should_emit(at(250)));
    assert!(!throttle.should_emit(at(300)));
    assert!(throttle.should_emit(at(600)));
    // A clock going back never panics.
    assert!(!throttle.should_emit(at(10)));
}

/// Progress events of one transfer, with the session they carry.
async fn progress_events(interval: Duration) -> (usize, SessionId, Vec<SessionId>) {
    let mut fs = MockFs::new(&[("/big", Node::File(vec![7; 1000]))], None);
    Arc::get_mut(&mut fs).expect("unique").chunk = 10;
    let local = tempfile::tempdir().expect("tempdir");
    let (queues, mut rx) = queues_with(TreeLimits::default(), interval);
    let session = SessionId::new();
    queues
        .enqueue(session, fs.clone(), 2, vec![download(&fs, "/big", local.path())])
        .await
        .expect("queued");
    let mut count = 0;
    let mut sessions = Vec::new();
    tokio::time::timeout(WAIT, async {
        loop {
            match rx.recv().await.expect("events") {
                AppEvent::TransferProgress {
                    session, done, total, ..
                } => {
                    assert!(total == Some(1000) && done <= 1000);
                    count += 1;
                    sessions.push(session);
                }
                AppEvent::TransferFinished { outcome, .. } => {
                    assert_eq!(outcome, TransferOutcome::Done);
                    break;
                }
                _ => {}
            }
        }
    })
    .await
    .expect("finished");
    (count, session, sessions)
}

#[tokio::test]
async fn progress_events_are_throttled_and_carry_the_session() {
    // 100 reports in a burst: one event.
    let (count, session, sessions) = progress_events(Duration::from_secs(3600)).await;
    assert_eq!(count, 1);
    assert!(sessions.iter().all(|s| *s == session));
    // Without throttling, every report.
    let (count, _, _) = progress_events(Duration::ZERO).await;
    assert_eq!(count, 100);
}

#[tokio::test]
async fn folder_limits_refuse_the_whole_folder_and_partial_folders_count_skipped_entries() {
    let fs = MockFs::new(
        &[
            ("/big", Node::Dir),
            ("/big/1", file("1")),
            ("/big/2", file("2")),
            ("/big/3", file("3")),
            ("/big/4", file("4")),
            ("/big/5", file("5")),
            ("/deep", Node::Dir),
            ("/deep/a", Node::Dir),
            ("/deep/a/b", Node::Dir),
            ("/deep/a/b/c", Node::Dir),
            ("/mixed", Node::Dir),
            ("/mixed/ok", file("ok")),
            ("/mixed/sub", Node::Dir),
            ("/mixed/sub/inner", file("inner")),
            ("/mixed/link", Node::Link),
        ],
        None,
    );
    let local = tempfile::tempdir().expect("tempdir");
    let limits = TreeLimits {
        max_depth: 2,
        max_entries: 4,
    };
    let (queues, mut rx) = queues_with(limits, PROGRESS_INTERVAL);
    let session = SessionId::new();
    let ids = queues
        .enqueue(
            session,
            fs.clone(),
            1,
            vec![
                download(&fs, "/big", local.path()),
                download(&fs, "/deep", local.path()),
                download(&fs, "/mixed", local.path()),
            ],
        )
        .await
        .expect("queued");
    let results = finished(&mut rx, &mut Vec::new(), 3).await;

    let TransferOutcome::Failed(too_many) = outcome_of(&results, ids[0]) else {
        panic!("too many entries");
    };
    assert!(too_many.contains("too many entries") && too_many.contains("nothing was transferred"));
    assert!(!too_many.contains("big"), "no names in messages");
    let TransferOutcome::Failed(too_deep) = outcome_of(&results, ids[1]) else {
        panic!("too deep");
    };
    assert!(too_deep.contains("nested too deeply") && too_deep.contains("nothing was transferred"));
    // Refused before anything was written.
    assert!(!local.path().join("big").exists());
    assert!(!local.path().join("deep").exists());

    // The link is left out (never followed); the rest is there.
    assert_eq!(
        outcome_of(&results, ids[2]),
        TransferOutcome::Partial { skipped: 1 }
    );
    assert_eq!(std::fs::read(local.path().join("mixed/ok")).expect("ok"), b"ok");
    assert_eq!(
        std::fs::read(local.path().join("mixed/sub/inner")).expect("inner"),
        b"inner"
    );
    assert!(!local.path().join("mixed/link").exists());
}

#[tokio::test]
async fn transfers_never_overwrite() {
    let fs = MockFs::new(
        &[("/report.txt", file("new")), ("/taken.txt", file("remote"))],
        None,
    );
    let local = tempfile::tempdir().expect("tempdir");
    std::fs::write(local.path().join("report.txt"), b"old").expect("write");
    let source = tempfile::tempdir().expect("tempdir");
    let taken = source.path().join("taken.txt");
    std::fs::write(&taken, b"local").expect("write");
    let folder = source.path().join("up");
    std::fs::create_dir(&folder).expect("mkdir");
    std::fs::write(folder.join("one"), b"1").expect("write");

    let (queues, mut rx) = queues();
    let session = SessionId::new();
    let ids = queues
        .enqueue(
            session,
            fs.clone(),
            1,
            vec![
                download(&fs, "/report.txt", local.path()),
                upload(&taken, "/"),
                upload(&folder, "/"),
                // The same folder again: never merged into the first one.
                upload(&folder, "/"),
            ],
        )
        .await
        .expect("queued");
    let results = finished(&mut rx, &mut Vec::new(), 4).await;

    assert_eq!(outcome_of(&results, ids[0]), TransferOutcome::Done);
    assert_eq!(
        std::fs::read(local.path().join("report.txt")).expect("old"),
        b"old"
    );
    assert_eq!(
        std::fs::read(local.path().join("report (1).txt")).expect("new"),
        b"new"
    );

    let TransferOutcome::Failed(message) = outcome_of(&results, ids[1]) else {
        panic!("existing remote file");
    };
    assert!(message.contains("already exists") && !message.contains("taken"));
    assert!(matches!(fs.nodes().get("/taken.txt"), Some(Node::File(d)) if d == b"remote"));

    assert_eq!(outcome_of(&results, ids[2]), TransferOutcome::Done);
    assert!(matches!(fs.nodes().get("/up/one"), Some(Node::File(d)) if d == b"1"));
    assert!(matches!(outcome_of(&results, ids[3]), TransferOutcome::Failed(_)));
}

#[tokio::test]
async fn an_upload_with_a_link_inside_is_partial() {
    let fs = MockFs::new(&[], None);
    let source = tempfile::tempdir().expect("tempdir");
    let folder = source.path().join("photos");
    std::fs::create_dir(&folder).expect("mkdir");
    std::fs::write(folder.join("a.jpg"), b"a").expect("write");
    #[cfg(unix)]
    std::os::unix::fs::symlink("/", folder.join("root")).expect("link");
    let (queues, mut rx) = queues();
    let ids = queues
        .enqueue(SessionId::new(), fs.clone(), 2, vec![upload(&folder, "/")])
        .await
        .expect("queued");
    let results = finished(&mut rx, &mut Vec::new(), 1).await;
    #[cfg(unix)]
    assert_eq!(
        outcome_of(&results, ids[0]),
        TransferOutcome::Partial { skipped: 1 }
    );
    assert!(fs.nodes().contains_key("/photos/a.jpg"));
    assert!(!fs.nodes().contains_key("/photos/root"));
}
