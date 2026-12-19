//! FreeRDP-backed implementation (feature `freerdp`).

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc as std_mpsc;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use domain::{FailureKind, RdpSecurityMode, SessionFailure, SessionId, SessionStatus};
use protocol_api::{
    ClipboardText, CursorImage, DisplaySize, EngineCommand, EngineContext, EngineEvent, FileNotice,
    FileProgress, MAX_OFFERED_PATHS, MouseButton, RdpCertificate, RdpInput, RemoteCursor, RemoteFilesSummary,
    RenderSignal, SharedFrame, TrustOutcome, TrustVerifier,
};
use rdp_ffi::{
    AbortHandle, CertificateInfo, ChannelOptions, ClientCallbacks, ClientConfig, ClipboardOffer,
    ConnectError, CursorUpdate, DisplayLayout, DisplayOutcome, DownloadError, DownloadEvent,
    DownloadProgress, FrameUpdate, GatewayConfig, LocalFileList, ProcessOutcome, RdpClient, RemoteFileList,
    SecurityMode, WakeHandle, collect_local_files,
};
use tokio::runtime::Handle;
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;
use tokio_util::task::task_tracker::TaskTrackerToken;
use tracing::{debug, info, warn};

use crate::resize::ResizeDebouncer;
use crate::{RdpConnectRequest, RdpEngine, wheel_flags};

/// Capacity of the input queue between the async side and the RDP thread.
const INPUT_QUEUE_CAPACITY: usize = 512;
/// Maximum wait in the FreeRDP event loop before re-checking cancellation.
const PROCESS_TIMEOUT_MS: u32 = 100;

#[derive(Default)]
struct Controls {
    abort: Option<AbortHandle>,
    wake: Option<WakeHandle>,
}

/// Latest view size requested by the UI. Only the newest value matters, so
/// a single slot replaces a queue (bounded by construction).
type ResizeSlot = Arc<Mutex<Option<DisplaySize>>>;

/// Latest local clipboard text offered by the UI (latest wins, at most one
/// bounded value).
type ClipboardSlot = Arc<Mutex<Option<ClipboardText>>>;

/// Latest local file list offered by the UI, already expanded (latest
/// wins: an offer only replaces an older one).
#[derive(Default)]
struct FilesSlot {
    /// Sequence number of the newest offer started.
    started: AtomicU64,
    /// Newest expanded offer, with its sequence number.
    ready: Mutex<Option<(u64, LocalFileList)>>,
}

type SharedFilesSlot = Arc<FilesSlot>;

/// Queues an input for the RDP thread. When the queue is full the input is
/// lost, except `ReleaseAll`: it is remembered in `release_due`, and sent
/// before any later input, so that no key stays pressed on the server.
fn queue_input(
    queue: &std_mpsc::SyncSender<RdpInput>,
    release_due: &AtomicBool,
    input: RdpInput,
) -> Result<(), ()> {
    if release_due.load(Ordering::SeqCst) {
        queue.try_send(RdpInput::ReleaseAll).map_err(drop)?;
        release_due.store(false, Ordering::SeqCst);
    }
    let is_release = matches!(input, RdpInput::ReleaseAll);
    queue.try_send(input).map_err(|_| {
        if is_release {
            release_due.store(true, Ordering::SeqCst);
        }
    })
}

/// Minimum interval between two progress events of a file copy.
const PROGRESS_INTERVAL: Duration = Duration::from_millis(250);

/// Owns the join handle independently of the abortable forwarding task.
/// Wait asynchronously for the native loop to return or unwind before
/// borrowing a blocking worker for the final OS thread join.
async fn join_thread(
    thread: std::thread::JoinHandle<()>,
    done: oneshot::Receiver<()>,
    worker: Option<TaskTrackerToken>,
) -> bool {
    let _ = done.await;
    tokio::task::spawn_blocking(move || {
        let joined = thread.join().is_ok();
        drop(worker);
        joined
    })
    .await
    .unwrap_or(false)
}

