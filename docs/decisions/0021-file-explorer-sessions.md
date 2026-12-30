# 0021 — File explorer sessions

- Date: 2026-12-15
- Status: accepted (product decision of the project owner: a two-pane file
  explorer in its own tab, for SFTP and FTP)

## Context
SFTP was a side panel of an SSH terminal: one remote list, one transfer at a
time per click, uploads by typed path or drop, downloads always into the
downloads folder, no folders, no multi-select. The panel reuses the
terminal's SSH connection, so typing `exit` in the shell also ends the files.
FTP/FTPS is added at the same time (ADR 0022) and has no terminal at all.

## Options
1. Keep the side panel and enrich it.
2. A file explorer tab that is a second view of an existing terminal
   session.
3. A file explorer tab that is **its own session** with its own connection.

## Decision
Option 3. The side panel stays as it is.

- **Session kind.** Sessions gain a domain-level `SessionKind`
  (`Terminal`, `Desktop`, `Files`), set when the session is opened and shown
  in its snapshot. An SSH profile can have a terminal session and a files
  session at the same time; closing one never touches the other. The session
  manager, the workspace model (one tab per session), detach, move and close
  are unchanged: a tab is still a view of one session.
- **Neutral file system contract.** `protocol-api::files` holds the
  protocol-neutral types and rules: `RemoteFs` (list, home, download, upload,
  create directory, rename, remove file, remove empty directory),
  `RemoteEntry`, `Listing`, `TransferProgress`, the name rules
  (`is_safe_name`, `validate_new_name`, `join_remote`, `remote_parent`) and
  the local free-name rule. `sftp-engine` and `ftp-engine` both implement
  `RemoteFs`, so both protocols enforce the same name rules. The surface is
  `SessionSurface::Files`, a slot (`FileSlot`) filled with the live
  `RemoteFs` while the session is connected. It has no `RenderSignal`: the
  explorer is driven by session status events and transfer events, not by
  output notifications.
- **SFTP backing.** The SSH engine gets a files-only mode: it connects,
  verifies the host key, authenticates (password, key or agent), opens the
  `sftp` subsystem and fills the slot, with no PTY and no shell. The
  snapshot protocol stays `Ssh`, so host keys are shared with the terminal.
- **Transfer queue in the application layer.** One queue per files session,
  bounded to 1,000 pending transfers. Transfers run one at a time on FTP and
  two at a time on SFTP. Each transfer has an id, a direction, its file name
  for display and its own cancellation, a child of the session's: closing or
  disconnecting the session cancels its transfers. A transfer checks its
  token between chunks; one stuck in a call to a dead server is dropped
  after a grace period of 35 s (`CANCEL_GRACE`: a cancelled SFTP upload may
  wait for three requests of up to 10 s each). Progress events carry the
  session id and are throttled (one every 250 ms at most); queued and
  finished events are never dropped.
- **Folders.** Upload and download of folders are recursive with limits:
  depth 32, 10,000 entries per transfer, no symbolic link followed, every
  name checked with the name rules. Existing files are never overwritten: a
  download claims a free local name atomically (`name`, then `name (1)`...,
  created with `create_new`) before any data arrives, writes into a hidden
  temporary file next to it (`.pearl-download-N.part`) and renames it over
  the claimed name once complete (`PartFile`); a failed, cancelled or
  dropped download removes both. An upload to a name that exists fails for
  that file. Delete keeps the existing rule: files and **empty** folders
  only; there is no recursive delete.
- **Local pane.** Lists local folders on Tokio (`spawn_blocking`), bounded to
  10,000 entries, starting in the downloads folder. It can navigate and
  create a folder; it does not rename or delete local files. A new local
  folder name follows the shared rules and, on Windows only, is also
  checked against the names Windows refuses or changes (device names such
  as `CON` or `NUL`, a trailing dot, `< > " | ? *`).
- **Interface.** Two panes, local on the left and remote on the right, each
  with a clickable path, Up and Refresh, sorting by name, size or date,
  multi-select (Ctrl/Cmd and Shift click), and drag and drop between the
  panes and from the operating system onto the remote pane. A queue shows
  each transfer with its progress and a Cancel button. Rename, New folder
  and Delete act on the remote pane; Delete asks for confirmation and says
  how many items it removes. Dragging from the application to the operating
  system's file manager is not offered (not supported by GPUI 0.2.2).
- **Opening.** "Open file explorer" in the profile menu of SSH profiles and
  in the menu of a running SSH terminal; for FTP profiles "Connect" opens
  the explorer, the only kind of FTP session.
- **Saved workspaces.** Files sessions of FTP profiles are saved like any
  other tab. Files sessions of SSH profiles are not saved in a workspace
  (the workspace stores one entry per profile); this may change later with a
  workspace schema change.

## Consequences
- A files session counts against the session limit like any other session.
- The SFTP side panel keeps working unchanged; the explorer is the richer
  option.

## Risks
- Large folders: the limits stop a transfer cleanly and report what was not
  transferred.
- SFTP listings: the 10,000-entry cap is applied after `russh-sftp` has
  read the whole directory into memory (its `read_dir` returns the complete
  list), so a huge remote folder still costs memory and time before it is
  cut. FTP listings are read line by line and stop at the cap (ADR 0022).
- A dropped (not cleanly cancelled) upload can leave a partial remote
  file. Over SFTP it has a temporary name (`.pearl-upload-….part`), never
  the real one, except on a server that refuses temporary names. Over FTP
  it has the real name (ADR 0022).
- Drag and drop between windows is not supported (ADR 0014, GPUI).
