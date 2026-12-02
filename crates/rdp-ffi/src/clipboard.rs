//! Clipboard over the `cliprdr` static virtual channel (MS-RDPECLIP),
//! opt-in per profile: plain text (ADR 0012) and, as a separate option,
//! files (ADR 0013).
//!
//! Only `CF_UNICODETEXT` and, when files are enabled,
//! `FileGroupDescriptorW` with its file contents are exchanged. Images and
//! every other format are never announced nor requested, and FreeRDP's own
//! feature mask filters file formats out unless files are enabled.
//!
//! Files:
//! * this computer → server: the files are announced; the server asks for
//!   their list, sizes and byte ranges, which are read from disk on the
//!   engine thread. Only entries of the current offer are ever read.
//! * server → this computer: the server's file list is fetched when it
//!   announces files, validated as untrusted input, and reported to the
//!   engine. Nothing is written until the user asks for it
//!   ([`crate::RdpClient::save_remote_files`]); the download then runs
//!   chunk by chunk ([`crate::clipboard_files::Download`]).
//!
//! # Threading
//!
//! The engine sets `THREADING_FLAGS_DISABLE_THREADS`, so FreeRDP's cliprdr
//! plugin processes server PDUs inside `freerdp_check_event_handles`, on the
//! engine thread (`channels/client/addin.c`, `channel_client_post_message`).
//! The state is nevertheless kept behind a mutex in a [`ClipboardChannel`]
//! shared through an `Arc` that outlives the native context (the same
//! pattern as `DisplayControl`), so a callback arriving on another thread
//! would still be free of data races. The mutex is held while FreeRDP's
//! client functions are called: they only queue PDUs
//! (`FreeRDP_VirtualChannelWriteEx` → `MessageQueue_Dispatch`) and never call
//! back into this module.
//!
//! # Limits
//!
//! Text is limited to [`MAX_CLIPBOARD_TEXT_BYTES`] (UTF-8). Larger remote
//! data is ignored, larger local text is not offered. Remote text stops at
//! the first NUL character (the end of a `CF_UNICODETEXT` string), so the
//! result never contains NUL. A file list holds at most
//! [`MAX_CLIPBOARD_FILES`] entries and a file contents chunk at most
//! [`MAX_CHUNK_BYTES`]. Clipboard contents and file names are never logged.

use std::ffi::CStr;
use std::path::{Path, PathBuf};
use std::ptr::{self, NonNull};
use std::sync::{Mutex, PoisonError};

use crate::clipboard_files::{
    ContentsRequest, Download, DownloadError, DownloadProgress, DownloadStep, FILE_DESCRIPTOR_SIZE,
    FILE_GROUP_DESCRIPTOR_W, FILECONTENTS_RANGE, FILECONTENTS_SIZE, FileServer, LocalFileList,
    MAX_CHUNK_BYTES, MAX_CLIPBOARD_FILES, RemoteFileList, decode_file_list, encode_file_list,
};
use crate::{guard, sys};

/// Largest clipboard text accepted in either direction, in UTF-8 bytes.
pub const MAX_CLIPBOARD_TEXT_BYTES: usize = 1024 * 1024;
/// Largest `CF_UNICODETEXT` payload decoded from the server: any text that
/// fits in [`MAX_CLIPBOARD_TEXT_BYTES`] fits here (UTF-16 needs at most two
/// bytes per UTF-8 byte), plus the terminating NUL.
pub const MAX_CLIPBOARD_WIRE_BYTES: usize = 2 * MAX_CLIPBOARD_TEXT_BYTES + 2;

/// `CF_UNICODETEXT` (UTF-16LE, NUL-terminated) from `winuser.h`/`winpr/user.h`.
pub(crate) const CF_UNICODETEXT: u32 = 13;
/// `CB_FORMAT_LIST` message type (MS-RDPECLIP 2.2.1).
const CB_FORMAT_LIST: u16 = 0x0002;
/// `CB_FORMAT_LIST_RESPONSE` message type.
const CB_FORMAT_LIST_RESPONSE: u16 = 0x0003;
/// `CB_FORMAT_DATA_REQUEST` message type.
const CB_FORMAT_DATA_REQUEST: u16 = 0x0004;
/// `CB_FORMAT_DATA_RESPONSE` message type.
const CB_FORMAT_DATA_RESPONSE: u16 = 0x0005;
/// `CB_CLIP_CAPS` message type.
const CB_CLIP_CAPS: u16 = 0x0007;
/// `CB_FILECONTENTS_REQUEST` message type.
const CB_FILECONTENTS_REQUEST: u16 = 0x0008;
/// `CB_FILECONTENTS_RESPONSE` message type.
const CB_FILECONTENTS_RESPONSE: u16 = 0x0009;
/// `CB_STREAM_FILECLIP_ENABLED` general capability flag.
const CB_STREAM_FILECLIP_ENABLED: u32 = 0x0000_0004;
/// `CB_FILECLIP_NO_FILE_PATHS` general capability flag.
const CB_FILECLIP_NO_FILE_PATHS: u32 = 0x0000_0008;
/// `CB_HUGE_FILE_SUPPORT_ENABLED` general capability flag.
const CB_HUGE_FILE_SUPPORT_ENABLED: u32 = 0x0000_0020;
/// Identifier this client gives to `FileGroupDescriptorW` (a registered
/// format: any value in `0xC000..=0xFFFF`).
const LOCAL_FILE_FORMAT_ID: u32 = 0xC0BC;
/// Largest `FileGroupDescriptorW` payload accepted from the server.
const MAX_FILE_LIST_WIRE_BYTES: usize = 4 + MAX_CLIPBOARD_FILES * FILE_DESCRIPTOR_SIZE;