pub(crate) async fn run(engine: RdpEngine, mut ctx: EngineContext, worker: Option<TaskTrackerToken>) {
    // Before the first status: the view redrawn for it must already see the
    // new connection and no cursor of the previous one.
    engine
        .frame
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .begin_connection();
    if !ctx.status(SessionStatus::Connecting).await {
        return;
    }
    // The thread also sees cancellation if the forwarding task is dropped
    // before its select loop can run. Keep the caller's token independent.
    let cancel = ctx.cancel.child_token();
    let _cancel_on_drop = cancel.clone().drop_guard();
    let controls = Arc::new(Mutex::new(Controls::default()));
    let (input_tx, input_rx) = std_mpsc::sync_channel::<RdpInput>(INPUT_QUEUE_CAPACITY);
    let release_due = Arc::new(AtomicBool::new(false));
    let resize_slot = ResizeSlot::default();
    let clipboard_slot = ClipboardSlot::default();
    let files_slot = SharedFilesSlot::default();
    let files_enabled = engine.request.channels.clipboard && engine.request.channels.clipboard_files;
    let (done_tx, done_rx) = oneshot::channel::<()>();

    let thread = {
        let events = ctx.events.clone();
        let controls = Arc::clone(&controls);
        let cancel = cancel.clone();
        let session_id = ctx.session_id;
        let release_due = Arc::clone(&release_due);
        let resize_slot = Arc::clone(&resize_slot);
        let clipboard_slot = Arc::clone(&clipboard_slot);
        let files_slot = Arc::clone(&files_slot);
        std::thread::Builder::new()
            .name("rdp-session".to_owned())
            .spawn(move || {
                let channels = ThreadChannels {
                    inputs: input_rx,
                    release_due,
                    resize: resize_slot,
                    clipboard: clipboard_slot,
                    files: files_slot,
                };
                thread_main(engine, session_id, events, channels, cancel, controls);
                let _ = done_tx.send(());
            })
    };
    let Ok(thread) = thread else {
        ctx.status(SessionStatus::Failed(SessionFailure::new(
            FailureKind::ResourceLimit,
            "could not start the RDP thread",
        )))
        .await;
        return;
    };

    let mut joined = tokio::spawn(join_thread(thread, done_rx, worker));
    let mut commands_open = true;
    loop {
        tokio::select! {
            result = &mut joined => {
                if !matches!(result, Ok(true)) && !cancel.is_cancelled() {
                    ctx.status(SessionStatus::Failed(SessionFailure::new(
                        FailureKind::Internal,
                        "the RDP thread stopped unexpectedly",
                    ))).await;
                }
                break;
            }
            () = cancel.cancelled() => {
                {
                    let controls = controls.lock().unwrap_or_else(PoisonError::into_inner);
                    if let Some(abort) = &controls.abort {
                        abort.abort();
                    }
                    if let Some(wake) = &controls.wake {
                        wake.wake();
                    }
                }
                // Wait for the thread to release native resources. The
                // session manager bounds this wait with its stop timeout.
                let _ = joined.await;
                break;
            }
            command = ctx.commands.recv(), if commands_open => match command {
                Some(EngineCommand::Rdp(RdpInput::LocalClipboard(text))) => {
                    // Large payload: kept in a single slot, never queued.
                    *clipboard_slot.lock().unwrap_or_else(PoisonError::into_inner) = Some(text);
                    if let Some(wake) = &controls.lock().unwrap_or_else(PoisonError::into_inner).wake {
                        wake.wake();
                    }
                }
                Some(EngineCommand::Rdp(RdpInput::LocalFiles(paths))) => {
                    if files_enabled {
                        offer_local_files(paths, &files_slot, &controls, &ctx.events, &cancel);
                    }
                }
                Some(EngineCommand::Rdp(input)) => {
                    if queue_input(&input_tx, &release_due, input).is_err() {
                        debug!(session = %ctx.session_id, "rdp input queue full; event dropped");
                    }
                    if let Some(wake) = &controls.lock().unwrap_or_else(PoisonError::into_inner).wake {
                        wake.wake();
                    }
                }
                Some(EngineCommand::RdpResize(size)) => {
                    *resize_slot.lock().unwrap_or_else(PoisonError::into_inner) = Some(size);
                    if let Some(wake) = &controls.lock().unwrap_or_else(PoisonError::into_inner).wake {
                        wake.wake();
                    }
                }
                Some(_) => {}
                None => commands_open = false,
            },
        }
    }
}

/// Expands dropped or copied local paths off the engine thread (folder
/// walks are blocking I/O), then hands the list to the engine thread.
fn offer_local_files(
    paths: Vec<PathBuf>,
    slot: &SharedFilesSlot,
    controls: &Arc<Mutex<Controls>>,
    events: &mpsc::Sender<EngineEvent>,
    cancel: &CancellationToken,
) {
    let sequence = slot.started.fetch_add(1, Ordering::SeqCst) + 1;
    let (slot, controls, events, cancel) = (
        Arc::clone(slot),
        Arc::clone(controls),
        events.clone(),
        cancel.clone(),
    );
    tokio::spawn(async move {
        let result = if paths.len() > MAX_OFFERED_PATHS {
            Err(rdp_ffi::LocalFilesError::TooMany)
        } else {
            tokio::task::spawn_blocking(move || collect_local_files(&paths))
                .await
                .unwrap_or(Err(rdp_ffi::LocalFilesError::Unreadable))
        };
        if cancel.is_cancelled() || slot.started.load(Ordering::SeqCst) != sequence {
            // The session stopped, or a newer offer replaced this one.
            return;
        }
        match result {
            Ok(list) => {
                *slot.ready.lock().unwrap_or_else(PoisonError::into_inner) = Some((sequence, list));
                if let Some(wake) = &controls.lock().unwrap_or_else(PoisonError::into_inner).wake {
                    wake.wake();
                }
            }
            Err(err) => {
                let _ = events
                    .send(EngineEvent::FileNotice(FileNotice::OfferRejected(
                        err.to_string(),
                    )))
                    .await;
            }
        }
    });
}

struct Callbacks {
    session_id: SessionId,
    host: String,
    port: u16,
    /// Host and port of the RD Gateway, if any.
    gateway: Option<(String, u16)>,
    frame: SharedFrame,
    signal: Arc<RenderSignal>,
    events: mpsc::Sender<EngineEvent>,
    verifier: Arc<dyn TrustVerifier>,
    runtime: Handle,
    cancel: CancellationToken,
}

/// The shared form of a cursor sent by the server. One that does not pass
/// validation is shown as the default cursor.
fn remote_cursor(cursor: CursorUpdate<'_>) -> RemoteCursor {
    match cursor {
        CursorUpdate::Default => RemoteCursor::Default,
        CursorUpdate::Hidden => RemoteCursor::Hidden,
        CursorUpdate::Image(image) => {
            CursorImage::new(image.width, image.height, image.hotspot, image.bgra.clone())
                .map_or(RemoteCursor::Default, |image| {
                    RemoteCursor::Image(Arc::new(image))
                })
        }
    }
}

/// Forgets the remote cursor when the connection ends. Called before the
/// final status is sent, so that the view redrawn for it shows the arrow;
/// there is no notification of its own.
fn reset_cursor(frame: &SharedFrame) {
    frame
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .set_cursor(RemoteCursor::Default);
}

impl Callbacks {
    fn notify(&self) {
        if self.signal.mark() {
            // Blocking send on the RDP thread: guaranteed delivery with
            // backpressure (the channel is bounded). Fails only when the
            // session manager is gone.
            let _ = self.events.blocking_send(EngineEvent::OutputReady);
        }
    }
}

