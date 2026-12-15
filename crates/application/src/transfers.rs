//! Transfer queue of the file explorer sessions (ADR 0021).
//!
//! One queue per session, bounded to [`MAX_QUEUED_TRANSFERS`] unfinished
//! transfers. A queue runs a few transfers at a time (two on SFTP, one on
//! FTP: see `Services::transfer_concurrency`), in the order they were
//! queued. Each transfer has its own [`CancellationToken`], a child of its
//! session's token, which is a child of the application shutdown token:
//! cancelling the session (it disconnected, failed or was closed) cancels
//! every transfer it holds.
//!
//! Events: [`AppEvent::TransferQueued`] when transfers are queued, then
//! throttled [`AppEvent::TransferProgress`] while one runs and exactly one
//! [`AppEvent::TransferFinished`] per transfer. The queued and finished
//! events are never dropped (they wait for room in the event channel) and
//! are ordered: a transfer's finished event always follows its queued
//! event. Progress events are dropped when the channel is full.
//!
//! Neither the events' `Debug` output nor the failure messages contain file
//! names or paths (docs/SECURITY.md, "Logs").

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use domain::SessionId;
use protocol_api::files::{
    FsError, RemoteEntry, RemoteFs, TransferProgress, TreeLimits, TreeOutcome, download_entry, upload_entry,
};
use tokio::runtime::Handle;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::events::{AppEvent, TransferId};

/// Maximum number of unfinished (queued or running) transfers per session.
pub const MAX_QUEUED_TRANSFERS: usize = 1_000;
/// Minimum time between two progress events of one transfer.
pub const PROGRESS_INTERVAL: Duration = Duration::from_millis(250);
/// Time a cancelled transfer gets to clean up before it is dropped. A
/// cancelled SFTP upload may wait for three requests (the one in flight,
/// closing the file, removing it) of up to 10 s each (the `russh-sftp`
/// request timeout). A dropped download still removes its partial file
/// (`PartFile`); a dropped upload can leave a partial remote file.
const CANCEL_GRACE: Duration = Duration::from_secs(35);

/// Direction of a transfer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TransferDirection {
    /// From the local computer to the server.
    Upload,
    /// From the server to the local computer.
    Download,
}

/// Where a transfer is in its queue.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TransferState {
    /// Waiting for its turn.
    Queued,
    /// Running.
    Running,
}

/// An unfinished transfer, as shown by the explorer's queue.
#[derive(Clone, PartialEq, Eq)]
pub struct TransferInfo {
    /// Transfer.
    pub id: TransferId,
    /// Direction.
    pub direction: TransferDirection,
    /// File or folder name, for display (never logged).
    pub name: String,
    /// A folder (transferred with its content).
    pub is_dir: bool,
    /// Remote folder: the destination of an upload, the source folder of
    /// a download.
    pub remote_dir: String,
    /// Local path: the file or folder uploaded, or the folder a download
    /// is saved into.
    pub local: PathBuf,
    /// Queued or running.
    pub state: TransferState,
    /// Bytes done.
    pub done: u64,
    /// Total bytes when known.
    pub total: Option<u64>,
}

impl std::fmt::Debug for TransferInfo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TransferInfo")
            .field("id", &self.id)
            .field("direction", &self.direction)
            .field("is_dir", &self.is_dir)
            .field("state", &self.state)
            .field("done", &self.done)
            .field("total", &self.total)
            .finish_non_exhaustive()
    }
}

/// How a transfer ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TransferOutcome {
    /// Everything was transferred.
    Done,
    /// Nothing usable was transferred. The message is for the user and
    /// contains no file name or path.
    Failed(String),
    /// Cancelled by the user, or because its session disconnected or was
    /// closed. Files already complete are kept; a partial download is
    /// removed, and so is a partial upload unless the server stopped
    /// answering.
    Cancelled,
    /// A folder was transferred, but `skipped` entries were not: symbolic
    /// links (never followed), unsafe names, special files, and files or
    /// folders that failed.
    Partial {
        /// Entries not transferred.
        skipped: usize,
    },
}

impl TransferOutcome {
    /// Outcome of a finished folder or file transfer.
    fn of(result: Result<TreeOutcome, FsError>) -> Self {
        match result {
            Ok(outcome) if outcome.is_complete() => TransferOutcome::Done,
            Ok(outcome) => TransferOutcome::Partial {
                skipped: outcome
                    .failed
                    .saturating_add(outcome.skipped_links)
                    .saturating_add(outcome.skipped_other),
            },
            Err(FsError::Cancelled) => TransferOutcome::Cancelled,
            // The folder is scanned first: over a limit, nothing was
            // written at all.
            Err(err @ (FsError::TooDeep | FsError::TooManyEntries)) => {
                TransferOutcome::Failed(format!("{err}; nothing was transferred"))
            }
            Err(err) => TransferOutcome::Failed(err.to_string()),
        }
    }
}

