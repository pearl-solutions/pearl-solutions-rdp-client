# 0013 — RDP file copy-paste through the clipboard

- Date: 2026-12-02
- Status: accepted. *Note 2026-12-20: "opt-in" and "off by default" below
  are superseded by ADR 0017: file copy-paste is on for new profiles;
  stored profiles without the option and imported profiles keep it off.*

## Context
Users move files to and from Windows servers to run programs there. ADR 0012
allowed text through the clipboard and forbade clipboard file transfer.
Copy-paste of files is the expected way to do this in RDP clients. It must
stay opt-in per profile (AGENTS.md §4) and must not open device
redirection: drive redirection would expose a whole local folder to the
server for the duration of the session, while the clipboard only exposes
the files the user copies or drops, and only while that copy is current.

MS-RDPECLIP transfers files with the "stream file clipboard": the owner of
the clipboard announces `FileGroupDescriptorW`; the other side requests the
descriptor list (`CB_FORMAT_DATA_REQUEST`), then file sizes and byte ranges
(`CB_FILECONTENTS_REQUEST`, `FILECONTENTS_SIZE` / `FILECONTENTS_RANGE`).

Facts from FreeRDP 3.32.2 (`channels/cliprdr/client`):

- `FreeRDP_ClipboardFeatureMask` gates files: without
  `CLIPRDR_FLAG_*_FILES` the plugin removes `FileGroupDescriptorW` and
  `FileContents` from format lists in both directions and refuses file
  contents requests and responses (`cliprdr_filter_format_list`,
  `cliprdr_process_filecontents_request`,
  `cliprdr_client_file_contents_request`/`_response`).
- `ClientCapabilities` keeps only the flags the server also announced
  (`cliprdr_client_capabilities`). Without `CB_HUGE_FILE_SUPPORT_ENABLED`
  the plugin refuses ranges beyond 4 GiB.
- File contents callbacks run like the other cliprdr callbacks, on the
  engine thread (`THREADING_FLAGS_DISABLE_THREADS`, ADR 0012).

GPUI's clipboard API carries text and images only, not file lists.

## Options
1. Drive redirection of a dedicated folder. Rejected for now: a whole
   folder stays readable and writable by the server for the session, and
   ADR 0012's device policy would have to be relaxed.
2. Stream file clipboard, implemented on top of FreeRDP's cliprdr plugin
   (which handles the PDUs), with the file-system side in this project.
3. FreeRDP's `client/common` file clipboard helpers. Rejected: they are
   built around FUSE on Linux and the WinPR clipboard of FreeRDP's own
   clients, and would bring their own threads.

## Decision
Option 2.

- New per-profile option `RdpOptions::clipboard_files`
  (`#[serde(default)]`, off), valid only with `clipboard`
  (`ValidationError::FilesWithoutClipboard`). Imports turn it off
  (`without_redirections`). The editor shows one more checkbox; ticking it
  also ticks text sharing.
- `rdp-ffi` sets the feature mask to text + files only when the option is on;
  the post-load policy check now requires the file bits to match the profile
  exactly (refused otherwise, as before). Capabilities announce
  `CB_STREAM_FILECLIP_ENABLED | CB_FILECLIP_NO_FILE_PATHS |
  CB_HUGE_FILE_SUPPORT_ENABLED` only then; `CB_CAN_LOCK_CLIPDATA` is never
  announced (no lock PDUs are needed: a download stops when the server's
  clipboard changes).
- `rdp-ffi::clipboard_files` (pure Rust, tested without a server):
  - `FILEDESCRIPTORW` encoding/decoding (fixed 592-byte records). It is
    written here rather than with `cliprdr_parse_file_list` to avoid freeing
    FreeRDP-allocated memory from Rust (allocator boundary on Windows); the
    format is a fixed record with no nesting.
  - Server names are untrusted: every path component must be a portable
    file name (no `..`, separators, drive/stream markers, wildcards, control
    characters, trailing dot/space, Windows device names); duplicates
    (case-insensitive) and a file used as a folder are refused. One bad
    entry refuses the whole list. At most 4096 entries.
  - `collect_local_files` lists a selection (folders recursively, depth ≤ 32,
    ≤ 4096 entries, names ≤ 259 UTF-16 units). Symbolic links selected by
    the user are followed; links inside folders are skipped.
  - `FileServer` answers the server's size/range requests by index into the
    current offer only (≤ 4 MiB per response). Nothing outside the offer
    can be read.
  - `Download` writes the server's files under a destination folder: each
    top-level item gets a free name (`name (2).ext`), files are written to
    `.name.part` and renamed when complete, data beyond the request or the
    announced size is refused, an interrupted download removes its partial
    file and keeps completed ones. 512 KiB per request.
- Flows:
  - this computer → server: files dropped on the RDP view, or a file list
    copied in the file manager (read when the view gains focus, like text,
    only for sessions with file copy-paste). Paths are expanded with
    `spawn_blocking`, the newest offer wins, then the engine thread
    announces them. The user pastes in the session.
  - server → this computer: when the server announces files, their list is
    fetched and validated; the view shows a banner with names and size.
    Nothing is written until the user clicks "Save to Downloads". Saved
    items are then also put on the local clipboard where supported, so they
    can be pasted in the file manager.
- `pearl-platform` (new crate, planned in PLAN §4.3) reads and writes file
  lists on the system clipboard: `CF_HDROP` on Windows (`windows-sys`),
  file URLs on the general pasteboard on macOS (`objc2-app-kit`). Both
  crates were already in the dependency graph through GPUI. On Linux it
  reports "unsupported": drag and drop still works, and saved files are only
  written to Downloads.
- Typed messages: `RdpInput::LocalFiles`, `SaveRemoteFiles`,
  `CancelFileTransfer`; `EngineEvent::FileClipboard`, `RemoteFiles`,
  `FileProgress` (throttled to 4 per second), `FileNotice`. The session
  manager keeps the latest remote list and progress and at most 8 notices
  per session. `Debug` output never contains names or paths.

## Consequences
- Off by default; profiles stored before keep loading with files off.
- Disk I/O for serving and saving files runs on the session's engine
  thread, in ≤ 4 MiB / 512 KiB steps: a slow disk delays that session's
  input, never the UI or other sessions.
- Files cross only while their copy is current: a new copy on either side
  stops serving the previous files and stops a download in progress.
- A server with the option on can read the files the user offered (copied
  or dropped) for as long as that offer is current, and can propose files
  that the user may save. It can never write outside the destination
  folder or overwrite anything.

## Risks
- Not verified against a real Windows server (none available in the
  development environment). Unit tests cover the wire format, name
  validation, limits, downloads with a simulated server, serving by index,
  and the settings; the shadow-server end-to-end test covers the channel
  settings, the policy check and the engine path of an offer (the shadow
  server does not paste).
- Windows Explorer behaviour on paste (progress UI, retries, very large
  files) and servers that require clipboard locking are unverified.
- The Windows and macOS clipboard code was type-checked for those targets
  (`cargo clippy --target …`) but not run.
- Linux file managers' clipboard formats are not supported.
