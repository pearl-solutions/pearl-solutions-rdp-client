# 0012 — RDP graphics pipeline, audio playback and text clipboard

- Date: 2026-12-02
- Status: accepted (clipboard files: superseded by ADR 0013, which adds
  opt-in file copy-paste; files stay off unless that option is ticked).
  *Note 2026-12-20: the "off by default" statements below are superseded
  by ADR 0017: new profiles have the graphics pipeline, audio, text
  clipboard and file copy-paste on; existing and imported profiles are
  unchanged. The gateway is a profile setting since ADR 0024.*

## Context
ADR 0002 disabled every RDP channel except Display Control (ADR 0011). The
product now wants three capabilities, each **opt-in per profile and off by
default** (AGENTS.md §4: redirections stay disabled unless the user enables
them):

1. the graphics pipeline (MS-RDPEGFX, `rdpgfx` dynamic channel);
2. playback of the remote session's sound (`rdpsnd`);
3. a plain-text clipboard in both directions (`cliprdr`, MS-RDPECLIP).

Three facts from the FreeRDP 3.32.2 sources shaped the design:

- **Channel threads.** By default `drdynvc` processes dynamic channel PDUs on
  its own thread (`channels/drdynvc/client/drdynvc_main.c`,
  `VirtualChannelEntryEx` sets `drdynvc->async` unless
  `FreeRDP_SynchronousDynamicChannels` is set;
  `drdynvc_virtual_channel_event_data_received` then posts to
  `drdynvc_virtual_channel_client_thread`). The cliprdr plugin processes its
  PDUs on a thread created by `channel_client_create_handler`
  (`channels/client/addin.c`) unless `FreeRDP_ThreadingFlags` contains
  `THREADING_FLAGS_DISABLE_THREADS`. With the GDI handlers of the graphics
  pipeline, surface commands call `update_begin_paint`/`update_end_paint`
  (`libfreerdp/gdi/gfx.c`, `gdi_OutputUpdate`) and `ResetGraphics` calls
  `update->DesktopResize` (`gdi_ResetGraphics`), i.e. our `BeginPaint`,
  `EndPaint` and `DesktopResize` callbacks, which use the engine's
  `CallbackState` through `&mut`. Left asynchronous, they would race with the
  engine thread.
- **Static channels are delivered synchronously.** `freerdp_channels_data`
  (`libfreerdp/core/client.c`) calls the channel's open-event procedure
  directly from the transport receive path, i.e. inside
  `freerdp_check_event_handles` on the thread that calls it. Channel writes
  are queued (`FreeRDP_VirtualChannelWriteEx` → `MessageQueue_Dispatch`) and
  flushed by `freerdp_channels_check_fds` in the same function.
- **Sound loads device redirection.** `freerdp_client_load_addins`
  (`client/common/cmdline.c`) turns `DeviceRedirection` on whenever `rdpsnd`
  is loaded, and also whenever `SupportHeartbeatPdu`, `NetworkAutoDetect` or
  `SupportMultitransport` is on. The first two default to on
  (`libfreerdp/core/settings.c`), so `rdpdr` (with a "fake" sound backend)
  was already loaded before this change, with an empty device list. `rdpdr`
  only announces devices from `FreeRDP_DeviceArray` (`rdpdr_add_devices`,
  `channels/rdpdr/client/rdpdr_main.c`); drives are added there only from
  `DrivesToRedirect`, `RedirectDrives` or `RedirectHomeDrive`, printers and
  smart cards only from their `Redirect*` flags.

## Options
Threading:
1. Keep FreeRDP's channel threads and protect every piece of state touched
   by `BeginPaint`/`EndPaint`/`DesktopResize` and the clipboard callbacks with
   locks. FreeRDP's own update lock serialises paints, but not
   `DesktopResize`, the certificate callback or the clipboard plugin's
   internal flags, which its client functions read from the caller's thread.