impl ClientCallbacks for Callbacks {
    fn verify_certificate(&mut self, info: CertificateInfo) -> bool {
        // A gateway certificate is checked and remembered under the
        // gateway's host and port; never accepted without a gateway.
        let (host, port) = if info.gateway {
            match &self.gateway {
                Some((host, port)) => (host.clone(), *port),
                None => return false,
            }
        } else {
            (self.host.clone(), self.port)
        };
        let certificate = RdpCertificate {
            host,
            port,
            gateway: info.gateway,
            common_name: info.common_name,
            subject: info.subject,
            issuer: info.issuer,
            fingerprint: info.fingerprint,
            name_mismatch: info.name_mismatch,
        };
        let verify = self.verifier.verify_rdp_certificate(self.session_id, certificate);
        let cancel = self.cancel.clone();
        let outcome = self.runtime.block_on(async move {
            tokio::select! {
                outcome = verify => outcome,
                () = cancel.cancelled() => TrustOutcome::Rejected,
            }
        });
        outcome == TrustOutcome::Trusted
    }

    fn on_resize(&mut self, width: u32, height: u32) {
        let resized = self
            .frame
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .resize(width, height)
            .is_ok();
        if resized {
            self.notify();
        } else {
            warn!(session = %self.session_id, "invalid desktop size from server");
        }
    }

    fn on_frame(&mut self, update: FrameUpdate<'_>) {
        {
            let mut frame = self.frame.lock().unwrap_or_else(PoisonError::into_inner);
            if (frame.width(), frame.height()) != (update.width, update.height)
                && frame.resize(update.width, update.height).is_err()
            {
                return;
            }
            let (x, y, w, h) = update.dirty;
            if frame.copy_rect(update.data, update.stride, x, y, w, h).is_err() {
                return;
            }
        }
        self.notify();
    }

    fn on_cursor(&mut self, cursor: CursorUpdate<'_>) {
        let cursor = remote_cursor(cursor);
        let changed = self
            .frame
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .set_cursor(cursor);
        if changed {
            self.notify();
        }
    }
}

fn security(mode: RdpSecurityMode) -> SecurityMode {
    match mode {
        RdpSecurityMode::Negotiate => SecurityMode::Negotiate,
        RdpSecurityMode::Nla => SecurityMode::Nla,
        RdpSecurityMode::Tls => SecurityMode::Tls,
    }
}

/// Maps a FreeRDP connection error to a typed failure.
/// `gateway_own_credentials`: the RD Gateway logs in with its own account.
pub(crate) fn map_connect_error(err: &ConnectError, gateway_own_credentials: bool) -> SessionFailure {
    if err.channel_policy_violation {
        return SessionFailure::new(
            FailureKind::Internal,
            "the RDP channels did not match the redirection settings; the connection was not attempted",
        );
    }
    if err.gateway_certificate_rejected {
        return SessionFailure::new(
            FailureKind::Certificate,
            "the gateway certificate was not trusted",
        );
    }
    if err.certificate_rejected {
        return SessionFailure::new(FailureKind::Certificate, "the server certificate was not trusted");
    }
    if err.gateway_credentials_required {
        return SessionFailure::new(
            FailureKind::GatewayCredentials,
            "the gateway asked for a user name and password: check the gateway settings of the connection",
        );
    }
    if err.credentials_required {
        return SessionFailure::new(FailureKind::Credentials, "a user name and password are required");
    }
    let name = err.name.as_str();
    let has = |needles: &[&str]| needles.iter().any(|n| name.contains(n));
    // FreeRDP reports a gateway's HTTP 401/403 as ACCESS_DENIED. With its
    // own account, the session's credentials cannot fix it: no retry prompt.
    if gateway_own_credentials && has(&["ACCESS_DENIED"]) {
        return SessionFailure::new(
            FailureKind::GatewayCredentials,
            "access was denied: check the gateway user name and password, then the session's",
        );
    }
    if has(&[
        "AUTHENTICATION_FAILED",
        "LOGON_FAILURE",
        "WRONG_PASSWORD",
        "ACCESS_DENIED",
        "ACCOUNT_",
        "PASSWORD_",
        "NO_OR_MISSING_CREDENTIALS",
        "INSUFFICIENT_PRIVILEGES",
    ]) {
        return SessionFailure::new(FailureKind::Authentication, "the server rejected the credentials");
    }
    if has(&["DNS", "NAME_NOT_FOUND"]) {
        return SessionFailure::new(FailureKind::Dns, "");
    }
    if has(&["HYBRID_REQUIRED_BY_SERVER"]) {
        return SessionFailure::new(
            FailureKind::Protocol,
            "the server requires NLA (change the security setting)",
        );
    }
    // Checked before the generic "CONNECT_FAILED" which they contain.
    if has(&["TLS_CONNECT_FAILED", "SECURITY_NEGO"]) {
        return SessionFailure::new(
            FailureKind::Protocol,
            "security negotiation failed (check the NLA/TLS setting)",
        );
    }
    if has(&["ACTIVATION_TIMEOUT", "LOGON_TIMEOUT"]) {
        return SessionFailure::new(FailureKind::Timeout, "");
    }
    if has(&["CONNECT_FAILED", "CONNECT_TRANSPORT_FAILED", "KDC_UNREACHABLE"]) {
        return SessionFailure::new(FailureKind::Network, "the server could not be reached");
    }
    if has(&["TARGET_BOOTING"]) {
        return SessionFailure::new(FailureKind::Protocol, "the server is still starting");
    }
    if has(&["SERVER_DENIED"]) {
        return SessionFailure::new(FailureKind::Protocol, "the server refused the connection");
    }
    SessionFailure::new(FailureKind::Protocol, name)
}

