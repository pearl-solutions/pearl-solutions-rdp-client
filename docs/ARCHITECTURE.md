# Architecture

This document describes the implemented architecture. The reference plan is
[`PLAN.md`](../PLAN.md); decisions are recorded in [`decisions/`](decisions/).

## Layers

```text
crates/app            binary: paths, logging, config, Tokio runtime, wiring
crates/ui             GPUI views (no network, no storage, no decoding)
crates/application    use cases (Services), trust service, import/export, window/tab model,
                      transfer queue of files sessions, local file listing
crates/session-manager  owns sessions: one supervisor task per session
crates/protocol-api   contracts between the session manager and engines; `files`:
                      protocol-neutral remote file system (`RemoteFs`) and name rules
crates/ssh-engine, sftp-engine, ftp-engine, rdp-engine (+ rdp-ffi)   protocol engines
crates/local-engine   local terminal: program in a PTY/ConPTY, shell detection (ADR 0025)
crates/terminal-engine   VT state (alacritty_terminal)
crates/storage, credentials   SQLite and OS credential store
crates/platform       platform services GPUI lacks (file lists on the system clipboard,
                      remote RDP cursor on Windows, ADR 0013, 0019)
crates/updater        GitHub release check, download, checksum, extraction, self-install (ADR 0018)
crates/domain         types and rules, no I/O
```

`domain` depends on nothing project-specific. The UI only talks to
`application::Services` and the `SessionManager` through typed calls; results
come back as events.

## Threads

| Thread | Work |
|---|---|
| UI thread (GPUI) | layout, painting, input handling; never blocks |
| Tokio workers (2–4) | SSH and FTP engines, SFTP, file transfers, session supervisors, trust prompts; SQLite, keychain and local folder listings via `spawn_blocking` |
| One OS thread per RDP connection | FreeRDP connect, event loop, GDI decoding, frame copies |

UI → services: futures are spawned on the Tokio runtime and their `JoinHandle`
is awaited by a GPUI task. Services → UI: two bounded `tokio::sync::mpsc`
channels (session events, application events) consumed by GPUI tasks.

## Sessions

- `SessionManager::open` registers a session (`Created`) and spawns its
  **supervisor**, the only code that changes its status. Engine status
  requests are validated against `domain::SessionStatus::can_transition_to`;
  invalid requests are logged and ignored.
- Engines implement `protocol_api::SessionEngine::run` and are created by an
  `EngineFactory` (initial connection and explicit reconnect). Secrets are
  resolved when the engine is created.
- Every session has a `domain::SessionKind` (`Terminal`, `Desktop` or
  `Files`), set when it is opened and shown in its snapshot. An SSH profile
  can have a terminal session and a files session at the same time; they
  have separate connections and closing one never touches the other
  (ADR 0021).
- The **surface** (terminal state, frame buffer or file slot) is created
  before the engine and survives reconnects. Terminal and frame engines
  write to it and raise a `RenderSignal`; at most one `OutputReady`
  notification is pending per session (coalescing), so output never queues
  without bound.
- `SessionSurface::Files` holds a `FileSlot`: the engine puts its live
  `RemoteFs` (SFTP or FTP) in it while connected and clears it when it
  stops. It has no `RenderSignal`; the file explorer reacts to session
  status events and transfer events. The SSH engine has a files-only mode
  (host key check, authentication, `sftp` subsystem, no PTY or shell); the
  FTP engine only has files sessions.
- **Transfer queue** (`application::transfers`): one queue per files
  session, at most 1,000 unfinished transfers, two running at a time on
  SFTP and one on FTP. Each transfer has its own cancellation token, a
  child of its session's; stopping the session cancels its transfers, and
  a transfer stuck after cancellation is dropped after 35 s. Events:
  `TransferQueued`, throttled `TransferProgress` (dropped when the channel
  is full), exactly one `TransferFinished` per transfer.
