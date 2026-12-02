//! Plain-text clipboard over the `cliprdr` static virtual channel
//! (MS-RDPECLIP), opt-in per profile (ADR 0012).
//!
//! Only `CF_UNICODETEXT` is exchanged; files, images and every other format
//! are never announced nor requested, and FreeRDP's own feature mask filters
//! file formats out as well.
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
//! result never contains NUL. Clipboard contents are never logged.

use std::ptr::{self, NonNull};
use std::sync::{Mutex, PoisonError};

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

#[derive(Default)]
struct ClipboardInner {
    /// Set between ChannelConnected and ChannelDisconnected.
    channel: Option<CliprdrPtr>,
    /// Capabilities and the initial format list were sent (after the
    /// server's Monitor Ready PDU).
    ready: bool,
    /// Local text offered to the server, already encoded.
    local: Option<Vec<u8>>,
    /// A data request for the server's text is in flight.
    request_pending: bool,
    /// The server announced new text while a request was in flight.
    request_again: bool,
    /// Latest text received from the server, not yet taken by the engine.
    incoming: Option<String>,
}

/// State of the clipboard channel, shared with FreeRDP callbacks (see the
/// module documentation).
#[derive(Default)]
pub struct ClipboardChannel {
    inner: Mutex<ClipboardInner>,
}

/// Result of [`crate::RdpClient::offer_clipboard_text`].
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
    fn lock(&self) -> std::sync::MutexGuard<'_, ClipboardInner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Stores local text and announces it when the channel is ready.
    pub(crate) fn offer(&self, text: &str) -> ClipboardOffer {
        let Some(encoded) = encode_clipboard_text(text) else {
            return ClipboardOffer::Rejected;
        };
        let mut inner = self.lock();
        inner.local = Some(encoded);
        match (&inner.channel, inner.ready) {
            (Some(channel), true) => {
                // SAFETY: the interface is valid while stored (see
                // `CliprdrPtr`); the mutex is held for the whole call.
                let sent = unsafe { send_format_list(channel.0.as_ptr(), true) };
                if sent {
                    ClipboardOffer::Announced
                } else {
                    ClipboardOffer::Pending
                }
            }
            _ => ClipboardOffer::Pending,
        }
    }

    /// Latest text received from the server, if any (latest wins).
    pub(crate) fn take_incoming(&self) -> Option<String> {
        self.lock().incoming.take()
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
        }
        inner.channel = Some(CliprdrPtr(iface));
        inner.ready = false;
        inner.request_pending = false;
        inner.request_again = false;
    }

    /// Called on ChannelDisconnected for `cliprdr`.
    pub(crate) fn detach(&self) {
        let mut inner = self.lock();
        inner.channel = None;
        inner.ready = false;
        inner.request_pending = false;
        inner.request_again = false;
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

/// Sends the client capabilities: version 2, long format names, and no file
/// or lock support.
///
/// # Safety
/// `ctx` must be a valid cliprdr interface.
unsafe fn send_capabilities(ctx: *mut sys::CliprdrClientContext) -> bool {
    let mut general = sys::CLIPRDR_GENERAL_CAPABILITY_SET {
        capabilitySetType: sys::CB_CAPSTYPE_GENERAL as u16,
        capabilitySetLength: sys::CB_CAPSTYPE_GENERAL_LEN as u16,
        version: sys::CB_CAPS_VERSION_2,
        generalFlags: sys::CB_USE_LONG_FORMAT_NAMES,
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

/// Announces `CF_UNICODETEXT` (or an empty list).
///
/// # Safety
/// `ctx` must be a valid cliprdr interface.
unsafe fn send_format_list(ctx: *mut sys::CliprdrClientContext, has_text: bool) -> bool {
    let mut format = sys::CLIPRDR_FORMAT {
        formatId: CF_UNICODETEXT,
        formatName: ptr::null_mut(),
    };
    let list = sys::CLIPRDR_FORMAT_LIST {
        common: header(CB_FORMAT_LIST, 0, 0),
        numFormats: u32::from(has_text),
        formats: if has_text {
            ptr::from_mut(&mut format)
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
unsafe fn send_data_request(ctx: *mut sys::CliprdrClientContext) -> bool {
    let request = sys::CLIPRDR_FORMAT_DATA_REQUEST {
        common: header(CB_FORMAT_DATA_REQUEST, 0, 4),
        requestedFormatId: CF_UNICODETEXT,
    };
    // SAFETY: valid interface; FreeRDP reads the request during the call.
    unsafe {
        match (*ctx).ClientFormatDataRequest {
            Some(send) => send(ctx, &request) == sys::CHANNEL_RC_OK,
            None => false,
        }
    }
}

/// Answers a server data request: the encoded text, or a failure response
/// (`data` is `None`).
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
            if !send_capabilities(ctx) {
                return sys::CHANNEL_RC_OK;
            }
            let has_text = inner.local.is_some();
            inner.ready = send_format_list(ctx, has_text);
        }
        sys::CHANNEL_RC_OK
    })
}

/// The server's clipboard changed. Always acknowledged; text is requested
/// when the server offers `CF_UNICODETEXT`.
unsafe extern "C" fn on_server_format_list(
    ctx: *mut sys::CliprdrClientContext,
    list: *const sys::CLIPRDR_FORMAT_LIST,
) -> u32 {
    guard(sys::CHANNEL_RC_OK, || {
        // SAFETY: FreeRDP passes the configured interface and a valid list
        // whose `formats` array holds `numFormats` entries.
        unsafe {
            let Some(channel) = channel_of(ctx) else {
                return sys::CHANNEL_RC_OK;
            };
            let has_text = list.as_ref().is_some_and(|list| {
                !list.formats.is_null()
                    && std::slice::from_raw_parts(list.formats, list.numFormats as usize)
                        .iter()
                        .any(|f| f.formatId == CF_UNICODETEXT)
            });
            let mut inner = channel.lock();
            let status = send_format_list_response(ctx, true);
            // The server owns the clipboard now: the local offer is stale.
            inner.local = None;
            if has_text {
                if inner.request_pending {
                    inner.request_again = true;
                } else {
                    inner.request_pending = send_data_request(ctx);
                }
            }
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

/// The server pastes: answer with the local text when it asks for
/// `CF_UNICODETEXT`, fail otherwise. Every request gets an answer.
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
            let wants_text = request
                .as_ref()
                .is_some_and(|r| r.requestedFormatId == CF_UNICODETEXT);
            let inner = channel.lock();
            let data = if wants_text { inner.local.as_deref() } else { None };
            send_data_response(ctx, data)
        }
    })
}

/// Text requested by `on_server_format_list` arrived.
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
            if !inner.request_pending {
                // Unsolicited or late: ignore.
                return sys::CHANNEL_RC_OK;
            }
            inner.request_pending = false;
            if let Some(response) = response.as_ref() {
                let ok = u32::from(response.common.msgFlags) & sys::CB_RESPONSE_OK != 0
                    && u32::from(response.common.msgFlags) & sys::CB_RESPONSE_FAIL == 0;
                let len = response.common.dataLen as usize;
                if ok && !response.requestedFormatData.is_null() && len <= MAX_CLIPBOARD_WIRE_BYTES {
                    let bytes = std::slice::from_raw_parts(response.requestedFormatData, len);
                    if let Some(text) = decode_clipboard_text(bytes) {
                        inner.incoming = Some(text);
                    }
                }
            }
            if inner.request_again {
                inner.request_again = false;
                inner.request_pending = send_data_request(ctx);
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
}