2. Make the channels synchronous so that every callback that reaches our
   code runs on the engine thread inside `freerdp_check_event_handles`.

Clipboard plumbing:
1. New field on `SessionSurface::Frame` (shared slot between engine and
   view). Rejected: the surface is built in `application/src/services.rs`.
2. Typed events: `RdpInput::LocalClipboard` (UI → engine) and
   `EngineEvent::RemoteClipboard` / `EngineEvent::ClipboardSharing` (engine →
   session manager), with the session manager keeping the latest remote text
   for the view to take.

## Decision
Threading option 2 and clipboard option 2.

- `RdpOptions` gains `graphics_pipeline`, `audio` and `clipboard`
  (`#[serde(default)]`, all `false`): profiles stored before this change load
  unchanged and keep every channel off. The profile editor shows one checkbox
  per option with a one-line description. Imported profiles never enable
  audio or clipboard (`RdpOptions::without_redirections`); the user must tick
  them again.
- `rdp-ffi` (the only crate calling FreeRDP) sets, for every connection:
  `SynchronousDynamicChannels = TRUE`, `ThreadingFlags =
  THREADING_FLAGS_DISABLE_THREADS`, `SynchronousStaticChannels = FALSE`.
  Dynamic channels (Display Control, graphics pipeline, dynamic sound) and
  the clipboard are then processed on the engine thread. The sound channel
  keeps its own playback thread (`rdpsnd->async`), which only talks to the
  audio backend and never calls into our code. `rdpdr` keeps its thread too;
  it never calls into our code either.
- Forced off in every case: drives, home drive, printers, smart cards,
  serial and parallel ports, WebAuthn, microphone (`AudioCapture`),
  multitransport, gateway (superseded by ADR 0024: on for profiles with a
  gateway), auto-reconnect, H.264/AVC444 and the persistent
  bitmap cache (it would write screen fragments to disk). `RedirectClipboard`,
  `AudioPlayback` and `SupportGraphicsPipeline` follow the profile;
  `ClipboardFeatureMask` allows text in both directions and no files.
- `rdp-ffi` replaces `instance->LoadChannels` (set by FreeRDP just before
  `ClientNew`) with a wrapper that calls `freerdp_client_load_channels` and
  then re-reads the settings. The connection is refused before any network
  traffic if a forbidden redirection is on, if `DeviceCount` is not zero, if
  clipboard files are allowed, or if the clipboard, audio or graphics state
  differs from the profile (`ConnectError::channel_policy_violation`).
  `DeviceRedirection` itself may be on (needed by `rdpsnd` and the heartbeat
  PDUs) because no device is ever announced.
- Graphics pipeline: on `ChannelConnected` for
  `Microsoft::Windows::RDS::Graphics` the client calls
  `gdi_graphics_pipeline_init`, on `ChannelDisconnected`
  `gdi_graphics_pipeline_uninit` (as FreeRDP's
  `freerdp_client_OnChannelConnectedEventHandler`), but only after a
  successful init. If init fails, the handlers are removed, the codecs freed
  and the session aborted. Frames keep reaching `EndPaint` and the shared
  frame buffer unchanged. Codecs are the software ones built into FreeRDP
  (planar, ClearCodec, RemoteFX, progressive when the server uses it);
  H.264/AVC is not advertised.
- Audio: FreeRDP picks the first available backend and falls back to its
  silent "fake" backend, so a missing backend never fails the session. The
  vcpkg build used on Windows contains the `winmm` backend (and `fake`); Linux
  distributions usually build `pulse`/`alsa`/`oss`, macOS builds `mac`.
