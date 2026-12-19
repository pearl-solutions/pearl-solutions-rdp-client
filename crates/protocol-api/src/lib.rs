//! Typed contracts between the session manager and protocol engines.
//!
//! The session manager is protocol-agnostic: it starts an engine with
//! [`SessionEngine::run`], forwards [`EngineCommand`]s to it and consumes
//! [`EngineEvent`]s. Protocol-specific data that the UI renders (terminal
//! grid, RDP frame buffer) is shared through a [`SessionSurface`] created
//! before the engine starts, so a reconnect keeps the same surface.
//!
//! Large outputs are never queued: engines update the shared surface and
//! raise a [`RenderSignal`], which coalesces notifications so that at most
//! one "output ready" event per session is pending at any time.

pub mod cursor;
pub mod files;
pub mod frame;
pub mod trust;

use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use domain::{SessionFailure, SessionId, SessionStatus};
use terminal_engine::TerminalEmulator;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use tokio_util::task::task_tracker::TaskTrackerToken;

pub use cursor::{CursorImage, RemoteCursor};
pub use files::{FileSlot, RemoteFs};
pub use frame::{FrameBuffer, SharedFrame};
pub use trust::{
    RdpCertificate, SshHostKey, TlsCertificate, TlsCertificateProblem, TrustOutcome, TrustVerifier,
};

/// A boxed, sendable future.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Terminal state shared between the SSH engine (writer) and the UI
/// (reader). Critical sections must stay short: no I/O while locked.
pub type SharedTerminal = Arc<Mutex<TerminalEmulator>>;

/// Capacity of the per-engine event channel. Events are small (no payload
/// for output), so this only bounds bursts of state changes.
pub const ENGINE_EVENT_CAPACITY: usize = 64;
/// Capacity of the per-engine command channel. When it is full, input is
/// rejected rather than buffered without bound.
pub const ENGINE_COMMAND_CAPACITY: usize = 256;

/// Coalescing "new output available" flag.
#[derive(Debug, Default)]
pub struct RenderSignal {
    dirty: AtomicBool,
}

impl RenderSignal {
    /// Marks the surface dirty. Returns `true` when it was clean, i.e. when
    /// the caller must emit a notification.
    pub fn mark(&self) -> bool {
        !self.dirty.swap(true, Ordering::AcqRel)
    }

    /// Clears the flag. Called by the consumer *before* reading the surface
    /// so that no update can be missed.
    pub fn clear(&self) {
        self.dirty.store(false, Ordering::Release);
    }

    /// Whether the surface changed since the last [`RenderSignal::clear`].
    pub fn is_dirty(&self) -> bool {
        self.dirty.load(Ordering::Acquire)
    }
}

/// A bidirectional byte stream (e.g. an SSH channel).
pub trait ByteStream: AsyncRead + AsyncWrite + Unpin + Send + 'static {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send + 'static> ByteStream for T {}

/// Opens additional channels on a connected SSH session (used for SFTP).
pub trait ChannelOpener: Send + Sync {
    /// Opens a session channel and starts the given subsystem.
    fn open_subsystem(&self, name: &'static str) -> BoxFuture<'static, Result<Box<dyn ByteStream>, String>>;
}

/// What the UI renders for a session.
#[derive(Clone)]
pub enum SessionSurface {
    /// Terminal-based session (SSH).
    Terminal {
        /// Terminal state.
        terminal: SharedTerminal,
        /// Coalescing output signal.
        signal: Arc<RenderSignal>,
        /// Opens extra channels while connected.
        channels: Option<Arc<dyn ChannelOpener>>,
    },
    /// Graphical session (RDP).
    Frame {
        /// Frame buffer.
        frame: SharedFrame,
        /// Coalescing output signal.
        signal: Arc<RenderSignal>,
    },
    /// File explorer session (SFTP or FTP, ADR 0021).
    Files {
        /// The remote file system while the session is connected.
        files: Arc<FileSlot>,
    },
}

impl std::fmt::Debug for SessionSurface {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SessionSurface::Terminal { .. } => f.write_str("SessionSurface::Terminal"),
            SessionSurface::Frame { .. } => f.write_str("SessionSurface::Frame"),
            SessionSurface::Files { .. } => f.write_str("SessionSurface::Files"),
        }
    }
}

/// Mouse buttons for RDP input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseButton {
    /// Left button.
    Left,
    /// Right button.
    Right,
    /// Middle button.
    Middle,
}

/// Largest clipboard text exchanged with a remote session, in UTF-8 bytes.
pub const MAX_CLIPBOARD_TEXT_BYTES: usize = 1024 * 1024;