/// What a new transfer does.
pub(crate) enum TransferJob {
    /// Upload the local file or folder `local` into `remote_dir`.
    Upload {
        /// Local file or folder.
        local: PathBuf,
        /// Remote destination folder.
        remote_dir: String,
    },
    /// Download `entry` of `remote_dir` into the local folder `local_dir`.
    Download {
        /// Remote source folder.
        remote_dir: String,
        /// The entry, as listed.
        entry: RemoteEntry,
        /// Local destination folder.
        local_dir: PathBuf,
    },
}

/// A transfer to queue.
pub(crate) struct NewTransfer {
    /// Display name.
    pub name: String,
    /// A folder.
    pub is_dir: bool,
    /// Size when known (files).
    pub total: Option<u64>,
    /// What to do.
    pub job: TransferJob,
}

/// Progress of a transfer, written by the transfer and read by snapshots.
struct ProgressCell {
    done: AtomicU64,
    /// `u64::MAX` when unknown.
    total: AtomicU64,
}

impl ProgressCell {
    fn new(total: Option<u64>) -> Self {
        Self {
            done: AtomicU64::new(0),
            total: AtomicU64::new(total.unwrap_or(u64::MAX)),
        }
    }

    fn set(&self, progress: TransferProgress) {
        self.done.store(progress.done, Ordering::Relaxed);
        self.total
            .store(progress.total.unwrap_or(u64::MAX), Ordering::Relaxed);
    }

    fn get(&self) -> (u64, Option<u64>) {
        let total = self.total.load(Ordering::Relaxed);
        (
            self.done.load(Ordering::Relaxed),
            (total != u64::MAX).then_some(total),
        )
    }
}

/// Limits progress events to one per interval (the first is sent at once;
/// the end of a transfer is told by [`AppEvent::TransferFinished`]).
#[derive(Debug, Clone)]
pub(crate) struct ProgressThrottle {
    interval: Duration,
    last: Option<Instant>,
}

impl ProgressThrottle {
    pub(crate) fn new(interval: Duration) -> Self {
        Self { interval, last: None }
    }

    /// Whether a progress event may be sent at `now`.
    pub(crate) fn should_emit(&mut self, now: Instant) -> bool {
        let due = self
            .last
            .is_none_or(|last| now.saturating_duration_since(last) >= self.interval);
        if due {
            self.last = Some(now);
        }
        due
    }
}

/// A transfer waiting or running.
struct Entry {
    id: TransferId,
    direction: TransferDirection,
    name: String,
    is_dir: bool,
    remote_dir: String,
    local: PathBuf,
    progress: Arc<ProgressCell>,
    cancel: CancellationToken,
}

impl Entry {
    fn info(&self, state: TransferState) -> TransferInfo {
        let (done, total) = self.progress.get();
        TransferInfo {
            id: self.id,
            direction: self.direction,
            name: self.name.clone(),
            is_dir: self.is_dir,
            remote_dir: self.remote_dir.clone(),
            local: self.local.clone(),
            state,
            done,
            total,
        }
    }
}

/// A queued transfer and what it needs to run.
struct Pending {
    entry: Entry,
    job: TransferJob,
    fs: Arc<dyn RemoteFs>,
}

/// The queue of one session.
struct SessionQueue {
    /// Parent of every transfer token of the session.
    cancel: CancellationToken,
    /// Transfers run at the same time.
    concurrency: usize,
    /// Waiting, in order.
    pending: VecDeque<Pending>,
    /// Running, in start order.
    running: Vec<Entry>,
}

impl SessionQueue {
    fn len(&self) -> usize {
        self.pending.len() + self.running.len()
    }
}

/// A transfer to start (taken out of its queue).
struct Start {
    session: SessionId,
    id: TransferId,
    job: TransferJob,
    fs: Arc<dyn RemoteFs>,
    progress: Arc<ProgressCell>,
    cancel: CancellationToken,
}

struct Shared {
    queues: Mutex<HashMap<SessionId, SessionQueue>>,
    events: mpsc::Sender<AppEvent>,
    /// Held while sending queued and finished events, and while starting
    /// transfers, so that a transfer's events are always in order.
    order: tokio::sync::Mutex<()>,
    next_id: AtomicU64,
    shutdown: CancellationToken,
    runtime: Handle,
    limits: TreeLimits,
    progress_interval: Duration,
}