/// Decodes a `CF_UNICODETEXT` payload received from the server.
///
/// Returns `None` when the payload is larger than
/// [`MAX_CLIPBOARD_WIRE_BYTES`], when the decoded text is larger than
/// [`MAX_CLIPBOARD_TEXT_BYTES`], or when it is empty. Decoding stops at the
/// first NUL code unit; an odd trailing byte is ignored and unpaired
/// surrogates become U+FFFD. Line endings are kept as sent (CRLF on
/// Windows servers).
pub fn decode_clipboard_text(bytes: &[u8]) -> Option<String> {
    if bytes.len() > MAX_CLIPBOARD_WIRE_BYTES {
        return None;
    }
    let units = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| u16::from_le_bytes(*pair))
        .take_while(|unit| *unit != 0);
    let text: String = char::decode_utf16(units)
        .map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER))
        .collect();
    (!text.is_empty() && text.len() <= MAX_CLIPBOARD_TEXT_BYTES).then_some(text)
}

/// Encodes local text as a `CF_UNICODETEXT` payload: NUL characters are
/// removed, bare line feeds become CRLF (the Windows convention), and a
/// terminating NUL is appended.
///
/// Returns `None` for text larger than [`MAX_CLIPBOARD_TEXT_BYTES`] (before
/// conversion) or empty once NUL characters are removed.
pub fn encode_clipboard_text(text: &str) -> Option<Vec<u8>> {
    if text.len() > MAX_CLIPBOARD_TEXT_BYTES {
        return None;
    }
    let mut units: Vec<u16> = Vec::with_capacity(text.len() + 1);
    let mut previous = '\0';
    for c in text.chars().filter(|c| *c != '\0') {
        if c == '\n' && previous != '\r' {
            units.push(u16::from(b'\r'));
        }
        let mut buffer = [0u16; 2];
        units.extend_from_slice(c.encode_utf16(&mut buffer));
        previous = c;
    }
    if units.is_empty() {
        return None;
    }
    units.push(0);
    Some(units.iter().flat_map(|unit| unit.to_le_bytes()).collect())
}

/// Pointer to FreeRDP's cliprdr client interface.
struct CliprdrPtr(NonNull<sys::CliprdrClientContext>);

// SAFETY: the interface is owned by FreeRDP's cliprdr plugin and stays valid
// between the ChannelConnected and ChannelDisconnected events. It is only
// used while the `ClipboardChannel::inner` mutex is held, and the disconnect
// handler clears it under the same mutex.
unsafe impl Send for CliprdrPtr {}

/// What this computer currently offers on the server's clipboard.
enum LocalOffer {
    /// `CF_UNICODETEXT`, already encoded.
    Text(Vec<u8>),
    /// Files (`FileGroupDescriptorW`), with the encoded descriptor list.
    Files { list: LocalFileList, encoded: Vec<u8> },
}

/// A format of the server's clipboard that this client fetches.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RemoteFormat {
    Text,
    /// `FileGroupDescriptorW`, with the identifier the server gave it.
    Files(u32),
}

impl RemoteFormat {
    fn id(self) -> u32 {
        match self {
            RemoteFormat::Text => CF_UNICODETEXT,
            RemoteFormat::Files(id) => id,
        }
    }
}

/// Progress or outcome of a download of the server's files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DownloadEvent {
    /// Still copying.
    Progress(DownloadProgress),
    /// Every file was written. `saved` holds the top-level items created.
    Completed {
        /// Top-level items created in the destination folder.
        saved: Vec<PathBuf>,
        /// Final counters.
        progress: DownloadProgress,
    },
    /// The copy stopped. Completed files are kept (`saved`).
    Failed {
        /// Why it stopped.
        error: DownloadError,
        /// Top-level items that exist in the destination folder.
        saved: Vec<PathBuf>,
    },
}

impl DownloadEvent {
    fn is_final(&self) -> bool {
        !matches!(self, DownloadEvent::Progress(_))
    }
}

#[derive(Default)]
struct ClipboardInner {
    /// Set between ChannelConnected and ChannelDisconnected.
    channel: Option<CliprdrPtr>,
    /// Capabilities and the initial format list were sent (after the
    /// server's Monitor Ready PDU).
    ready: bool,
    /// File copy-paste is enabled for this session.
    files_enabled: bool,
    /// What this computer offers to the server.
    local: Option<LocalOffer>,
    /// Reads offered local files for the server.
    file_server: FileServer,
    /// Data request in flight.
    pending: Option<RemoteFormat>,
    /// The server announced a new clipboard while a request was in flight:
    /// its response is outdated.
    pending_stale: bool,
    /// Formats still to fetch from the current server clipboard.
    queue: Vec<RemoteFormat>,
    /// Latest text received from the server, not yet taken by the engine.
    incoming: Option<String>,
    /// Files on the server's clipboard (validated), if any.
    remote_files: Option<RemoteFileList>,
    /// `remote_files` changed since the engine last looked.
    remote_files_changed: bool,
    /// Download of the server's files in progress.
    download: Option<Download>,
    /// Latest download progress or outcome, not yet taken by the engine.
    download_event: Option<DownloadEvent>,
    /// Next stream identifier for file contents requests.
    next_stream: u32,
}

impl ClipboardInner {
    fn set_download_event(&mut self, event: DownloadEvent) {
        // An outcome is never replaced by a later progress report.
        if event.is_final() || !self.download_event.as_ref().is_some_and(DownloadEvent::is_final) {
            self.download_event = Some(event);
        }
    }

    /// Stops the download in progress, keeping completed files.
    fn stop_download(&mut self, error: DownloadError) {
        if let Some(mut download) = self.download.take() {
            download.abort();
            let saved = download.existing();
            self.set_download_event(DownloadEvent::Failed { error, saved });
        }
    }

    /// The server's clipboard is no longer what was announced: forget its
    /// files and stop any download of them.
    fn forget_remote_files(&mut self) {
        self.stop_download(DownloadError::Interrupted);
        if self.remote_files.take().is_some() {
            self.remote_files_changed = true;
        }
    }