/// Plain text exchanged through a remote clipboard (RDP clipboard
/// redirection, opt-in per profile).
///
/// The content is never printed: `Debug` only shows the length. A value is
/// never empty, never contains NUL and is at most
/// [`MAX_CLIPBOARD_TEXT_BYTES`] long.
#[derive(Clone, PartialEq, Eq)]
pub struct ClipboardText(String);

impl ClipboardText {
    /// Wraps `text`, removing NUL characters. Returns `None` when the result
    /// is empty or larger than [`MAX_CLIPBOARD_TEXT_BYTES`].
    pub fn new(text: impl Into<String>) -> Option<Self> {
        let mut text = text.into();
        if text.contains('\0') {
            text.retain(|c| c != '\0');
        }
        (!text.is_empty() && text.len() <= MAX_CLIPBOARD_TEXT_BYTES).then_some(Self(text))
    }

    /// The text.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The text, consuming the value.
    pub fn into_string(self) -> String {
        self.0
    }

    /// Length in UTF-8 bytes.
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// Always `false` (empty text is rejected by [`ClipboardText::new`]).
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl std::fmt::Debug for ClipboardText {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "ClipboardText({} bytes)", self.0.len())
    }
}

/// Largest number of paths offered at once (files dropped on a session or
/// copied in the file manager).
pub const MAX_OFFERED_PATHS: usize = 4096;

/// Files copied on the remote side (RDP file copy-paste, opt-in per
/// profile). Names are validated by the engine (safe relative names);
/// `Debug` does not print them.
#[derive(Clone, PartialEq, Eq)]
pub struct RemoteFilesSummary {
    /// Top-level names, in order (what the user copied).
    pub names: Vec<String>,
    /// Number of regular files, folders' content included.
    pub files: usize,
    /// Total size of the files, when the server sent every size.
    pub total_bytes: Option<u64>,
}

impl std::fmt::Debug for RemoteFilesSummary {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RemoteFilesSummary")
            .field("items", &self.names.len())
            .field("files", &self.files)
            .field("total_bytes", &self.total_bytes)
            .finish()
    }
}

/// Progress of a copy of the remote side's files to this computer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FileProgress {
    /// Files written completely.
    pub files_done: usize,
    /// Files to write.
    pub files_total: usize,
    /// Bytes written.
    pub bytes_done: u64,
    /// Bytes to write (sizes known so far).
    pub bytes_total: u64,
}

/// Outcome of a file copy-paste operation, reported once to the view.
#[derive(Clone, PartialEq, Eq)]
pub enum FileNotice {
    /// Local files were put on the remote clipboard: the user can paste
    /// them in the session.
    Offered {
        /// Regular files.
        files: usize,
        /// Total size.
        bytes: u64,
    },
    /// Local files could not be offered.
    OfferRejected(String),
    /// The remote files were saved on this computer. `saved` holds the
    /// top-level items created.
    Saved {
        /// Top-level items created.
        saved: Vec<PathBuf>,
        /// Regular files written.
        files: usize,
        /// Bytes written.
        bytes: u64,
    },
    /// Saving the remote files stopped. Completed files are kept (`saved`).
    SaveFailed {
        /// Why it stopped.
        reason: String,
        /// Top-level items that exist on this computer.
        saved: Vec<PathBuf>,
        /// The user cancelled it.
        cancelled: bool,
    },
}

impl std::fmt::Debug for FileNotice {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Paths are user data: only counts are printed.
        match self {
            FileNotice::Offered { files, bytes } => write!(f, "Offered({files} files, {bytes} bytes)"),
            FileNotice::OfferRejected(reason) => write!(f, "OfferRejected({reason})"),
            FileNotice::Saved { saved, files, bytes } => {
                write!(f, "Saved({} items, {files} files, {bytes} bytes)", saved.len())
            }
            FileNotice::SaveFailed {
                reason,
                saved,
                cancelled,
            } => write!(
                f,
                "SaveFailed({reason}, {} items kept, cancelled: {cancelled})",
                saved.len()
            ),
        }
    }
}