- Views (tabs) reference sessions by `SessionId`. `application::Workspace`
  maps windows to tabs; detaching, moving, switching or closing a window only
  changes this model. A closing window moves its sessions to the background;
  the last window asks before closing sessions.
- Explicit operations: `disconnect` (stop transport, keep session),
  `reconnect` (only from `Disconnected`/`Failed`), `close` (stop and remove).
- A panicking engine marks only its session `Failed(Internal)`. A panic
  hook writes every panic to the log and, right away, to `panic.log` in the
  log directory (up to 1 MiB), since the Windows release has no console and
  a panic on the UI thread aborts before the log writer runs. Only literal
  panic messages are kept: a formatted one may quote user data. After
  `stop_timeout` the supervisor aborts the async engine task. Native RDP
  threads have a separate lifetime token held through the OS thread join.
  The manager refuses reconnects while that token is outstanding and
  retains the session slot during explicit close (ADR 0003).

## Bounded queues and backpressure

| Queue | Bound | When full |
|---|---|---|
| UI → engine commands | 256 | input rejected (`ManagerError::Busy`) |
| Engine → supervisor events | 64 | engine waits (status events are never dropped) |
| Supervisor → UI session events | 1024 | supervisor waits |
| Output notifications | 1 pending per session | coalesced |
| SSH write queue | 256 chunks of ≤ 64 KiB | input dropped with a warning |
| RDP input queue | 512 | event dropped |
| Terminal scrollback | profile setting (≤ 100 000 lines) | oldest lines dropped |
| SFTP transfers | 32 KiB chunks | streaming, no full-file buffering |
| FTP transfers | 64 KiB chunks | streaming, no full-file buffering |
| Files session transfer queue | 1,000 unfinished transfers per session | queuing refused |
| Folder transfers | depth 32, 10,000 entries | stopped, rest reported as not transferred |
| Remote listings (SFTP, FTP) / local listings | 10,000 entries (FTP also 1 MiB) | truncated, shown as such |
| Transfer progress events | one per 250 ms per transfer | dropped when the UI channel is full |
| RDP file copy-paste | ≤ 4096 entries per copy; ≤ 4 MiB per served chunk, 512 KiB per downloaded chunk | larger lists refused; one request in flight |
| RDP file notices | 8 per session | oldest dropped |

## Rendering

- Terminal: the view takes a snapshot under a short lock and paints styled
  runs on a fixed cell grid. Hidden tabs are not rendered; their sessions keep
  reading from the network.
- RDP: FreeRDP's GDI decodes into its primary buffer; `EndPaint` copies the
  dirty rectangle into the shared BGRA `FrameBuffer`. When visible, the view
  builds a GPUI texture from it (one copy per rendered change) and releases the
  previous texture explicitly.

## Storage

SQLite (`profiles.sqlite3` in the data directory): `connection_profiles`,
`connection_groups`, `profile_tags`, `known_hosts`, `app_settings`,
`saved_workspaces`, `saved_workspace_entries` (schema v2, ADR 0014),
`schema_migrations`. Schema v3 (ADR 0022) rebuilds `connection_profiles` and
`known_hosts` to allow the `ftp` protocol (SQLite cannot alter their `CHECK`
constraint). Tags and workspace entries are kept. Schema v4 adds local
terminals (ADR 0025). Schema v5 adds optional `profile_details` rows for
local favorites, colors and notes (ADR 0027). Earlier clients refuse v5.
Connection options are a typed, versioned JSON blob. Rows failing validation
are skipped when loading.

Bulk edits re-read the selection in one write transaction. External RDP
and CSV imports use an insert-only transaction after the user confirms
the preview (ADR 0026). Neither operation starts or changes live sessions.
The group picker shares the workspace capacity check and ordered credential
queue. The dashboard observes session events across windows. After a
connected remote engine reports a loss, the manager emits `ConnectionLost`
and the UI offers the usual manual retry action.
