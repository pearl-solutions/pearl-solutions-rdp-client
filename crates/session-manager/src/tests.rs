use std::sync::atomic::Ordering;
use std::time::Duration;

use protocol_api::{BoxFuture, SessionEngine};
use tokio_util::task::task_tracker::TaskTrackerToken;

use super::testing::{MockBehavior, MockFactory};
use super::*;

const WAIT: Duration = Duration::from_secs(5);

struct Harness {
    manager: SessionManager,
    events: mpsc::Receiver<SessionEvent>,
}

impl Harness {
    fn new(config: SessionManagerConfig) -> Self {
        let (tx, rx) = mpsc::channel(SESSION_EVENT_CAPACITY);
        Self {
            manager: SessionManager::new(config, tx, Handle::current()),
            events: rx,
        }
    }

    fn open(&self, factory: &Arc<MockFactory>) -> Result<SessionId, ManagerError> {
        self.manager.open(OpenSession {
            profile_id: ProfileId::new(),
            title: "mock".into(),
            protocol: Protocol::Ssh,
            kind: domain::SessionKind::Terminal,
            surface: factory.surface(),
            factory: Arc::clone(factory) as Arc<dyn EngineFactory>,
        })
    }

    /// Waits until `id` reaches a status matching `pred`; returns it.
    async fn wait_status(&mut self, id: SessionId, pred: impl Fn(&SessionStatus) -> bool) -> SessionStatus {
        let fut = async {
            loop {
                match self.events.recv().await {
                    Some(SessionEvent::StatusChanged { id: got, status }) if got == id && pred(&status) => {
                        return status;
                    }
                    Some(_) => {}
                    None => panic!("event channel closed"),
                }
            }
        };
        tokio::time::timeout(WAIT, fut).await.expect("status in time")
    }

    async fn wait_removed(&mut self, id: SessionId) {
        let fut = async {
            loop {
                match self.events.recv().await {
                    Some(SessionEvent::Removed { id: got }) if got == id => return,
                    Some(_) => {}
                    None => panic!("event channel closed"),
                }
            }
        };
        tokio::time::timeout(WAIT, fut).await.expect("removed in time");
    }
}

fn is_connected(s: &SessionStatus) -> bool {
    *s == SessionStatus::Connected
}

#[tokio::test]
async fn session_connects_and_closes_explicitly() {
    let mut h = Harness::new(SessionManagerConfig::default());
    let factory = MockFactory::new(MockBehavior::Echo);
    let id = h.open(&factory).expect("open");
    h.wait_status(id, is_connected).await;
    assert_eq!(factory.stats.running.load(Ordering::SeqCst), 1);
    assert!(h.manager.snapshot(id).and_then(|s| s.started_at).is_some());

    h.manager.close(id).expect("close");
    h.wait_status(id, |s| *s == SessionStatus::Closing).await;
    h.wait_status(id, |s| *s == SessionStatus::Closed).await;
    h.wait_removed(id).await;
    assert!(h.manager.snapshot(id).is_none());
    assert_eq!(factory.stats.running.load(Ordering::SeqCst), 0);
    // Closing twice reports an unknown session, never panics.
    assert_eq!(h.manager.close(id), Err(ManagerError::NotFound));
}

#[tokio::test]
async fn files_sessions_keep_their_kind_and_slot() {
    let mut h = Harness::new(SessionManagerConfig::default());
    let factory = MockFactory::new(MockBehavior::Echo);
    let files = protocol_api::FileSlot::new();
    let id = h
        .manager
        .open(OpenSession {
            profile_id: ProfileId::new(),
            title: "files".into(),
            protocol: Protocol::Ssh,
            kind: domain::SessionKind::Files,
            surface: SessionSurface::Files {
                files: Arc::clone(&files),
            },
            factory: Arc::clone(&factory) as Arc<dyn EngineFactory>,
        })
        .expect("open");
    let terminal = h.open(&factory).expect("open");
    h.wait_status(id, is_connected).await;
    let snapshot = h.manager.snapshot(id).expect("snapshot");
    assert_eq!(snapshot.kind, domain::SessionKind::Files);
    assert_eq!(snapshot.protocol, Protocol::Ssh);
    assert_eq!(
        h.manager.snapshot(terminal).map(|s| s.kind),
        Some(domain::SessionKind::Terminal)
    );
    let Some(SessionSurface::Files { files: shared, .. }) = h.manager.surface(id) else {
        panic!("files surface");
    };
    assert!(Arc::ptr_eq(&shared, &files));
    // Closing the files session leaves the other session running.
    h.manager.close(id).expect("close");
    h.wait_removed(id).await;
    assert!(h.manager.snapshot(terminal).is_some());
}