/// The transfer queues of every session. Cheap to clone.
#[derive(Clone)]
pub(crate) struct TransferQueues {
    shared: Arc<Shared>,
}

impl TransferQueues {
    /// Creates the queues. Transfers are cancelled with `shutdown`.
    pub(crate) fn new(events: mpsc::Sender<AppEvent>, shutdown: CancellationToken, runtime: Handle) -> Self {
        Self::with_limits(
            events,
            shutdown,
            runtime,
            TreeLimits::default(),
            PROGRESS_INTERVAL,
        )
    }

    /// Like [`TransferQueues::new`] with other folder limits and progress
    /// interval (tests).
    pub(crate) fn with_limits(
        events: mpsc::Sender<AppEvent>,
        shutdown: CancellationToken,
        runtime: Handle,
        limits: TreeLimits,
        progress_interval: Duration,
    ) -> Self {
        Self {
            shared: Arc::new(Shared {
                queues: Mutex::new(HashMap::new()),
                events,
                order: tokio::sync::Mutex::new(()),
                next_id: AtomicU64::new(1),
                shutdown,
                runtime,
                limits,
                progress_interval,
            }),
        }
    }

    fn queues(&self) -> MutexGuard<'_, HashMap<SessionId, SessionQueue>> {
        self.shared.queues.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Allocates a transfer identifier (unique for the whole application,
    /// shared with the SFTP side panel).
    pub(crate) fn new_id(&self) -> TransferId {
        TransferId(self.shared.next_id.fetch_add(1, Ordering::Relaxed))
    }

    /// Queues `transfers` for `session`, on the file system `fs`, at most
    /// `concurrency` at a time. All or nothing: refused with
    /// [`QueueFull`] when the session would hold more than
    /// [`MAX_QUEUED_TRANSFERS`] unfinished transfers.
    pub(crate) async fn enqueue(
        &self,
        session: SessionId,
        fs: Arc<dyn RemoteFs>,
        concurrency: usize,
        transfers: Vec<NewTransfer>,
    ) -> Result<Vec<TransferId>, QueueFull> {
        if transfers.is_empty() {
            return Ok(Vec::new());
        }
        let _order = self.shared.order.lock().await;
        let infos = {
            let mut queues = self.queues();
            let queue = queues.entry(session).or_insert_with(|| SessionQueue {
                cancel: self.shared.shutdown.child_token(),
                concurrency: concurrency.max(1),
                pending: VecDeque::new(),
                running: Vec::new(),
            });
            if queue.len().saturating_add(transfers.len()) > MAX_QUEUED_TRANSFERS {
                return Err(QueueFull);
            }
            let mut infos = Vec::with_capacity(transfers.len());
            for transfer in transfers {
                let (direction, remote_dir, local) = match &transfer.job {
                    TransferJob::Upload { local, remote_dir } => {
                        (TransferDirection::Upload, remote_dir.clone(), local.clone())
                    }
                    TransferJob::Download {
                        remote_dir,
                        local_dir,
                        ..
                    } => (TransferDirection::Download, remote_dir.clone(), local_dir.clone()),
                };
                let entry = Entry {
                    id: self.new_id(),
                    direction,
                    name: transfer.name,
                    is_dir: transfer.is_dir,
                    remote_dir,
                    local,
                    progress: Arc::new(ProgressCell::new(transfer.total)),
                    cancel: queue.cancel.child_token(),
                };
                infos.push(entry.info(TransferState::Queued));
                queue.pending.push_back(Pending {
                    entry,
                    job: transfer.job,
                    fs: Arc::clone(&fs),
                });
            }
            infos
        };
        let ids = infos.iter().map(|info| info.id).collect();
        let _ = self
            .shared
            .events
            .send(AppEvent::TransferQueued {
                session,
                transfers: infos,
            })
            .await;
        self.start_ready(session);
        Ok(ids)
    }

    /// Starts the next transfers of `session` while it has room. The caller
    /// holds the `order` lock.
    fn start_ready(&self, session: SessionId) {
        let starts = {
            let mut queues = self.queues();
            let Some(queue) = queues.get_mut(&session) else {
                return;
            };
            // Shutting down: the queued transfers stay queued and are
            // reported by `cancel_session`; none starts.
            if queue.cancel.is_cancelled() {
                return;
            }
            let mut starts = Vec::new();
            while queue.running.len() < queue.concurrency {
                let Some(Pending { entry, job, fs }) = queue.pending.pop_front() else {
                    break;
                };
                starts.push(Start {
                    session,
                    id: entry.id,
                    job,
                    fs,
                    progress: Arc::clone(&entry.progress),
                    cancel: entry.cancel.clone(),
                });
                queue.running.push(entry);
            }
            starts
        };
        for start in starts {
            let this = self.clone();
            self.shared.runtime.spawn(async move { this.run(start).await });
        }
    }

    /// Runs one transfer, reports its end and starts the next one.
    async fn run(self, start: Start) {
        let Start {
            session,
            id,
            job,
            fs,
            progress,
            cancel,
        } = start;
        let events = self.shared.events.clone();
        let mut throttle = ProgressThrottle::new(self.shared.progress_interval);
        let mut report = move |p: TransferProgress| {
            progress.set(p);
            if throttle.should_emit(Instant::now()) {
                let _ = events.try_send(AppEvent::TransferProgress {
                    session,
                    id,
                    done: p.done,
                    total: p.total,
                });
            }
        };
        let limits = self.shared.limits;
        let work = async {
            match &job {
                TransferJob::Upload { local, remote_dir } => {
                    upload_entry(&*fs, local, remote_dir, limits, &cancel, &mut report).await
                }
                TransferJob::Download {
                    remote_dir,
                    entry,
                    local_dir,
                } => download_entry(&*fs, remote_dir, entry, local_dir, limits, &cancel, &mut report).await,
            }
        };
        // A transfer checks its token between chunks; one stuck in a call
        // to a dead server is dropped after a grace period.
        let result = tokio::select! {
            result = work => result,
            () = async {
                cancel.cancelled().await;
                tokio::time::sleep(CANCEL_GRACE).await;
            } => Err(FsError::Cancelled),
        };
        // An error caused by the session going away is a cancellation.
        let outcome = match result {
            Err(_) if cancel.is_cancelled() => TransferOutcome::Cancelled,
            other => TransferOutcome::of(other),
        };
        let _order = self.shared.order.lock().await;
        if let Some(queue) = self.queues().get_mut(&session) {
            queue.running.retain(|entry| entry.id != id);
        }
        let _ = self
            .shared
            .events
            .send(AppEvent::TransferFinished { session, id, outcome })
            .await;
        self.start_ready(session);
    }

    /// Cancels one transfer. A queued one ends at once; a running one stops
    /// at its next chunk. Returns `false` when it is unknown or finished.
    pub(crate) async fn cancel(&self, id: TransferId) -> bool {
        let _order = self.shared.order.lock().await;
        let removed = {
            let mut queues = self.queues();
            let mut removed = None;
            for (session, queue) in queues.iter_mut() {
                if let Some(entry) = queue.running.iter().find(|entry| entry.id == id) {
                    entry.cancel.cancel();
                    return true;
                }
                if let Some(index) = queue.pending.iter().position(|p| p.entry.id == id) {
                    queue.pending.remove(index);
                    removed = Some(*session);
                    break;
                }
            }
            removed
        };
        let Some(session) = removed else {
            return false;
        };
        let _ = self
            .shared
            .events
            .send(AppEvent::TransferFinished {
                session,
                id,
                outcome: TransferOutcome::Cancelled,
            })
            .await;
        true
    }

    /// Cancels every transfer of `session` (it disconnected, failed or was
    /// closed) and forgets its queue. Later transfers get a new queue.
    pub(crate) async fn cancel_session(&self, session: SessionId) {
        let _order = self.shared.order.lock().await;
        let Some(queue) = self.queues().remove(&session) else {
            return;
        };
        queue.cancel.cancel();
        // Running transfers report their own end.
        for pending in queue.pending {
            let _ = self
                .shared
                .events
                .send(AppEvent::TransferFinished {
                    session,
                    id: pending.entry.id,
                    outcome: TransferOutcome::Cancelled,
                })
                .await;
        }
    }

    /// Unfinished transfers of `session`: running ones first (in start
    /// order), then queued ones (in queue order).
    pub(crate) fn of(&self, session: SessionId) -> Vec<TransferInfo> {
        let queues = self.queues();
        let Some(queue) = queues.get(&session) else {
            return Vec::new();
        };
        queue
            .running
            .iter()
            .map(|entry| entry.info(TransferState::Running))
            .chain(queue.pending.iter().map(|p| p.entry.info(TransferState::Queued)))
            .collect()
    }
}

/// The session already holds [`MAX_QUEUED_TRANSFERS`] unfinished transfers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct QueueFull;

#[cfg(test)]
mod tests;