/// RDP input event, in remote desktop coordinates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RdpInput {
    /// Physical key by RDP scancode (set 1). `extended` sets KBDFLAGS_EXTENDED.
    Key {
        /// Scancode.
        scancode: u8,
        /// Extended key (E0 prefix).
        extended: bool,
        /// Pressed (`true`) or released.
        down: bool,
    },
    /// Unicode character (layout-independent text input).
    Unicode {
        /// UTF-16 code unit.
        code: u16,
        /// Pressed (`true`) or released.
        down: bool,
    },
    /// Pointer motion.
    MouseMove {
        /// X coordinate.
        x: u16,
        /// Y coordinate.
        y: u16,
    },
    /// Button press or release.
    MouseButton {
        /// Button.
        button: MouseButton,
        /// Pressed (`true`) or released.
        down: bool,
        /// X coordinate.
        x: u16,
        /// Y coordinate.
        y: u16,
    },
    /// Wheel rotation (positive = up/right), in wheel units (120 = 1 notch).
    Wheel {
        /// Rotation.
        delta: i16,
        /// Horizontal wheel.
        horizontal: bool,
        /// X coordinate.
        x: u16,
        /// Y coordinate.
        y: u16,
    },
    /// Release every key and button (sent when the view loses focus).
    ReleaseAll,
    /// Text copied on the local machine, offered to the server's clipboard.
    /// Ignored unless clipboard sharing is enabled for the session; only the
    /// latest offer is kept (no queue).
    LocalClipboard(ClipboardText),
    /// Files and folders of the local machine (dropped on the session or
    /// copied in the file manager), offered to the server's clipboard so
    /// the user can paste them. Ignored unless file copy-paste is enabled;
    /// at most [`MAX_OFFERED_PATHS`] paths; the latest offer wins.
    LocalFiles(Vec<PathBuf>),
    /// Copies the files on the server's clipboard into this local folder
    /// (never overwriting anything).
    SaveRemoteFiles(PathBuf),
    /// Stops the copy started by [`RdpInput::SaveRemoteFiles`].
    CancelFileTransfer,
}

/// Remote desktop size requested by an RDP view (dynamic resolution,
/// MS-RDPEDISP). Sizes are in device pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DisplaySize {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// Desktop scale factor in percent (100 = no scaling).
    pub scale_percent: u32,
}

impl DisplaySize {
    /// Smallest width and height accepted by MS-RDPEDISP.
    pub const MIN_SIDE: u32 = 200;
    /// Largest width and height accepted by MS-RDPEDISP.
    pub const MAX_SIDE: u32 = 8192;
    /// Smallest desktop scale factor accepted by MS-RDPEDISP.
    pub const MIN_SCALE: u32 = 100;
    /// Largest desktop scale factor accepted by MS-RDPEDISP.
    pub const MAX_SCALE: u32 = 500;

    /// Clamps the size to the ranges MS-RDPEDISP accepts: each side in
    /// `200..=8192`, an even width, and a scale factor in `100..=500`.
    pub fn normalized(self) -> Self {
        let width = self.width.clamp(Self::MIN_SIDE, Self::MAX_SIDE) & !1;
        Self {
            width,
            height: self.height.clamp(Self::MIN_SIDE, Self::MAX_SIDE),
            scale_percent: self.scale_percent.clamp(Self::MIN_SCALE, Self::MAX_SCALE),
        }
    }
}

/// Command sent to a running engine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EngineCommand {
    /// Bytes for the remote terminal.
    TerminalInput(Vec<u8>),
    /// New terminal size, in cells.
    TerminalResize {
        /// Columns.
        cols: u16,
        /// Rows.
        rows: u16,
    },
    /// RDP input.
    Rdp(RdpInput),
    /// New size of the view showing an RDP session. The engine asks the
    /// server to change the desktop resolution when it supports it; the
    /// latest request wins.
    RdpResize(DisplaySize),
}

/// Event emitted by an engine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EngineEvent {
    /// Requested status change. The session manager validates it against
    /// the state machine.
    Status(SessionStatus),
    /// New output was written to the surface (coalesced by `RenderSignal`).
    OutputReady,
    /// The remote title changed.
    TitleChanged(String),
    /// The terminal bell rang.
    Bell,
    /// Text was copied on the remote side (RDP clipboard sharing). The
    /// session manager keeps only the latest value for the view to apply.
    RemoteClipboard(ClipboardText),
    /// Whether the connected engine shares clipboard text with the remote
    /// side. Views read the local clipboard only when it does.
    ClipboardSharing(bool),
    /// Whether the connected engine copies files through the clipboard.
    /// Views read local file lists only when it does.
    FileClipboard(bool),
    /// Files on the remote clipboard changed (`None`: no files any more).
    RemoteFiles(Option<RemoteFilesSummary>),
    /// Progress of the copy of remote files (`None`: no copy running).
    FileProgress(Option<FileProgress>),
    /// Outcome of a file operation, for the user.
    FileNotice(FileNotice),
}

/// Runtime context handed to an engine.
pub struct EngineContext {
    /// Session identifier (for logs and trust prompts).
    pub session_id: SessionId,
    /// Events to the session manager.
    pub events: mpsc::Sender<EngineEvent>,
    /// Commands from the session manager.
    pub commands: mpsc::Receiver<EngineCommand>,
    /// Cancelled when the session is disconnected or closed. Engines must
    /// stop promptly and release every resource.
    pub cancel: CancellationToken,
}

impl EngineContext {
    /// Sends a status event. Returns `false` when the session manager is
    /// gone (the engine should then stop).
    pub async fn status(&self, status: SessionStatus) -> bool {
        self.events.send(EngineEvent::Status(status)).await.is_ok()
    }
}