    /// Sends the next queued data request when none is in flight.
    ///
    /// # Safety
    /// `ctx` must be a valid cliprdr interface.
    unsafe fn request_next(&mut self, ctx: *mut sys::CliprdrClientContext) {
        if self.pending.is_some() {
            return;
        }
        while !self.queue.is_empty() {
            let format = self.queue.remove(0);
            // SAFETY: guaranteed by the caller.
            if unsafe { send_data_request(ctx, format.id()) } {
                self.pending = Some(format);
                self.pending_stale = false;
                return;
            }
        }
    }

    /// Runs the download until it needs the server, then sends that
    /// request. Disk I/O happens here, on the engine thread.
    ///
    /// # Safety
    /// `ctx` must be a valid cliprdr interface.
    unsafe fn drive_download(&mut self, ctx: *mut sys::CliprdrClientContext) {
        let Some(download) = self.download.as_mut() else {
            return;
        };
        match download.next() {
            Ok(DownloadStep::Request(request)) => {
                let progress = download.progress();
                // SAFETY: guaranteed by the caller.
                if unsafe { send_contents_request(ctx, request) } {
                    self.set_download_event(DownloadEvent::Progress(progress));
                } else {
                    self.stop_download(DownloadError::Interrupted);
                }
            }
            Ok(DownloadStep::Done) => {
                let progress = download.progress();
                let saved = download.saved().to_vec();
                self.download = None;
                self.set_download_event(DownloadEvent::Completed { saved, progress });
            }
            Err(error) => self.stop_download(error),
        }
    }
}

/// State of the clipboard channel, shared with FreeRDP callbacks (see the
/// module documentation).
#[derive(Default)]
pub struct ClipboardChannel {
    inner: Mutex<ClipboardInner>,
}

/// Result of [`crate::RdpClient::offer_clipboard_text`] and
/// [`crate::RdpClient::offer_clipboard_files`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClipboardOffer {
    /// The text was announced to the server.
    Announced,
    /// The text is kept and announced once the channel is ready.
    Pending,
    /// The text is empty or larger than [`MAX_CLIPBOARD_TEXT_BYTES`].
    Rejected,
    /// Clipboard sharing is disabled for this session.
    Disabled,
}