fn apply_input(client: &mut RdpClient, input: RdpInput, events: &mpsc::Sender<EngineEvent>) {
    const DOWN: u16 = 0x8000;
    const MOVE: u16 = 0x0800;
    match input {
        RdpInput::Key {
            scancode,
            extended,
            down,
        } => client.send_key(scancode, extended, down),
        RdpInput::Unicode { code, down } => client.send_unicode(code, down),
        RdpInput::MouseMove { x, y } => client.send_mouse(MOVE, x, y),
        RdpInput::MouseButton { button, down, x, y } => {
            let mut flags = match button {
                MouseButton::Left => 0x1000,
                MouseButton::Right => 0x2000,
                MouseButton::Middle => 0x4000,
            };
            if down {
                flags |= DOWN;
            }
            client.send_mouse(flags, x, y);
        }
        RdpInput::Wheel {
            delta,
            horizontal,
            x,
            y,
        } => client.send_mouse(wheel_flags(delta, horizontal), x, y),
        RdpInput::ReleaseAll => client.release_all(),
        // Normally routed through the clipboard slot by `run`.
        RdpInput::LocalClipboard(text) => {
            let _ = client.offer_clipboard_text(text.as_str());
        }
        // Routed through the files slot by `run` (expanded off-thread).
        RdpInput::LocalFiles(_) => {}
        RdpInput::SaveRemoteFiles(folder) => {
            // Folder creation is blocking I/O on this (session) thread.
            if let Err(err) = client.save_remote_files(&folder) {
                let _ = events.blocking_send(EngineEvent::FileNotice(failure_notice(&err, Vec::new())));
            }
        }
        RdpInput::CancelFileTransfer => client.cancel_file_download(),
    }
}

fn failure_notice(error: &DownloadError, saved: Vec<PathBuf>) -> FileNotice {
    FileNotice::SaveFailed {
        reason: error.to_string(),
        saved,
        cancelled: *error == DownloadError::Cancelled,
    }
}

fn file_progress(progress: DownloadProgress) -> FileProgress {
    FileProgress {
        files_done: progress.files_done,
        files_total: progress.files_total,
        bytes_done: progress.bytes_done,
        bytes_total: progress.bytes_total,
    }
}

/// What the view shows about the server's clipboard files (no paths).
fn remote_summary(list: &RemoteFileList) -> RemoteFilesSummary {
    RemoteFilesSummary {
        names: list.top_level_names(),
        files: list.file_count(),
        total_bytes: list.total_bytes(),
    }
}

/// Offers the latest expanded local file list to the server, if any.
fn apply_local_files(client: &mut RdpClient, slot: &FilesSlot, events: &mpsc::Sender<EngineEvent>) {
    let Some((_, list)) = slot.ready.lock().unwrap_or_else(PoisonError::into_inner).take() else {
        return;
    };
    let (files, bytes) = (list.file_count(), list.total_bytes());
    let notice = match client.offer_clipboard_files(list) {
        ClipboardOffer::Announced | ClipboardOffer::Pending => FileNotice::Offered { files, bytes },
        ClipboardOffer::Rejected => FileNotice::OfferRejected("there is nothing to copy".into()),
        ClipboardOffer::Disabled => return,
    };
    debug!(files, bytes, "local files offered");
    let _ = events.blocking_send(EngineEvent::FileNotice(notice));
}

/// Reports changes of the server's clipboard files and the progress of a
/// copy (throttled; outcomes are always reported).
fn forward_file_clipboard(
    client: &mut RdpClient,
    events: &mpsc::Sender<EngineEvent>,
    last_progress: &mut Option<Instant>,
) {
    if let Some(files) = client.take_remote_files() {
        let summary = files.as_ref().map(remote_summary);
        let _ = events.blocking_send(EngineEvent::RemoteFiles(summary));
    }
    let Some(event) = client.take_download_event() else {
        return;
    };
    match event {
        DownloadEvent::Progress(progress) => {
            let now = Instant::now();
            if last_progress.is_none_or(|at| now.duration_since(at) >= PROGRESS_INTERVAL) {
                *last_progress = Some(now);
                let _ = events.blocking_send(EngineEvent::FileProgress(Some(file_progress(progress))));
            }
        }
        DownloadEvent::Completed { saved, progress } => {
            *last_progress = None;
            let _ = events.blocking_send(EngineEvent::FileProgress(None));
            let _ = events.blocking_send(EngineEvent::FileNotice(FileNotice::Saved {
                saved,
                files: progress.files_done,
                bytes: progress.bytes_done,
            }));
        }
        DownloadEvent::Failed { error, saved } => {
            *last_progress = None;
            let _ = events.blocking_send(EngineEvent::FileProgress(None));
            let _ = events.blocking_send(EngineEvent::FileNotice(failure_notice(&error, saved)));
        }
    }
}

/// Offers the latest local clipboard text to the server, if any.
fn apply_local_clipboard(client: &mut RdpClient, session_id: SessionId, slot: &ClipboardSlot) {
    let Some(text) = slot.lock().unwrap_or_else(PoisonError::into_inner).take() else {
        return;
    };
    // Only the outcome and the size are logged, never the text.
    match client.offer_clipboard_text(text.as_str()) {
        ClipboardOffer::Announced | ClipboardOffer::Pending => {
            debug!(session = %session_id, bytes = text.len(), "local clipboard text offered");
        }
        ClipboardOffer::Rejected => {
            debug!(session = %session_id, bytes = text.len(), "local clipboard text not offered");
        }
        ClipboardOffer::Disabled => {}
    }
}

/// Reports text copied on the server, if new text arrived.
fn forward_remote_clipboard(
    client: &mut RdpClient,
    session_id: SessionId,
    events: &mpsc::Sender<EngineEvent>,
) {
    let Some(text) = client.take_clipboard_text() else {
        return;
    };
    let Some(text) = ClipboardText::new(text) else {
        return;
    };
    debug!(session = %session_id, bytes = text.len(), "remote clipboard text received");
    // Blocking send with backpressure (bounded channel); fails only when
    // the session manager is gone.
    let _ = events.blocking_send(EngineEvent::RemoteClipboard(text));
}

fn channel_options(request: &RdpConnectRequest) -> ChannelOptions {
    ChannelOptions {
        graphics_pipeline: request.channels.graphics_pipeline,
        audio: request.channels.audio,
        clipboard: request.channels.clipboard,
        clipboard_files: request.channels.clipboard && request.channels.clipboard_files,
    }
}

fn send_status(events: &mpsc::Sender<EngineEvent>, status: SessionStatus) {
    let _ = events.blocking_send(EngineEvent::Status(status));
}

/// Receiving ends used by the RDP thread.
struct ThreadChannels {
    inputs: std_mpsc::Receiver<RdpInput>,
    /// A `ReleaseAll` did not fit in `inputs` (see [`queue_input`]).
    release_due: Arc<AtomicBool>,
    resize: ResizeSlot,
    clipboard: ClipboardSlot,
    files: SharedFilesSlot,
}