#[tokio::test]
async fn input_reaches_engine_and_output_is_signalled() {
    let mut h = Harness::new(SessionManagerConfig::default());
    let factory = MockFactory::new(MockBehavior::Echo);
    let id = h.open(&factory).expect("open");
    h.wait_status(id, is_connected).await;
    h.manager
        .send(id, EngineCommand::TerminalInput(b"hello".to_vec()))
        .expect("send");
    let got = tokio::time::timeout(WAIT, async {
        loop {
            if let Some(SessionEvent::OutputReady { id: got }) = h.events.recv().await {
                return got;
            }
        }
    })
    .await
    .expect("output");
    assert_eq!(got, id);
    let Some(SessionSurface::Terminal { terminal, signal, .. }) = h.manager.surface(id) else {
        panic!("terminal surface");
    };
    signal.clear();
    let text = terminal.lock().expect("lock").snapshot().lines[0].text();
    assert!(text.starts_with("hello"));
}

#[tokio::test]
async fn remote_clipboard_is_kept_once_for_the_view() {
    let mut h = Harness::new(SessionManagerConfig::default());
    let factory = MockFactory::new(MockBehavior::Echo);
    let id = h.open(&factory).expect("open");
    h.wait_status(id, is_connected).await;
    assert_eq!(h.manager.take_remote_clipboard(id), None);
    // The mock engine reports clipboard sharing right after connecting.
    tokio::time::timeout(WAIT, async {
        while h.manager.clipboard_sharing(id).is_none() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("clipboard sharing reported");
    for text in ["first", "latest"] {
        let text = protocol_api::ClipboardText::new(text).expect("text");
        h.manager
            .send(
                id,
                EngineCommand::Rdp(protocol_api::RdpInput::LocalClipboard(text)),
            )
            .expect("send");
    }
    // Each clipboard event is followed by an output notification; wait for
    // the latest value (latest wins, no queue).
    let latest = tokio::time::timeout(WAIT, async {
        loop {
            if let Some(SessionEvent::OutputReady { id: got }) = h.events.recv().await
                && got == id
                && let Some(text) = h.manager.take_remote_clipboard(id)
                && text.as_str() == "latest"
            {
                return text;
            }
        }
    })
    .await
    .expect("clipboard");
    assert_eq!(latest.as_str(), "latest");
    // Taken once.
    assert_eq!(h.manager.take_remote_clipboard(id), None);
    // Unknown sessions have nothing.
    assert_eq!(h.manager.take_remote_clipboard(SessionId::new()), None);
    assert_eq!(h.manager.clipboard_sharing(SessionId::new()), None);
    // Not shared once the session is disconnected.
    let first = h.manager.clipboard_sharing(id).expect("sharing");
    h.manager.disconnect(id).expect("disconnect");
    h.wait_status(id, |s| *s == SessionStatus::Disconnected).await;
    assert_eq!(h.manager.clipboard_sharing(id), None);
    // An explicit reconnect is a new connection for the view.
    h.manager.reconnect(id).expect("reconnect");
    h.wait_status(id, is_connected).await;
    let second = tokio::time::timeout(WAIT, async {
        loop {
            if let Some(n) = h.manager.clipboard_sharing(id) {
                return n;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("clipboard sharing reported again");
    assert_ne!(first, second);
}

#[tokio::test]
async fn file_clipboard_state_and_notices_reach_the_view() {
    use protocol_api::{FileNotice, RdpInput};
    let mut h = Harness::new(SessionManagerConfig::default());
    let factory = MockFactory::new(MockBehavior::Echo);
    let id = h.open(&factory).expect("open");
    h.wait_status(id, is_connected).await;
    tokio::time::timeout(WAIT, async {
        while h.manager.file_clipboard(id).is_none() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("file copy-paste reported");
    assert_eq!(h.manager.file_clipboard(id), Some(FileClipboardStatus::default()));
    assert!(h.manager.take_file_notices(id).is_empty());

    let paths = vec![std::path::PathBuf::from("/tmp/a.exe")];
    h.manager
        .send(id, EngineCommand::Rdp(RdpInput::LocalFiles(paths)))
        .expect("send");
    tokio::time::timeout(WAIT, async {
        while h.manager.file_clipboard(id).and_then(|s| s.remote).is_none() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("remote files");
    let remote = h
        .manager
        .file_clipboard(id)
        .and_then(|s| s.remote)
        .expect("remote");
    assert_eq!(remote.names, vec!["a.exe".to_owned()]);
    assert!(matches!(
        h.manager.take_file_notices(id).as_slice(),
        [FileNotice::Offered { files: 1, .. }]
    ));
    // Taken once.
    assert!(h.manager.take_file_notices(id).is_empty());

    // Notices are bounded: the oldest are dropped.
    for _ in 0..(MAX_FILE_NOTICES + 3) {
        h.manager
            .send(id, EngineCommand::Rdp(RdpInput::SaveRemoteFiles("/tmp".into())))
            .expect("send");
    }
    tokio::time::timeout(WAIT, async {
        loop {
            let pending = h
                .manager
                .inner
                .sessions()
                .get(&id)
                .map_or(0, |e| e.file_notices.len());
            if pending == MAX_FILE_NOTICES
                && h.manager.file_clipboard(id).is_some_and(|s| s.progress.is_none())
            {
                tokio::time::sleep(Duration::from_millis(50)).await;
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("notices");
    let notices = h.manager.take_file_notices(id);
    assert_eq!(notices.len(), MAX_FILE_NOTICES);
    assert!(notices.iter().all(|n| matches!(n, FileNotice::Saved { .. })));

    // Nothing is reported once disconnected, and a reconnection starts
    // without the previous state.
    h.manager.disconnect(id).expect("disconnect");
    h.wait_status(id, |s| *s == SessionStatus::Disconnected).await;
    assert_eq!(h.manager.file_clipboard(id), None);
    h.manager.reconnect(id).expect("reconnect");
    h.wait_status(id, is_connected).await;
    tokio::time::timeout(WAIT, async {
        while h.manager.file_clipboard(id).is_none() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("file copy-paste reported again");
    assert_eq!(h.manager.file_clipboard(id), Some(FileClipboardStatus::default()));
    assert_eq!(h.manager.file_clipboard(SessionId::new()), None);
    assert!(h.manager.take_file_notices(SessionId::new()).is_empty());
}

#[tokio::test]
async fn remote_close_disconnects_and_explicit_reconnect_works() {
    let mut h = Harness::new(SessionManagerConfig::default());
    let factory = MockFactory::new(MockBehavior::Echo);
    let id = h.open(&factory).expect("open");
    h.wait_status(id, is_connected).await;
    h.manager
        .send(id, EngineCommand::TerminalInput(b"exit".to_vec()))
        .expect("send");
    h.wait_status(id, |s| *s == SessionStatus::Disconnected).await;
    assert_eq!(
        tokio::time::timeout(WAIT, h.events.recv())
            .await
            .expect("loss event"),
        Some(SessionEvent::ConnectionLost { id })
    );
    // No automatic reconnection.
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(factory.stats.created.load(Ordering::SeqCst), 1);
    assert_eq!(
        h.manager.send(id, EngineCommand::TerminalInput(b"x".to_vec())),
        Err(ManagerError::InvalidState("disconnected"))
    );

    h.manager.reconnect(id).expect("reconnect");
    h.wait_status(id, |s| *s == SessionStatus::Reconnecting).await;
    h.wait_status(id, is_connected).await;
    assert_eq!(factory.stats.created.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn explicit_disconnect_keeps_the_session() {
    let mut h = Harness::new(SessionManagerConfig::default());
    let factory = MockFactory::new(MockBehavior::Echo);
    let id = h.open(&factory).expect("open");
    h.wait_status(id, is_connected).await;
    h.manager.disconnect(id).expect("disconnect");
    h.wait_status(id, |s| *s == SessionStatus::Disconnected).await;
    assert_eq!(factory.stats.running.load(Ordering::SeqCst), 0);
    assert!(h.manager.snapshot(id).is_some());
    assert!(h.manager.surface(id).is_some());
    assert_eq!(
        h.manager.disconnect(id),
        Err(ManagerError::InvalidState("disconnected"))
    );
    h.manager.close(id).expect("close");
    // Closing serves as a barrier. A loss event would have arrived first.
    assert_eq!(
        tokio::time::timeout(WAIT, h.events.recv())
            .await
            .expect("closing event"),
        Some(SessionEvent::StatusChanged {
            id,
            status: SessionStatus::Closing
        })
    );
}

#[tokio::test]
async fn reconnect_is_refused_while_connected() {
    let mut h = Harness::new(SessionManagerConfig::default());
    let factory = MockFactory::new(MockBehavior::Echo);
    let id = h.open(&factory).expect("open");
    h.wait_status(id, is_connected).await;
    assert_eq!(
        h.manager.reconnect(id),
        Err(ManagerError::InvalidState("connected"))
    );
}

#[tokio::test]
async fn authentication_failure_is_typed_and_isolated() {
    let mut h = Harness::new(SessionManagerConfig::default());
    let good = MockFactory::new(MockBehavior::Echo);
    let bad = MockFactory::new(MockBehavior::FailAuth);
    let good_id = h.open(&good).expect("open");
    h.wait_status(good_id, is_connected).await;
    let bad_id = h.open(&bad).expect("open");
    let status = h
        .wait_status(bad_id, |s| matches!(s, SessionStatus::Failed(_)))
        .await;
    let SessionStatus::Failed(failure) = status else {
        unreachable!()
    };
    assert_eq!(failure.kind, FailureKind::Authentication);
    assert_eq!(
        h.manager.snapshot(good_id).map(|s| s.status),
        Some(SessionStatus::Connected)
    );

    // Retry after fixing the cause.
    bad.set_behavior(MockBehavior::Echo);
    h.manager.reconnect(bad_id).expect("reconnect");
    h.wait_status(bad_id, is_connected).await;
}

#[tokio::test]
async fn engine_panic_fails_only_its_session() {
    let mut h = Harness::new(SessionManagerConfig::default());
    let good = MockFactory::new(MockBehavior::Echo);
    let crashing = MockFactory::new(MockBehavior::Panic);
    let good_id = h.open(&good).expect("open");
    h.wait_status(good_id, is_connected).await;
    let crash_id = h.open(&crashing).expect("open");
    let status = h
        .wait_status(crash_id, |s| matches!(s, SessionStatus::Failed(_)))
        .await;
    assert!(matches!(status, SessionStatus::Failed(f) if f.kind == FailureKind::Internal));
    assert_eq!(
        tokio::time::timeout(WAIT, h.events.recv())
            .await
            .expect("loss event"),
        Some(SessionEvent::ConnectionLost { id: crash_id })
    );
    assert_eq!(
        h.manager.snapshot(good_id).map(|s| s.status),
        Some(SessionStatus::Connected)
    );
    h.manager
        .send(good_id, EngineCommand::TerminalInput(b"still alive".to_vec()))
        .expect("other session still usable");
}

#[tokio::test]
async fn vanishing_engine_is_reported_as_failure() {
    let mut h = Harness::new(SessionManagerConfig::default());
    let factory = MockFactory::new(MockBehavior::Vanish);
    let id = h.open(&factory).expect("open");
    let status = h.wait_status(id, |s| matches!(s, SessionStatus::Failed(_))).await;
    assert!(matches!(status, SessionStatus::Failed(f) if f.kind == FailureKind::Protocol));
    h.manager.close(id).expect("close");
    h.wait_removed(id).await;
}

#[tokio::test]
async fn session_limit_is_enforced() {
    let h = Harness::new(SessionManagerConfig {
        max_sessions: 2,
        ..SessionManagerConfig::default()
    });
    let factory = MockFactory::new(MockBehavior::Echo);
    h.open(&factory).expect("first");
    h.open(&factory).expect("second");
    assert_eq!(h.open(&factory), Err(ManagerError::LimitReached(2)));
}

#[tokio::test]
async fn hanging_engine_is_aborted_on_close() {
    let mut h = Harness::new(SessionManagerConfig {
        stop_timeout: Duration::from_millis(100),
        ..SessionManagerConfig::default()
    });
    let factory = MockFactory::new(MockBehavior::Hang);
    let id = h.open(&factory).expect("open");
    tokio::time::sleep(Duration::from_millis(20)).await;
    h.manager.close(id).expect("close");
    h.wait_removed(id).await;
    // The aborted task dropped its guard.
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(factory.stats.running.load(Ordering::SeqCst), 0);
}

/// Simulates an engine whose independently owned worker outlives the async
/// task. The test holds its lifetime token until the worker would exit.
#[derive(Clone)]
struct SlowWorker(mpsc::Sender<TaskTrackerToken>);

impl EngineFactory for SlowWorker {
    fn create(&self) -> BoxFuture<'static, Result<Box<dyn SessionEngine>, SessionFailure>> {
        let engine = self.clone();
        Box::pin(async move { Ok(Box::new(engine) as Box<dyn SessionEngine>) })
    }
}

impl SessionEngine for SlowWorker {
    fn run(self: Box<Self>, ctx: EngineContext) -> BoxFuture<'static, ()> {
        Box::pin(async move {
            ctx.status(SessionStatus::Connecting).await;
            ctx.status(SessionStatus::Connected).await;
            std::future::pending().await
        })
    }

    fn run_tracked(self: Box<Self>, ctx: EngineContext, worker: TaskTrackerToken) -> BoxFuture<'static, ()> {
        self.0.try_send(worker).expect("one worker at a time");
        self.run(ctx)
    }
}

fn open_slow_worker(manager: &SessionManager) -> (SessionId, mpsc::Receiver<TaskTrackerToken>) {
    let (tx, rx) = mpsc::channel(1);
    let id = manager
        .open(OpenSession {
            profile_id: ProfileId::new(),
            title: "mock".into(),
            protocol: Protocol::Rdp,
            kind: SessionKind::Desktop,
            surface: SessionSurface::Frame {
                frame: Default::default(),
                signal: Default::default(),
            },
            factory: Arc::new(SlowWorker(tx)),
        })
        .expect("open");
    (id, rx)
}

#[tokio::test(start_paused = true)]
async fn reconnect_requires_the_previous_worker_to_exit_after_a_timeout() {
    let mut h = Harness::new(SessionManagerConfig {
        stop_timeout: Duration::from_secs(1),
        ..SessionManagerConfig::default()
    });
    let (id, mut workers) = open_slow_worker(&h.manager);
    h.wait_status(id, is_connected).await;
    let worker = workers.try_recv().expect("first worker");
    h.manager.disconnect(id).expect("disconnect");
    h.wait_status(id, |s| *s == SessionStatus::Disconnected).await;
    assert_eq!(h.manager.reconnect(id), Err(ManagerError::EngineStopping));
    let other = h
        .open(&MockFactory::new(MockBehavior::Echo))
        .expect("other session");
    h.wait_status(other, is_connected).await;
    assert_eq!(h.manager.reconnect(id), Err(ManagerError::EngineStopping));
    drop(worker);
    tokio::task::yield_now().await;
    assert!(workers.try_recv().is_err(), "no deferred or automatic retry");
    h.manager.reconnect(id).expect("explicit retry");
    h.wait_status(id, is_connected).await;
    drop(workers.try_recv().expect("second worker"));
    assert!(h.manager.shutdown(WAIT).await);
}

#[tokio::test(start_paused = true)]
async fn closing_reserves_the_slot_until_the_worker_exits_and_shutdown_is_bounded() {
    let mut h = Harness::new(SessionManagerConfig {
        stop_timeout: Duration::from_secs(1),
        max_sessions: 1,
    });
    let (id, mut workers) = open_slow_worker(&h.manager);
    h.wait_status(id, is_connected).await;
    let worker = workers.try_recv().expect("worker");
    h.manager.close(id).expect("close");
    h.wait_status(id, |s| *s == SessionStatus::Closing).await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(h.manager.reconnect(id), Err(ManagerError::Closing));
    assert_eq!(h.manager.len(), h.manager.max_sessions());
    assert_eq!(
        h.open(&MockFactory::new(MockBehavior::Echo)),
        Err(ManagerError::LimitReached(1))
    );
    assert!(!h.manager.shutdown(WAIT).await);
    drop(worker);
    h.wait_removed(id).await;
    assert!(h.manager.shutdown(WAIT).await);
}

#[tokio::test]
async fn many_sessions_open_and_close_concurrently() {
    let mut h = Harness::new(SessionManagerConfig {
        max_sessions: 64,
        ..SessionManagerConfig::default()
    });
    let factory = MockFactory::new(MockBehavior::Echo);
    let ids: Vec<_> = (0..40).map(|_| h.open(&factory).expect("open")).collect();
    for id in &ids {
        h.wait_status(*id, is_connected).await;
    }
    assert_eq!(h.manager.len(), 40);
    assert!(h.manager.shutdown(WAIT).await);
    assert!(h.manager.is_empty());
    assert_eq!(factory.stats.running.load(Ordering::SeqCst), 0);
    // No new session after shutdown.
    assert_eq!(h.open(&factory), Err(ManagerError::Closing));
}

#[tokio::test]
async fn input_queue_is_bounded() {
    let mut h = Harness::new(SessionManagerConfig::default());
    let factory = MockFactory::new(MockBehavior::Echo);
    let id = h.open(&factory).expect("open");
    h.wait_status(id, is_connected).await;
    // Flood without yielding: the control queue must reject instead of
    // growing without bound.
    let mut busy = false;
    for _ in 0..(CONTROL_CAPACITY * 4) {
        if h.manager.send(id, EngineCommand::TerminalInput(vec![b'a'])) == Err(ManagerError::Busy) {
            busy = true;
            break;
        }
    }
    assert!(busy, "the queue should report Busy when full");
}