impl ClipboardChannel {
    /// A channel; `files_enabled` allows file copy-paste (ADR 0013).
    pub(crate) fn new(files_enabled: bool) -> Self {
        Self {
            inner: Mutex::new(ClipboardInner {
                files_enabled,
                next_stream: 1,
                ..ClipboardInner::default()
            }),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, ClipboardInner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn announce(inner: &mut ClipboardInner) -> ClipboardOffer {
        // This computer owns the clipboard now: the server's files are no
        // longer available.
        inner.forget_remote_files();
        inner.file_server.close();
        match (&inner.channel, inner.ready) {
            (Some(channel), true) => {
                let format = LocalFormat::of(inner.local.as_ref());
                // SAFETY: the interface is valid while stored (see
                // `CliprdrPtr`); the mutex is held for the whole call.
                if unsafe { send_format_list(channel.0.as_ptr(), format) } {
                    ClipboardOffer::Announced
                } else {
                    ClipboardOffer::Pending
                }
            }
            _ => ClipboardOffer::Pending,
        }
    }

    /// Stores local text and announces it when the channel is ready.
    pub(crate) fn offer(&self, text: &str) -> ClipboardOffer {
        let Some(encoded) = encode_clipboard_text(text) else {
            return ClipboardOffer::Rejected;
        };
        let mut inner = self.lock();
        inner.local = Some(LocalOffer::Text(encoded));
        Self::announce(&mut inner)
    }

    /// Stores local files and announces them when the channel is ready.
    pub(crate) fn offer_files(&self, list: LocalFileList) -> ClipboardOffer {
        let mut inner = self.lock();
        if !inner.files_enabled {
            return ClipboardOffer::Disabled;
        }
        if list.files().is_empty() {
            return ClipboardOffer::Rejected;
        }
        let encoded = encode_file_list(&list);
        inner.local = Some(LocalOffer::Files { list, encoded });
        Self::announce(&mut inner)
    }

    /// Latest text received from the server, if any (latest wins).
    pub(crate) fn take_incoming(&self) -> Option<String> {
        self.lock().incoming.take()
    }

    /// The server's file list when it changed since the last call:
    /// `Some(None)` means the server's clipboard no longer holds files.
    pub(crate) fn take_remote_files(&self) -> Option<Option<RemoteFileList>> {
        let mut inner = self.lock();
        if !inner.remote_files_changed {
            return None;
        }
        inner.remote_files_changed = false;
        Some(inner.remote_files.clone())
    }

    /// Starts copying the server's files into `destination`. Blocking I/O
    /// (folder creation). A download already in progress is stopped.
    pub(crate) fn start_download(&self, destination: &Path) -> Result<(), DownloadError> {
        let mut inner = self.lock();
        inner.stop_download(DownloadError::Interrupted);
        let Some(list) = inner.remote_files.clone() else {
            return Err(DownloadError::Interrupted);
        };
        let Some(ctx) = inner.channel.as_ref().map(|c| c.0.as_ptr()) else {
            return Err(DownloadError::Interrupted);
        };
        let first_stream = inner.next_stream;
        // Room for one stream identifier per entry and per size request.
        inner.next_stream = inner
            .next_stream
            .wrapping_add(u32::try_from(list.files().len() * 1024).unwrap_or(u32::MAX / 2));
        let download = Download::new(list, destination, first_stream)?;
        inner.download_event = None;
        inner.download = Some(download);
        // SAFETY: the interface is valid while stored; mutex held.
        unsafe { inner.drive_download(ctx) };
        Ok(())
    }

    /// Stops the download in progress (completed files are kept).
    pub(crate) fn cancel_download(&self) {
        self.lock().stop_download(DownloadError::Cancelled);
    }

    /// Latest download progress or outcome, if any.
    pub(crate) fn take_download_event(&self) -> Option<DownloadEvent> {
        self.lock().download_event.take()
    }

    /// Called on ChannelConnected for `cliprdr`.
    ///
    /// # Safety
    /// `iface` must be the cliprdr client interface given by FreeRDP, valid
    /// until the matching ChannelDisconnected event, and `self` must outlive
    /// that interface (it is stored in its `custom` field).
    pub(crate) unsafe fn attach(&self, iface: NonNull<sys::CliprdrClientContext>) {
        let mut inner = self.lock();
        // SAFETY: guaranteed by the caller; the callbacks below have the
        // signatures FreeRDP declares in `freerdp/client/cliprdr.h`.
        unsafe {
            let ctx = iface.as_ptr();
            (*ctx).custom = ptr::from_ref(self).cast_mut().cast();
            (*ctx).MonitorReady = Some(on_monitor_ready);
            (*ctx).ServerFormatList = Some(on_server_format_list);
            (*ctx).ServerFormatListResponse = Some(on_server_format_list_response);
            (*ctx).ServerFormatDataRequest = Some(on_server_format_data_request);
            (*ctx).ServerFormatDataResponse = Some(on_server_format_data_response);
            (*ctx).ServerFileContentsRequest = Some(on_server_file_contents_request);
            (*ctx).ServerFileContentsResponse = Some(on_server_file_contents_response);
        }
        inner.channel = Some(CliprdrPtr(iface));
        inner.ready = false;
        inner.pending = None;
        inner.queue.clear();
    }

    /// Called on ChannelDisconnected for `cliprdr`.
    pub(crate) fn detach(&self) {
        let mut inner = self.lock();
        inner.channel = None;
        inner.ready = false;
        inner.pending = None;
        inner.queue.clear();
        inner.file_server.close();
        inner.forget_remote_files();
    }
}

/// # Safety
/// `ctx` must be null or a cliprdr interface whose `custom` field was set by
/// [`ClipboardChannel::attach`].
unsafe fn channel_of(ctx: *mut sys::CliprdrClientContext) -> Option<&'static ClipboardChannel> {
    // SAFETY: guaranteed by the caller; the 'static lifetime is confined to
    // the callback's duration (the channel outlives the native context).
    unsafe { ctx.as_ref()?.custom.cast::<ClipboardChannel>().as_ref() }
}

fn header(msg_type: u16, msg_flags: u16, data_len: u32) -> sys::CLIPRDR_HEADER {
    sys::CLIPRDR_HEADER {
        msgType: msg_type,
        msgFlags: msg_flags,
        dataLen: data_len,
    }
}

/// Sends the client capabilities: version 2, long format names, no lock
/// support, and the stream file clipboard when files are enabled (FreeRDP
/// keeps only the flags the server also announced).
///
/// # Safety
/// `ctx` must be a valid cliprdr interface.
unsafe fn send_capabilities(ctx: *mut sys::CliprdrClientContext, files: bool) -> bool {
    let mut flags = sys::CB_USE_LONG_FORMAT_NAMES;
    if files {
        flags |= CB_STREAM_FILECLIP_ENABLED | CB_FILECLIP_NO_FILE_PATHS | CB_HUGE_FILE_SUPPORT_ENABLED;
    }
    let mut general = sys::CLIPRDR_GENERAL_CAPABILITY_SET {
        capabilitySetType: sys::CB_CAPSTYPE_GENERAL as u16,
        capabilitySetLength: sys::CB_CAPSTYPE_GENERAL_LEN as u16,
        version: sys::CB_CAPS_VERSION_2,
        generalFlags: flags,
    };
    let capabilities = sys::CLIPRDR_CAPABILITIES {
        common: header(CB_CLIP_CAPS, 0, 0),
        cCapabilitiesSets: 1,
        capabilitySets: ptr::from_mut(&mut general).cast(),
    };
    // SAFETY: valid interface; FreeRDP reads `capabilities` and the general
    // set it points to during the call only.
    unsafe {
        match (*ctx).ClientCapabilities {
            Some(send) => send(ctx, &capabilities) == sys::CHANNEL_RC_OK,
            None => false,
        }
    }
}

/// The format this computer announces.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LocalFormat {
    Nothing,
    Text,
    Files,
}

impl LocalFormat {
    fn of(offer: Option<&LocalOffer>) -> Self {
        match offer {
            None => LocalFormat::Nothing,
            Some(LocalOffer::Text(_)) => LocalFormat::Text,
            Some(LocalOffer::Files { .. }) => LocalFormat::Files,
        }
    }
}

/// Announces `CF_UNICODETEXT`, `FileGroupDescriptorW`, or an empty list.
///
/// # Safety
/// `ctx` must be a valid cliprdr interface.
unsafe fn send_format_list(ctx: *mut sys::CliprdrClientContext, format: LocalFormat) -> bool {
    let name = c"FileGroupDescriptorW";
    let mut entry = match format {
        LocalFormat::Nothing | LocalFormat::Text => sys::CLIPRDR_FORMAT {
            formatId: CF_UNICODETEXT,
            formatName: ptr::null_mut(),
        },
        // FreeRDP copies the name; it is never written through.
        LocalFormat::Files => sys::CLIPRDR_FORMAT {
            formatId: LOCAL_FILE_FORMAT_ID,
            formatName: name.as_ptr().cast_mut(),
        },
    };
    let has_format = format != LocalFormat::Nothing;
    let list = sys::CLIPRDR_FORMAT_LIST {
        common: header(CB_FORMAT_LIST, 0, 0),
        numFormats: u32::from(has_format),
        formats: if has_format {
            ptr::from_mut(&mut entry)
        } else {
            ptr::null_mut()
        },
    };
    // SAFETY: valid interface; FreeRDP copies the list during the call.
    unsafe {
        match (*ctx).ClientFormatList {
            Some(send) => send(ctx, &list) == sys::CHANNEL_RC_OK,
            None => false,
        }
    }
}