/// Sends a debounced view size to the server once dynamic resolution is
/// available. Requests made before that are kept and sent when it is.
fn apply_resize(
    client: &mut RdpClient,
    session_id: SessionId,
    slot: &ResizeSlot,
    debouncer: &mut ResizeDebouncer,
) {
    let now = Instant::now();
    if let Some(size) = slot.lock().unwrap_or_else(PoisonError::into_inner).take() {
        debouncer.request(size, now);
    }
    let Some(size) = debouncer.due(now) else {
        return;
    };
    let layout = DisplayLayout {
        width: size.width,
        height: size.height,
        scale_percent: size.scale_percent,
    };
    match client.send_display_layout(layout) {
        DisplayOutcome::Sent => {
            debug!(session = %session_id, width = size.width, height = size.height, "rdp resolution requested");
            debouncer.sent(size);
        }
        // Retried on the next iteration; servers without dynamic
        // resolution keep their size and the view scales the image.
        DisplayOutcome::NotReady => {}
        DisplayOutcome::Failed => {
            debug!(session = %session_id, "rdp resolution request rejected");
            debouncer.sent(size);
        }
    }
}

fn thread_main(
    engine: RdpEngine,
    session_id: SessionId,
    events: mpsc::Sender<EngineEvent>,
    channels: ThreadChannels,
    cancel: CancellationToken,
    controls: Arc<Mutex<Controls>>,
) {
    let request: RdpConnectRequest = engine.request;
    let config_dir = request.config_dir.to_string_lossy().into_owned();
    let timeout_ms = u32::try_from(request.connect_timeout.as_millis()).unwrap_or(u32::MAX);
    let config = ClientConfig {
        host: &request.host,
        port: request.port,
        username: &request.username,
        password: request.password.expose(),
        domain: &request.domain,
        width: request.width,
        height: request.height,
        security: security(request.security),
        tcp_timeout_ms: timeout_ms,
        config_dir: &config_dir,
        options: channel_options(&request),
        gateway: request.gateway.as_ref().map(|gateway| GatewayConfig {
            host: &gateway.host,
            port: gateway.port,
            use_session_credentials: gateway.own_credentials.is_none(),
            username: gateway.own_credentials.as_ref().map_or("", |(user, _)| user),
            password: gateway.own_credentials.as_ref().map_or("", |(_, pw)| pw.expose()),
        }),
    };
    let frame = Arc::clone(&engine.frame);
    let callbacks = Callbacks {
        session_id,
        host: request.host.clone(),
        port: request.port,
        gateway: request.gateway.as_ref().map(|g| (g.host.clone(), g.port)),
        frame: engine.frame,
        signal: engine.signal,
        events: events.clone(),
        verifier: engine.verifier,
        runtime: engine.runtime,
        cancel: cancel.clone(),
    };
    let mut client = match RdpClient::new(&config, Box::new(callbacks)) {
        Ok(client) => client,
        Err(err) => {
            send_status(
                &events,
                SessionStatus::Failed(SessionFailure::new(FailureKind::Internal, err.to_string())),
            );
            return;
        }
    };
    {
        let mut controls = controls.lock().unwrap_or_else(PoisonError::into_inner);
        controls.abort = Some(client.abort_handle());
        controls.wake = Some(client.wake_handle());
    }
    // A cancellation that happened before the handles were published.
    if cancel.is_cancelled() {
        drop(controls.lock().map(|mut c| *c = Controls::default()));
        return;
    }

    match client.connect() {
        Ok(()) => {}
        Err(err) => {
            if !cancel.is_cancelled() {
                info!(session = %session_id, error = %err.name, "rdp connection failed");
                reset_cursor(&frame);
                send_status(
                    &events,
                    SessionStatus::Failed(map_connect_error(
                        &err,
                        request
                            .gateway
                            .as_ref()
                            .is_some_and(|g| g.own_credentials.is_some()),
                    )),
                );
            }
            drop(controls.lock().map(|mut c| *c = Controls::default()));
            return;
        }
    }
    info!(session = %session_id, "rdp session connected");
    if request.channels.clipboard {
        // Lets the view offer local clipboard text (never read otherwise).
        // Sent before the status so that the view redrawn for "connected"
        // already sees it.
        let _ = events.blocking_send(EngineEvent::ClipboardSharing(true));
    }
    if client.options().files_enabled() {
        let _ = events.blocking_send(EngineEvent::FileClipboard(true));
    }
    send_status(&events, SessionStatus::Connected);

    let mut debouncer = ResizeDebouncer::default();
    let mut last_progress = None;
    loop {
        if cancel.is_cancelled() {
            break;
        }
        // Before the input queue, so that a paste typed right after the
        // view got focus follows the clipboard announcement.
        apply_local_clipboard(&mut client, session_id, &channels.clipboard);
        apply_local_files(&mut client, &channels.files, &events);
        while let Ok(input) = channels.inputs.try_recv() {
            apply_input(&mut client, input, &events);
        }
        if channels.release_due.swap(false, Ordering::SeqCst) {
            client.release_all();
        }
        apply_resize(&mut client, session_id, &channels.resize, &mut debouncer);
        let outcome = client.process(PROCESS_TIMEOUT_MS);
        forward_remote_clipboard(&mut client, session_id, &events);
        forward_file_clipboard(&mut client, &events, &mut last_progress);
        match outcome {
            ProcessOutcome::Running => {}
            ProcessOutcome::Disconnected(reason) => {
                if !cancel.is_cancelled() {
                    info!(session = %session_id, reason = ?reason, "rdp session ended by server or network");
                    reset_cursor(&frame);
                    send_status(&events, SessionStatus::Disconnected);
                }
                break;
            }
        }
    }
    // Forbid aborts/wakes, then disconnect and free native resources.
    drop(controls.lock().map(|mut c| *c = Controls::default()));
    // FreeRDP resets the pointer while disconnecting; nothing to notify then.
    reset_cursor(&frame);
    drop(client);
    debug!(session = %session_id, "rdp thread finished");
}