- Clipboard (`rdp-ffi::clipboard`): `CF_UNICODETEXT` only. On Monitor Ready
  the client sends version-2 capabilities with long format names (no file
  or lock support) and its format list. A server format list is always
  acknowledged; when it contains `CF_UNICODETEXT` the text is requested
  (one request in flight, a newer announcement is requested after it).
  Responses larger than 2 MiB + 2 bytes are ignored; decoding stops at the
  first NUL and the text must not exceed 1 MiB of UTF-8. Local text (≤ 1 MiB,
  NUL removed, LF → CRLF) is announced and sent when the server asks; every
  server data request gets an answer (text or failure). The state lives in
  an `Arc<ClipboardChannel>` behind a mutex, referenced from the cliprdr
  interface's `custom` field and freed after the native context (the
  `DisplayControl` pattern). FreeRDP client functions are called with that
  mutex held; they only queue PDUs and never call back.
- Engine and UI: local text goes UI → `RdpInput::LocalClipboard` → a
  latest-wins slot on the engine thread (never the input queue). Remote text
  goes `RdpClient::take_clipboard_text` (latest wins) →
  `EngineEvent::RemoteClipboard` → a single slot per session in the session
  manager → the RDP view, which writes it to the system clipboard on the UI
  thread when it renders focused in the active window. The view reads the
  local clipboard only when it gains focus in the active window (or when a
  new connection starts sharing) and only for sessions whose engine reported
  `ClipboardSharing(true)`; it does not offer back text it just received (no
  echo). If the local text changed while the view was in the background, it
  is the newest copy: it is offered and remote text received meanwhile is
  discarded. `ClipboardText` never prints its content; logs carry sizes only.

## Threading analysis
- Engine thread: `connect`, `process` (`freerdp_check_event_handles`: static
  channel data, synchronous `drdynvc`, cliprdr handler, GFX decoding, paints,
  desktop resize, pub/sub channel events), input, resize, clipboard offers.
  `CallbackState` is only used there.
- FreeRDP `rdpsnd` playback thread and `rdpdr` thread: FreeRDP-internal state
  only; their channel writes go through FreeRDP's thread-safe queue.
- UI thread: reads/writes the system clipboard, sends commands, takes the
  remote text from the session manager (mutex).
- Shared with callbacks: `DisplayControl` (mutex + atomic) and
  `ClipboardChannel` (mutex), both `Arc`s that outlive the native context;
  `gfx_attached` is an atomic in the context. These stay race-free even if a
  future FreeRDP version delivered a callback on another thread; only the
  GDI paint path would then need revisiting (covered by the setting checks in
  the tests).
- Supersedes the "callbacks on the `drdynvc` thread" statement of ADR 0011:
  Display Control callbacks now run on the engine thread; the existing
  thread-safe code is kept unchanged.

## Consequences
- Off by default: existing profiles behave as before (the only always-on
  change is that dynamic channels and codecs no longer use FreeRDP worker
  threads; RemoteFX/progressive decoding becomes single-threaded).
- GFX decoding happens on the engine thread: a slow decode delays input of
  that session only.
- The clipboard is text only; files, images and rich text are never
  exchanged. A server can only push text to the local clipboard while the
  session's view is focused in the active window, and only sees local text
  after the user returns to that view.
- New typed messages: `RdpInput::LocalClipboard`,
  `EngineEvent::RemoteClipboard`, `EngineEvent::ClipboardSharing`;
  `RdpInput` is no longer `Copy`. New session manager queries:
  `take_remote_clipboard`, `clipboard_sharing`.

## Risks
- None of this was verified against a real RDP server (no server available
  in the development environment): GFX rendering, audio output and
  clipboard exchange are untested end to end. Unit tests cover settings,
  the policy check, channel loading/teardown against a closed port, text
  conversion and limits, and the session manager plumbing.
- FreeRDP reassembles a whole clipboard PDU before our callback sees it; the
  1 MiB limit bounds what we keep, not what FreeRDP buffers.
- If the local audio device fails while the server plays, `rdpsnd` reports a
  channel error and FreeRDP ends the session.
- A future FreeRDP release could change the threading settings' meaning; the
  tests read them back and the sources above must be re-checked on upgrade.
- Local → remote only happens on focus/activation; a clipboard change while
  the view keeps focus in the active window is offered at the next focus.