/// # Safety
/// `ctx` must be a valid cliprdr interface.
unsafe fn send_format_list_response(ctx: *mut sys::CliprdrClientContext, ok: bool) -> u32 {
    let flags = if ok {
        sys::CB_RESPONSE_OK
    } else {
        sys::CB_RESPONSE_FAIL
    };
    let response = sys::CLIPRDR_FORMAT_LIST_RESPONSE {
        common: header(CB_FORMAT_LIST_RESPONSE, flags as u16, 0),
    };
    // SAFETY: valid interface; FreeRDP reads the response during the call.
    unsafe {
        match (*ctx).ClientFormatListResponse {
            Some(send) => send(ctx, &response),
            None => sys::CHANNEL_RC_OK,
        }
    }
}

/// # Safety
/// `ctx` must be a valid cliprdr interface.
unsafe fn send_data_request(ctx: *mut sys::CliprdrClientContext, format_id: u32) -> bool {
    let request = sys::CLIPRDR_FORMAT_DATA_REQUEST {
        common: header(CB_FORMAT_DATA_REQUEST, 0, 4),
        requestedFormatId: format_id,
    };
    // SAFETY: valid interface; FreeRDP reads the request during the call.
    unsafe {
        match (*ctx).ClientFormatDataRequest {
            Some(send) => send(ctx, &request) == sys::CHANNEL_RC_OK,
            None => false,
        }
    }
}

/// Answers a server data request: the data, or a failure response (`data`
/// is `None`).
///
/// # Safety
/// `ctx` must be a valid cliprdr interface.
unsafe fn send_data_response(ctx: *mut sys::CliprdrClientContext, data: Option<&[u8]>) -> u32 {
    let (flags, len, ptr) = match data.and_then(|d| u32::try_from(d.len()).ok().map(|len| (d, len))) {
        Some((data, len)) => (sys::CB_RESPONSE_OK, len, data.as_ptr()),
        None => (sys::CB_RESPONSE_FAIL, 0, ptr::null()),
    };
    let response = sys::CLIPRDR_FORMAT_DATA_RESPONSE {
        common: header(CB_FORMAT_DATA_RESPONSE, flags as u16, len),
        requestedFormatData: ptr,
    };
    // SAFETY: valid interface; FreeRDP copies `len` bytes from `ptr`, which
    // points to a live buffer of that length (or is null with length 0).
    unsafe {
        match (*ctx).ClientFormatDataResponse {
            Some(send) => send(ctx, &response),
            None => sys::CHANNEL_RC_OK,
        }
    }
}

/// Asks the server for part of one of its files.
///
/// # Safety
/// `ctx` must be a valid cliprdr interface.
unsafe fn send_contents_request(ctx: *mut sys::CliprdrClientContext, request: ContentsRequest) -> bool {
    // Truncation intended: the position is split into two 32-bit halves.
    let message = sys::CLIPRDR_FILE_CONTENTS_REQUEST {
        common: header(CB_FILECONTENTS_REQUEST, 0, 24),
        streamId: request.stream_id,
        listIndex: request.list_index,
        dwFlags: request.flags,
        nPositionLow: request.position as u32,
        nPositionHigh: (request.position >> 32) as u32,
        cbRequested: request.size,
        haveClipDataId: 0,
        clipDataId: 0,
    };
    // SAFETY: valid interface; FreeRDP serializes the request during the
    // call.
    unsafe {
        match (*ctx).ClientFileContentsRequest {
            Some(send) => send(ctx, &message) == sys::CHANNEL_RC_OK,
            None => false,
        }
    }
}

/// Answers a server file contents request: the data, or a failure.
///
/// # Safety
/// `ctx` must be a valid cliprdr interface.
unsafe fn send_contents_response(
    ctx: *mut sys::CliprdrClientContext,
    stream_id: u32,
    data: Option<&[u8]>,
) -> u32 {
    let (flags, len, ptr) = match data.and_then(|d| u32::try_from(d.len()).ok().map(|len| (d, len))) {
        Some((data, len)) => (sys::CB_RESPONSE_OK, len, data.as_ptr()),
        None => (sys::CB_RESPONSE_FAIL, 0, ptr::null()),
    };
    let response = sys::CLIPRDR_FILE_CONTENTS_RESPONSE {
        common: header(CB_FILECONTENTS_RESPONSE, flags as u16, len.saturating_add(4)),
        streamId: stream_id,
        cbRequested: len,
        requestedData: ptr,
    };
    // SAFETY: valid interface; FreeRDP copies `len` bytes from `ptr`, which
    // points to a live buffer of that length (or is null with length 0).
    unsafe {
        match (*ctx).ClientFileContentsResponse {
            Some(send) => send(ctx, &response),
            None => sys::CHANNEL_RC_OK,
        }
    }
}

/// Server Monitor Ready: send our capabilities and the initial format list
/// (MS-RDPECLIP 1.3.2.1).
unsafe extern "C" fn on_monitor_ready(
    ctx: *mut sys::CliprdrClientContext,
    _monitor_ready: *const sys::CLIPRDR_MONITOR_READY,
) -> u32 {
    guard(sys::CHANNEL_RC_OK, || {
        // SAFETY: FreeRDP passes the interface `attach` configured.
        let Some(channel) = (unsafe { channel_of(ctx) }) else {
            return sys::CHANNEL_RC_OK;
        };
        let mut inner = channel.lock();
        // SAFETY: valid interface for the duration of the callback.
        unsafe {
            if !send_capabilities(ctx, inner.files_enabled) {
                return sys::CHANNEL_RC_OK;
            }
            let format = LocalFormat::of(inner.local.as_ref());
            inner.ready = send_format_list(ctx, format);
        }
        sys::CHANNEL_RC_OK
    })
}