#[cfg(test)]
mod tests {
    use protocol_api::SessionEngine;
    use tokio_util::task::TaskTracker;

    use super::*;

    #[tokio::test]
    async fn detaching_the_forwarder_keeps_the_worker_tracked_through_join() {
        let workers = TaskTracker::new();
        let (done, done_rx) = oneshot::channel();
        let (release, gate) = std_mpsc::channel();
        let thread = std::thread::spawn(move || {
            done.send(()).expect("loop finished");
            // The thread has signalled completion but is still unwinding.
            let _ = gate.recv_timeout(Duration::from_secs(5));
        });
        let joined = tokio::spawn(join_thread(thread, done_rx, Some(workers.token())));
        drop(joined);
        workers.close();
        assert!(
            tokio::time::timeout(Duration::from_millis(20), workers.wait())
                .await
                .is_err()
        );
        release.send(()).expect("worker still running");
        tokio::time::timeout(Duration::from_secs(5), workers.wait())
            .await
            .expect("joined");
    }

    #[tokio::test]
    async fn a_panicking_worker_releases_its_token_and_reports_failure() {
        let workers = TaskTracker::new();
        let (done, done_rx) = oneshot::channel();
        let thread = std::thread::spawn(move || {
            let _guard = done;
            panic!("simulated native loop panic");
        });
        assert!(!join_thread(thread, done_rx, Some(workers.token())).await);
        assert!(workers.is_empty());
    }

    fn err(name: &str) -> ConnectError {
        ConnectError {
            code: 1,
            name: name.into(),
            certificate_rejected: false,
            gateway_certificate_rejected: false,
            credentials_required: false,
            gateway_credentials_required: false,
            channel_policy_violation: false,
        }
    }

    #[test]
    fn a_release_is_never_lost_when_the_queue_is_full() {
        let key = |down| RdpInput::Key {
            scancode: 0x1d,
            extended: false,
            down,
        };
        let (tx, rx) = std_mpsc::sync_channel(2);
        let due = AtomicBool::new(false);
        assert!(queue_input(&tx, &due, key(true)).is_ok());
        assert!(queue_input(&tx, &due, key(true)).is_ok());
        // Other inputs are dropped without a trace.
        assert!(queue_input(&tx, &due, key(false)).is_err());
        assert!(!due.load(Ordering::SeqCst));
        assert!(queue_input(&tx, &due, RdpInput::ReleaseAll).is_err());
        assert!(due.load(Ordering::SeqCst), "remembered for the RDP thread");

        // Still full: nothing overtakes the release.
        assert!(queue_input(&tx, &due, key(true)).is_err());
        assert!(due.load(Ordering::SeqCst));

        // Room again: the release goes first.
        assert_eq!(rx.try_iter().count(), 2);
        assert!(queue_input(&tx, &due, key(true)).is_ok());
        assert!(!due.load(Ordering::SeqCst));
        assert_eq!(
            rx.try_iter().collect::<Vec<_>>(),
            [RdpInput::ReleaseAll, key(true)]
        );
    }

    #[test]
    fn channel_policy_violation_is_reported_before_other_causes() {
        let mut violation = err("FREERDP_ERROR_PRE_CONNECT_FAILED");
        violation.channel_policy_violation = true;
        violation.certificate_rejected = true;
        let failure = map_connect_error(&violation, false);
        assert_eq!(failure.kind, FailureKind::Internal);
    }

    #[test]
    fn clipboard_limits_agree_across_layers() {
        assert_eq!(
            rdp_ffi::MAX_CLIPBOARD_TEXT_BYTES,
            protocol_api::MAX_CLIPBOARD_TEXT_BYTES
        );
    }

    #[test]
    fn cursor_limits_agree_across_layers() {
        assert_eq!(
            rdp_ffi::MAX_POINTER_DIMENSION,
            protocol_api::cursor::MAX_CURSOR_DIMENSION
        );
    }

    struct NoTrust;

    impl TrustVerifier for NoTrust {
        fn verify_ssh_host_key(
            &self,
            _: SessionId,
            _: protocol_api::SshHostKey,
        ) -> protocol_api::BoxFuture<'static, TrustOutcome> {
            Box::pin(async { TrustOutcome::Rejected })
        }