/// A protocol engine instance, started once.
pub trait SessionEngine: Send + 'static {
    /// Runs the engine until it disconnects, fails or is cancelled.
    ///
    /// Contract:
    /// * report progress with `Status` events (`Resolving`, `Connecting`,
    ///   `Authenticating`, `Connected`);
    /// * on failure, send `Status(Failed(..))` before returning;
    /// * when the remote side closes the session, send
    ///   `Status(Disconnected)` before returning;
    /// * when `cancel` fires, release resources and return without further
    ///   status events.
    fn run(self: Box<Self>, ctx: EngineContext) -> BoxFuture<'static, ()>;

    /// Runs under supervision. Engines with workers that may outlive their
    /// future must keep the token until all such workers have stopped, even
    /// when the future is aborted. The default has no independent workers.
    fn run_tracked(self: Box<Self>, ctx: EngineContext, _worker: TaskTrackerToken) -> BoxFuture<'static, ()> {
        self.run(ctx)
    }
}

/// Creates fresh engine instances for a session (initial connection and
/// explicit reconnections). Secrets are fetched when `create` runs and are
/// not kept by the factory.
pub trait EngineFactory: Send + Sync + 'static {
    /// Creates an engine. Errors are reported as session failures.
    fn create(&self) -> BoxFuture<'static, Result<Box<dyn SessionEngine>, SessionFailure>>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn render_signal_coalesces() {
        let signal = RenderSignal::default();
        assert!(signal.mark());
        assert!(!signal.mark());
        assert!(signal.is_dirty());
        signal.clear();
        assert!(!signal.is_dirty());
        assert!(signal.mark());
    }

    fn size(width: u32, height: u32, scale_percent: u32) -> DisplaySize {
        DisplaySize {
            width,
            height,
            scale_percent,
        }
    }

    #[test]
    fn display_size_in_range_is_kept() {
        assert_eq!(size(1920, 1080, 150).normalized(), size(1920, 1080, 150));
    }

    #[test]
    fn display_size_is_clamped_to_protocol_limits() {
        assert_eq!(size(0, 0, 0).normalized(), size(200, 200, 100));
        assert_eq!(
            size(u32::MAX, u32::MAX, u32::MAX).normalized(),
            size(8192, 8192, 500)
        );
        assert_eq!(size(199, 10_000, 99).normalized(), size(200, 8192, 100));
    }

    #[test]
    fn clipboard_text_is_bounded_and_never_printed() {
        let text = ClipboardText::new("secret value").expect("text");
        assert_eq!(text.as_str(), "secret value");
        assert_eq!(text.len(), 12);
        let debug = format!("{text:?}");
        assert!(!debug.contains("secret"), "{debug}");
        let command = format!("{:?}", EngineCommand::Rdp(RdpInput::LocalClipboard(text.clone())));
        assert!(!command.contains("secret"), "{command}");
        let event = format!("{:?}", EngineEvent::RemoteClipboard(text));
        assert!(!event.contains("secret"), "{event}");
    }

    #[test]
    fn clipboard_text_rejects_empty_nul_and_oversized_input() {
        assert_eq!(ClipboardText::new(""), None);
        assert_eq!(ClipboardText::new("\0\0"), None);
        assert_eq!(
            ClipboardText::new("a\0b").map(ClipboardText::into_string),
            Some("ab".to_owned())
        );
        assert!(ClipboardText::new("x".repeat(MAX_CLIPBOARD_TEXT_BYTES)).is_some());
        assert_eq!(ClipboardText::new("x".repeat(MAX_CLIPBOARD_TEXT_BYTES + 1)), None);
    }

    #[test]
    fn file_events_never_print_names_or_paths() {
        let summary = RemoteFilesSummary {
            names: vec!["secret-report.pdf".into()],
            files: 1,
            total_bytes: Some(10),
        };
        let text = format!("{:?}", EngineEvent::RemoteFiles(Some(summary)));
        assert!(!text.contains("secret"), "{text}");
        let notice = FileNotice::Saved {
            saved: vec![PathBuf::from("/home/secret-user/Downloads/a")],
            files: 1,
            bytes: 1,
        };
        let text = format!("{notice:?}");
        assert!(!text.contains("secret"), "{text}");
        let failed = FileNotice::SaveFailed {
            reason: "interrupted".into(),
            saved: vec![PathBuf::from("/secret")],
            cancelled: false,
        };
        assert!(!format!("{failed:?}").contains("secret"));
    }

    #[test]
    fn display_width_is_even() {
        assert_eq!(size(1281, 801, 100).normalized(), size(1280, 801, 100));
        assert_eq!(size(201, 300, 100).normalized().width, 200);
    }
}