/// Formats of a server format list that this client fetches: files first
/// (when enabled), then text.
fn wanted_formats(formats: &[(u32, Option<&CStr>)], files_enabled: bool) -> Vec<RemoteFormat> {
    let mut wanted = Vec::with_capacity(2);
    if files_enabled
        && let Some((id, _)) = formats
            .iter()
            .find(|(_, name)| name.is_some_and(|n| n.to_bytes() == FILE_GROUP_DESCRIPTOR_W.as_bytes()))
    {
        wanted.push(RemoteFormat::Files(*id));
    }
    if formats.iter().any(|(id, _)| *id == CF_UNICODETEXT) {
        wanted.push(RemoteFormat::Text);
    }
    wanted
}

/// The server's clipboard changed. Always acknowledged; its text and, when
/// enabled, its file list are requested.
unsafe extern "C" fn on_server_format_list(
    ctx: *mut sys::CliprdrClientContext,
    list: *const sys::CLIPRDR_FORMAT_LIST,
) -> u32 {
    guard(sys::CHANNEL_RC_OK, || {
        // SAFETY: FreeRDP passes the configured interface and a valid list
        // whose `formats` array holds `numFormats` entries, each name being
        // null or a NUL-terminated string.
        unsafe {
            let Some(channel) = channel_of(ctx) else {
                return sys::CHANNEL_RC_OK;
            };
            let formats: Vec<(u32, Option<&CStr>)> = list
                .as_ref()
                .filter(|list| !list.formats.is_null())
                .map(|list| {
                    std::slice::from_raw_parts(list.formats, list.numFormats as usize)
                        .iter()
                        .map(|f| {
                            let name = (!f.formatName.is_null()).then(|| CStr::from_ptr(f.formatName));
                            (f.formatId, name)
                        })
                        .collect()
                })
                .unwrap_or_default();
            let mut inner = channel.lock();
            let status = send_format_list_response(ctx, true);
            // The server owns the clipboard now: the local offer is stale,
            // and so are the server's previous files.
            inner.local = None;
            inner.file_server.close();
            inner.forget_remote_files();
            let wanted = wanted_formats(&formats, inner.files_enabled);
            inner.queue = wanted;
            if inner.pending.is_some() {
                inner.pending_stale = true;
            }
            inner.request_next(ctx);
            status
        }
    })
}

unsafe extern "C" fn on_server_format_list_response(
    _ctx: *mut sys::CliprdrClientContext,
    _response: *const sys::CLIPRDR_FORMAT_LIST_RESPONSE,
) -> u32 {
    sys::CHANNEL_RC_OK
}

/// The server pastes: answer with the local text or file list when it asks
/// for the format offered, fail otherwise. Every request gets an answer.
unsafe extern "C" fn on_server_format_data_request(
    ctx: *mut sys::CliprdrClientContext,
    request: *const sys::CLIPRDR_FORMAT_DATA_REQUEST,
) -> u32 {
    guard(sys::CHANNEL_RC_OK, || {
        // SAFETY: FreeRDP passes the configured interface and a valid
        // request.
        unsafe {
            if ctx.is_null() {
                return sys::CHANNEL_RC_OK;
            }
            let Some(channel) = channel_of(ctx) else {
                // Not attached: still answer so the server does not wait.
                return send_data_response(ctx, None);
            };
            let format = request.as_ref().map(|r| r.requestedFormatId);
            let inner = channel.lock();
            let data = match (&inner.local, format) {
                (Some(LocalOffer::Text(text)), Some(CF_UNICODETEXT)) => Some(text.as_slice()),
                (Some(LocalOffer::Files { encoded, .. }), Some(LOCAL_FILE_FORMAT_ID))
                    if inner.files_enabled =>
                {
                    Some(encoded.as_slice())
                }
                _ => None,
            };
            send_data_response(ctx, data)
        }
    })
}

/// Data requested by `on_server_format_list` arrived.
unsafe extern "C" fn on_server_format_data_response(
    ctx: *mut sys::CliprdrClientContext,
    response: *const sys::CLIPRDR_FORMAT_DATA_RESPONSE,
) -> u32 {
    guard(sys::CHANNEL_RC_OK, || {
        // SAFETY: FreeRDP passes the configured interface and a response
        // whose data holds `dataLen` bytes (or is null).
        unsafe {
            let Some(channel) = channel_of(ctx) else {
                return sys::CHANNEL_RC_OK;
            };
            let mut inner = channel.lock();
            let Some(format) = inner.pending.take() else {
                // Unsolicited or late: ignore.
                return sys::CHANNEL_RC_OK;
            };
            let stale = std::mem::take(&mut inner.pending_stale);
            if let Some(response) = response.as_ref().filter(|_| !stale) {
                let ok = u32::from(response.common.msgFlags) & sys::CB_RESPONSE_OK != 0
                    && u32::from(response.common.msgFlags) & sys::CB_RESPONSE_FAIL == 0;
                let len = response.common.dataLen as usize;
                let limit = match format {
                    RemoteFormat::Text => MAX_CLIPBOARD_WIRE_BYTES,
                    RemoteFormat::Files(_) => MAX_FILE_LIST_WIRE_BYTES,
                };
                if ok && !response.requestedFormatData.is_null() && len <= limit {
                    let bytes = std::slice::from_raw_parts(response.requestedFormatData, len);
                    match format {
                        RemoteFormat::Text => {
                            if let Some(text) = decode_clipboard_text(bytes) {
                                inner.incoming = Some(text);
                            }
                        }
                        RemoteFormat::Files(_) => {
                            // Names are untrusted: the list is validated
                            // as a whole and never logged. A refused list
                            // is not offered to the user.
                            if let Ok(list) = decode_file_list(bytes) {
                                inner.remote_files = Some(list);
                                inner.remote_files_changed = true;
                            }
                        }
                    }
                }
            }
            inner.request_next(ctx);
            sys::CHANNEL_RC_OK
        }
    })
}