        fn verify_rdp_certificate(
            &self,
            _: SessionId,
            _: RdpCertificate,
        ) -> protocol_api::BoxFuture<'static, TrustOutcome> {
            Box::pin(async { TrustOutcome::Rejected })
        }

        fn verify_tls_certificate(
            &self,
            _: SessionId,
            _: protocol_api::TlsCertificate,
        ) -> protocol_api::BoxFuture<'static, TrustOutcome> {
            Box::pin(async { TrustOutcome::Rejected })
        }
    }

    /// Records the certificates it is asked about and trusts them.
    #[derive(Default)]
    struct Recorder(Mutex<Vec<RdpCertificate>>);

    impl TrustVerifier for Recorder {
        fn verify_ssh_host_key(
            &self,
            _: SessionId,
            _: protocol_api::SshHostKey,
        ) -> protocol_api::BoxFuture<'static, TrustOutcome> {
            Box::pin(async { TrustOutcome::Rejected })
        }

        fn verify_rdp_certificate(
            &self,
            _: SessionId,
            certificate: RdpCertificate,
        ) -> protocol_api::BoxFuture<'static, TrustOutcome> {
            self.0.lock().expect("lock").push(certificate);
            Box::pin(async { TrustOutcome::Trusted })
        }

        fn verify_tls_certificate(
            &self,
            _: SessionId,
            _: protocol_api::TlsCertificate,
        ) -> protocol_api::BoxFuture<'static, TrustOutcome> {
            Box::pin(async { TrustOutcome::Rejected })
        }
    }

    #[test]
    fn gateway_certificates_are_verified_under_the_gateway_endpoint() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("runtime");
        let recorder = Arc::new(Recorder::default());
        let callbacks = |gateway: Option<(String, u16)>| Callbacks {
            session_id: SessionId::new(),
            host: "server.example.test".into(),
            port: 3389,
            gateway,
            frame: SharedFrame::default(),
            signal: Arc::new(RenderSignal::default()),
            events: mpsc::channel(8).0,
            verifier: Arc::clone(&recorder) as Arc<dyn TrustVerifier>,
            runtime: runtime.handle().clone(),
            cancel: CancellationToken::new(),
        };
        let info = |gateway| CertificateInfo {
            common_name: "cn".into(),
            subject: "CN=cn".into(),
            issuer: "CN=ca".into(),
            fingerprint: "aa:bb".into(),
            name_mismatch: false,
            changed: false,
            gateway,
        };
        let mut with_gateway = callbacks(Some(("gw.example.test".into(), 8443)));
        assert!(with_gateway.verify_certificate(info(true)));
        assert!(with_gateway.verify_certificate(info(false)));
        // Without a gateway, a gateway certificate is refused unasked.
        assert!(!callbacks(None).verify_certificate(info(true)));
        let seen = recorder.0.lock().expect("lock");
        let endpoints: Vec<_> = seen
            .iter()
            .map(|c| (c.host.as_str(), c.port, c.gateway))
            .collect();
        assert_eq!(
            endpoints,
            [
                ("gw.example.test", 8443, true),
                ("server.example.test", 3389, false)
            ]
        );
    }

    #[test]
    fn cursor_changes_are_published_and_notified_once() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("runtime");
        let frame = SharedFrame::default();
        let signal = Arc::new(RenderSignal::default());
        let (events, mut rx) = mpsc::channel(8);
        let mut callbacks = Callbacks {
            session_id: SessionId::new(),
            host: String::new(),
            port: 0,
            gateway: None,
            frame: Arc::clone(&frame),
            signal: Arc::clone(&signal),
            events,
            verifier: Arc::new(NoTrust),
            runtime: runtime.handle().clone(),
            cancel: CancellationToken::new(),
        };
        callbacks.on_resize(4, 4);
        assert!(matches!(rx.try_recv(), Ok(EngineEvent::OutputReady)));
        signal.clear();
        let generation = frame.lock().expect("lock").generation();
        let mut image = rdp_ffi::PointerImage {
            width: 1,
            height: 1,
            hotspot: (9, 9),
            bgra: vec![1, 2, 3, 4],
        };

        callbacks.on_cursor(CursorUpdate::Image(&image));
        assert!(matches!(rx.try_recv(), Ok(EngineEvent::OutputReady)));
        signal.clear();
        match frame.lock().expect("lock").cursor() {
            RemoteCursor::Image(image) => {
                assert_eq!((image.hotspot(), image.pixels()), ((0, 0), &[1, 2, 3, 4][..]));
            }
            other => panic!("unexpected cursor {other:?}"),
        }
        // Selected again by the server: nothing changes.
        callbacks.on_cursor(CursorUpdate::Image(&image));
        assert!(rx.try_recv().is_err());

        callbacks.on_cursor(CursorUpdate::Hidden);
        assert!(matches!(rx.try_recv(), Ok(EngineEvent::OutputReady)));
        signal.clear();
        assert_eq!(*frame.lock().expect("lock").cursor(), RemoteCursor::Hidden);

        // An inconsistent image is shown as the default cursor.
        image.bgra.pop();
        callbacks.on_cursor(CursorUpdate::Image(&image));
        assert!(matches!(rx.try_recv(), Ok(EngineEvent::OutputReady)));
        assert_eq!(*frame.lock().expect("lock").cursor(), RemoteCursor::Default);
        assert_eq!(frame.lock().expect("lock").generation(), generation);
    }

    /// Connects to a port where nothing listens: a (re)connection forgets
    /// the cursor of the previous one and is visible to the view.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_connection_resets_the_cursor() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("addr").port();
        drop(listener);
        let dir = tempfile::tempdir().expect("tempdir");
        let frame = SharedFrame::default();
        frame.lock().expect("lock").set_cursor(RemoteCursor::Hidden);
        let engine = RdpEngine {
            request: RdpConnectRequest {
                host: "127.0.0.1".into(),
                port,
                username: "user".into(),
                password: domain::SecretString::from("pw"),
                domain: String::new(),
                width: 800,
                height: 600,
                security: RdpSecurityMode::Negotiate,
                connect_timeout: Duration::from_secs(5),
                config_dir: dir.path().to_path_buf(),
                channels: crate::RdpChannelOptions::default(),
                gateway: None,
            },
            frame: Arc::clone(&frame),
            signal: Arc::new(RenderSignal::default()),
            verifier: Arc::new(NoTrust),
            runtime: Handle::current(),
        };
        let (events, mut rx) = mpsc::channel(8);
        let (_commands, commands) = mpsc::channel(8);
        let workers = TaskTracker::new();
        let engine = tokio::spawn(Box::new(engine).run_tracked(
            EngineContext {
                session_id: SessionId::new(),
                events,
                commands,
                cancel: CancellationToken::new(),
            },
            workers.token(),
        ));
        let first = rx.recv().await.expect("event");
        assert!(matches!(first, EngineEvent::Status(SessionStatus::Connecting)));
        {
            let frame = frame.lock().expect("lock");
            assert_eq!(*frame.cursor(), RemoteCursor::Default);
            assert_eq!(frame.connection(), 1);
        }
        let last = tokio::time::timeout(Duration::from_secs(30), rx.recv())
            .await
            .expect("in time")
            .expect("event");
        assert!(matches!(last, EngineEvent::Status(SessionStatus::Failed(_))));
        engine.await.expect("engine task");
        assert!(workers.is_empty());
    }

    #[test]
    fn local_clipboard_slot_keeps_only_the_latest_text() {
        let slot = ClipboardSlot::default();
        for text in ["first", "second", "third"] {
            *slot.lock().expect("lock") = ClipboardText::new(text);
        }
        let latest = slot.lock().expect("lock").take().expect("text");
        assert_eq!(latest.as_str(), "third");
        assert!(slot.lock().expect("lock").is_none());
    }

    #[test]
    fn download_failures_become_notices() {
        let cancelled = failure_notice(&DownloadError::Cancelled, vec![PathBuf::from("kept")]);
        assert!(matches!(
            cancelled,
            FileNotice::SaveFailed { cancelled: true, ref saved, .. } if saved.len() == 1
        ));
        let interrupted = failure_notice(&DownloadError::Interrupted, Vec::new());
        assert!(matches!(
            interrupted,
            FileNotice::SaveFailed { cancelled: false, .. }
        ));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn local_file_offers_are_expanded_off_thread_and_latest_wins() {
        let dir = tempfile::tempdir().expect("tempdir");
        let first = dir.path().join("first.exe");
        let second = dir.path().join("second.exe");
        std::fs::write(&first, b"1").expect("write");
        std::fs::write(&second, b"22").expect("write");
        let slot = SharedFilesSlot::default();
        let controls = Arc::new(Mutex::new(Controls::default()));
        let (events, mut rx) = mpsc::channel(8);
        let cancel = CancellationToken::new();
        offer_local_files(vec![first], &slot, &controls, &events, &cancel);
        offer_local_files(vec![second], &slot, &controls, &events, &cancel);
        let list = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if let Some((sequence, list)) = slot.ready.lock().expect("lock").take() {
                    return (sequence, list);
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("expanded");
        assert_eq!(list.0, 2, "only the newest offer is kept");
        assert_eq!(list.1.total_bytes(), 2);

        // Unreadable or oversized selections are reported, never offered.
        offer_local_files(
            vec![dir.path().join("missing")],
            &slot,
            &controls,
            &events,
            &cancel,
        );
        let too_many = vec![dir.path().join("x"); MAX_OFFERED_PATHS + 1];
        let event = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .expect("event")
            .expect("open");
        assert!(matches!(
            event,
            EngineEvent::FileNotice(FileNotice::OfferRejected(_))
        ));
        offer_local_files(too_many, &slot, &controls, &events, &cancel);
        let event = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .expect("event")
            .expect("open");
        assert!(matches!(
            event,
            EngineEvent::FileNotice(FileNotice::OfferRejected(_))
        ));
        assert!(slot.ready.lock().expect("lock").is_none());
    }

    #[test]
    fn channel_options_reach_the_client_config() {
        let request = RdpConnectRequest {
            host: String::new(),
            port: 3389,
            username: String::new(),
            password: domain::SecretString::from(""),
            domain: String::new(),
            width: 800,
            height: 600,
            security: RdpSecurityMode::Negotiate,
            connect_timeout: std::time::Duration::from_secs(1),
            config_dir: std::path::PathBuf::new(),
            channels: crate::RdpChannelOptions {
                graphics_pipeline: true,
                audio: false,
                clipboard: true,
                clipboard_files: true,
            },
            gateway: None,
        };
        assert_eq!(
            channel_options(&request),
            ChannelOptions {
                graphics_pipeline: true,
                audio: false,
                clipboard: true,
                clipboard_files: true,
            }
        );
    }

    #[test]
    fn errors_are_categorized() {
        assert_eq!(
            map_connect_error(&err("FREERDP_ERROR_AUTHENTICATION_FAILED"), false).kind,
            FailureKind::Authentication
        );
        assert_eq!(
            map_connect_error(&err("FREERDP_ERROR_CONNECT_LOGON_FAILURE"), false).kind,
            FailureKind::Authentication
        );
        assert_eq!(
            map_connect_error(&err("FREERDP_ERROR_DNS_NAME_NOT_FOUND"), false).kind,
            FailureKind::Dns
        );
        assert_eq!(
            map_connect_error(&err("FREERDP_ERROR_CONNECT_FAILED"), false).kind,
            FailureKind::Network
        );
        assert_eq!(
            map_connect_error(&err("ERRCONNECT_TLS_CONNECT_FAILED"), false).kind,
            FailureKind::Protocol
        );
        assert_eq!(
            map_connect_error(&err("ERRCONNECT_CONNECT_TRANSPORT_FAILED"), false).kind,
            FailureKind::Network
        );
        assert_eq!(
            map_connect_error(&err("ERRCONNECT_ACTIVATION_TIMEOUT"), false).kind,
            FailureKind::Timeout
        );
        let mut rejected = err("FREERDP_ERROR_TLS_CONNECT_FAILED");
        rejected.certificate_rejected = true;
        assert_eq!(map_connect_error(&rejected, false).kind, FailureKind::Certificate);
        let mut missing = err("FREERDP_ERROR_CONNECT_CANCELLED");
        missing.credentials_required = true;
        assert_eq!(map_connect_error(&missing, false).kind, FailureKind::Credentials);
        let mut gateway = err("FREERDP_ERROR_CONNECT_CANCELLED");
        gateway.gateway_credentials_required = true;
        assert_eq!(
            map_connect_error(&gateway, false).kind,
            FailureKind::GatewayCredentials
        );
        let mut gateway_cert = err("FREERDP_ERROR_TLS_CONNECT_FAILED");
        gateway_cert.certificate_rejected = true;
        gateway_cert.gateway_certificate_rejected = true;
        let failure = map_connect_error(&gateway_cert, false);
        assert_eq!(failure.kind, FailureKind::Certificate);
        assert!(failure.message.contains("gateway"));
    }

    #[test]
    fn access_denied_is_not_retried_with_session_credentials_behind_an_own_account_gateway() {
        let denied = err("FREERDP_ERROR_CONNECT_ACCESS_DENIED");
        assert_eq!(
            map_connect_error(&denied, true).kind,
            FailureKind::GatewayCredentials
        );
        assert_eq!(
            map_connect_error(&denied, false).kind,
            FailureKind::Authentication
        );
        // The server's own refusals still ask for the session's credentials.
        assert_eq!(
            map_connect_error(&err("FREERDP_ERROR_CONNECT_LOGON_FAILURE"), true).kind,
            FailureKind::Authentication
        );
    }
}