/// The server pastes files offered by this computer: answer with the size
/// or a range of one of them. Only entries of the current offer are read.
unsafe extern "C" fn on_server_file_contents_request(
    ctx: *mut sys::CliprdrClientContext,
    request: *const sys::CLIPRDR_FILE_CONTENTS_REQUEST,
) -> u32 {
    guard(sys::CHANNEL_RC_OK, || {
        // SAFETY: FreeRDP passes the configured interface and a valid
        // request.
        unsafe {
            if ctx.is_null() {
                return sys::CHANNEL_RC_OK;
            }
            let Some(request) = request.as_ref() else {
                return sys::CHANNEL_RC_OK;
            };
            let Some(channel) = channel_of(ctx) else {
                return send_contents_response(ctx, request.streamId, None);
            };
            let mut inner = channel.lock();
            let ClipboardInner {
                local,
                file_server,
                files_enabled,
                ..
            } = &mut *inner;
            let data = match local {
                Some(LocalOffer::Files { list, .. }) if *files_enabled => {
                    let index = request.listIndex as usize;
                    if request.dwFlags & FILECONTENTS_SIZE != 0 {
                        FileServer::size(list, index)
                            .ok()
                            .map(|size| size.to_le_bytes().to_vec())
                    } else if request.dwFlags & FILECONTENTS_RANGE != 0 {
                        let position =
                            (u64::from(request.nPositionHigh) << 32) | u64::from(request.nPositionLow);
                        file_server.read(list, index, position, request.cbRequested).ok()
                    } else {
                        None
                    }
                }
                _ => None,
            };
            send_contents_response(ctx, request.streamId, data.as_deref())
        }
    })
}

/// Part of a server file requested by the download arrived.
unsafe extern "C" fn on_server_file_contents_response(
    ctx: *mut sys::CliprdrClientContext,
    response: *const sys::CLIPRDR_FILE_CONTENTS_RESPONSE,
) -> u32 {
    guard(sys::CHANNEL_RC_OK, || {
        // SAFETY: FreeRDP passes the configured interface and a response
        // whose data holds `cbRequested` bytes (or is null).
        unsafe {
            let Some(channel) = channel_of(ctx) else {
                return sys::CHANNEL_RC_OK;
            };
            let Some(response) = response.as_ref() else {
                return sys::CHANNEL_RC_OK;
            };
            let mut inner = channel.lock();
            let Some(download) = inner.download.as_mut() else {
                return sys::CHANNEL_RC_OK;
            };
            let flags = u32::from(response.common.msgFlags);
            let ok = flags & sys::CB_RESPONSE_OK != 0 && flags & sys::CB_RESPONSE_FAIL == 0;
            let len = response.cbRequested as usize;
            let data: &[u8] = if ok && !response.requestedData.is_null() && len <= MAX_CHUNK_BYTES as usize {
                std::slice::from_raw_parts(response.requestedData, len)
            } else if ok && len > 0 {
                // More than this client ever requests.
                inner.stop_download(DownloadError::Protocol);
                return sys::CHANNEL_RC_OK;
            } else {
                &[]
            };
            match download.on_response(response.streamId, ok, data) {
                Ok(true) => inner.drive_download(ctx),
                Ok(false) => {}
                Err(error) => inner.stop_download(error),
            }
            sys::CHANNEL_RC_OK
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn utf16(text: &str) -> Vec<u8> {
        text.encode_utf16().flat_map(u16::to_le_bytes).collect()
    }

    #[test]
    fn decodes_nul_terminated_utf16() {
        let mut bytes = utf16("héllo 🌍\r\nworld");
        bytes.extend_from_slice(&[0, 0]);
        assert_eq!(
            decode_clipboard_text(&bytes).as_deref(),
            Some("héllo 🌍\r\nworld")
        );
    }

    #[test]
    fn decoding_stops_at_the_first_nul() {
        let mut bytes = utf16("visible");
        bytes.extend_from_slice(&[0, 0]);
        bytes.extend_from_slice(&utf16("hidden"));
        let text = decode_clipboard_text(&bytes).expect("text");
        assert_eq!(text, "visible");
        assert!(!text.contains('\0'));
    }

    #[test]
    fn decoding_tolerates_malformed_input() {
        // Odd trailing byte.
        let mut bytes = utf16("ab");
        bytes.push(0x41);
        assert_eq!(decode_clipboard_text(&bytes).as_deref(), Some("ab"));
        // Unpaired surrogate.
        let bytes = [0x00, 0xD8, 0x41, 0x00];
        assert_eq!(decode_clipboard_text(&bytes).as_deref(), Some("\u{FFFD}A"));
        // Empty, only a terminator, or a single byte.
        assert_eq!(decode_clipboard_text(&[]), None);
        assert_eq!(decode_clipboard_text(&[0, 0]), None);
        assert_eq!(decode_clipboard_text(&[0x41]), None);
    }

    #[test]
    fn oversized_remote_text_is_rejected() {
        let too_long = vec![0x41u8; MAX_CLIPBOARD_WIRE_BYTES + 2];
        assert_eq!(decode_clipboard_text(&too_long), None);
        // Fits the wire limit but decodes to more than the text limit
        // (three UTF-8 bytes per UTF-16 unit).
        let wide: Vec<u8> = std::iter::repeat_n(utf16("€"), MAX_CLIPBOARD_TEXT_BYTES / 3 + 1)
            .flatten()
            .collect();
        assert!(wide.len() <= MAX_CLIPBOARD_WIRE_BYTES);
        assert_eq!(decode_clipboard_text(&wide), None);
        // The largest ASCII text fits.
        let mut max = [0x41u8, 0x00].repeat(MAX_CLIPBOARD_TEXT_BYTES);
        max.extend_from_slice(&[0, 0]);
        assert_eq!(
            decode_clipboard_text(&max).map(|t| t.len()),
            Some(MAX_CLIPBOARD_TEXT_BYTES)
        );
    }

    #[test]
    fn encodes_utf16le_with_crlf_and_terminator() {
        let bytes = encode_clipboard_text("a\nb\r\nc 🌍").expect("encoded");
        let mut expected = utf16("a\r\nb\r\nc 🌍");
        expected.extend_from_slice(&[0, 0]);
        assert_eq!(bytes, expected);
    }

    #[test]
    fn encoding_strips_nul_and_rejects_empty_or_oversized_text() {
        let bytes = encode_clipboard_text("a\0b").expect("encoded");
        let mut expected = utf16("ab");
        expected.extend_from_slice(&[0, 0]);
        assert_eq!(bytes, expected);
        assert_eq!(encode_clipboard_text(""), None);
        assert_eq!(encode_clipboard_text("\0\0"), None);
        assert_eq!(
            encode_clipboard_text(&"x".repeat(MAX_CLIPBOARD_TEXT_BYTES + 1)),
            None
        );
        assert!(encode_clipboard_text(&"x".repeat(MAX_CLIPBOARD_TEXT_BYTES)).is_some());
    }

    #[test]
    fn round_trip_through_the_wire_format() {
        for text in ["plain", "ligne 1\r\nligne 2", "混合 text ✓", "tab\tend"] {
            let bytes = encode_clipboard_text(text).expect("encoded");
            assert!(bytes.len() <= MAX_CLIPBOARD_WIRE_BYTES);
            assert_eq!(decode_clipboard_text(&bytes).as_deref(), Some(text));
        }
    }

    #[test]
    fn local_text_waits_for_the_channel() {
        let channel = ClipboardChannel::default();
        assert_eq!(channel.offer("text"), ClipboardOffer::Pending);
        assert_eq!(channel.offer(""), ClipboardOffer::Rejected);
        // The previous valid offer is kept.
        assert!(channel.lock().local.is_some());
        assert_eq!(channel.take_incoming(), None);
        channel.detach();
        assert!(channel.lock().channel.is_none());
    }

    fn local_files() -> (tempfile::TempDir, LocalFileList) {
        let dir = tempfile::tempdir().expect("tempdir");
        let file = dir.path().join("tool.exe");
        std::fs::write(&file, b"MZ").expect("write");
        let list = crate::clipboard_files::collect_local_files(&[file]).expect("collect");
        (dir, list)
    }

    #[test]
    fn files_are_offered_only_when_enabled() {
        let (_dir, list) = local_files();
        let disabled = ClipboardChannel::new(false);
        assert_eq!(disabled.offer_files(list.clone()), ClipboardOffer::Disabled);
        assert!(disabled.lock().local.is_none());

        let enabled = ClipboardChannel::new(true);
        assert_eq!(enabled.offer_files(list.clone()), ClipboardOffer::Pending);
        assert!(matches!(enabled.lock().local, Some(LocalOffer::Files { .. })));
        assert_eq!(
            enabled.offer_files(LocalFileList::default()),
            ClipboardOffer::Rejected
        );
        // Text replaces files (one local clipboard).
        assert_eq!(enabled.offer("text"), ClipboardOffer::Pending);
        assert!(matches!(enabled.lock().local, Some(LocalOffer::Text(_))));
    }

    #[test]
    fn server_files_are_fetched_only_when_enabled() {
        let name = c"FileGroupDescriptorW";
        let other = c"HTML Format";
        let formats = [
            (CF_UNICODETEXT, None),
            (0xC123, Some(other)),
            (0xC0FF, Some(name)),
        ];
        assert_eq!(
            wanted_formats(&formats, true),
            vec![RemoteFormat::Files(0xC0FF), RemoteFormat::Text]
        );
        assert_eq!(wanted_formats(&formats, false), vec![RemoteFormat::Text]);
        assert_eq!(wanted_formats(&formats[1..], false), vec![]);
        assert_eq!(wanted_formats(&[], true), vec![]);
    }

    #[test]
    fn downloads_need_server_files_and_an_open_channel() {
        let dir = tempfile::tempdir().expect("tempdir");
        let channel = ClipboardChannel::new(true);
        assert_eq!(channel.take_remote_files(), None);
        assert_eq!(
            channel.start_download(dir.path()),
            Err(DownloadError::Interrupted)
        );
        // Files announced by the server, but the channel is closed.
        {
            let mut inner = channel.lock();
            inner.remote_files = Some(RemoteFileList::default());
            inner.remote_files_changed = true;
        }
        assert_eq!(channel.take_remote_files(), Some(Some(RemoteFileList::default())));
        assert_eq!(channel.take_remote_files(), None);
        assert_eq!(
            channel.start_download(dir.path()),
            Err(DownloadError::Interrupted)
        );
        // Detaching forgets them and reports the change.
        channel.detach();
        assert_eq!(channel.take_remote_files(), Some(None));
        channel.cancel_download();
        assert_eq!(channel.take_download_event(), None);
    }

    #[test]
    fn a_download_outcome_is_never_replaced_by_progress() {
        let mut inner = ClipboardInner::default();
        let progress = DownloadProgress::default();
        inner.set_download_event(DownloadEvent::Progress(progress));
        inner.set_download_event(DownloadEvent::Failed {
            error: DownloadError::Cancelled,
            saved: vec![],
        });
        inner.set_download_event(DownloadEvent::Progress(progress));
        assert!(matches!(
            inner.download_event,
            Some(DownloadEvent::Failed {
                error: DownloadError::Cancelled,
                ..
            })
        ));
    }
}
