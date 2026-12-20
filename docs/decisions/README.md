# Architecture decision records

Each record states context, options, decision, consequences, risks and date.

| # | Decision |
|---|---|
| [0001](0001-toolchain-and-gpui.md) | Rust stable, edition 2024, GPUI 0.2.2 from crates.io |
| [0002](0002-freerdp-integration.md) | FreeRDP 3 through bindgen bindings in `rdp-ffi` |
| [0003](0003-rdp-engine-thread.md) | One OS thread per RDP connection (no worker process yet; still open) |
| [0004](0004-rdp-frame-transport.md) | Dirty-rectangle copy into a shared BGRA frame buffer |
| [0005](0005-terminal-engine.md) | `alacritty_terminal` for VT emulation |
| [0006](0006-tokio-gpui-integration.md) | Tokio runtime owned by the app, bridged with channels and join handles |
| [0007](0007-storage.md) | SQLite via rusqlite (bundled) with versioned SQL migrations |
| [0008](0008-reconnection-policy.md) | Reconnection is always an explicit user action |
| [0009](0009-credentials.md) | OS credential store through `keyring` 3 |
| [0010](0010-platforms.md) | Linux x86_64 verified first (since 1.0.0, Windows x64, macOS arm64 and Linux x86_64 archives ship with every release; see its 2026-12-20 note) |
| [0011](0011-rdp-dynamic-resolution.md) | RDP desktop follows the view size through the Display Control channel |
| [0012](0012-rdp-redirections.md) | Per-profile RDP graphics pipeline, audio playback and text clipboard (opt-in at first, on for new profiles since 0017); channels processed on the engine thread; devices never redirected |
| [0013](0013-rdp-file-clipboard.md) | Per-profile RDP file copy-paste through the clipboard (stream file clipboard; on for new profiles since 0017), file lists on the system clipboard through `pearl-platform` |
| [0014](0014-saved-workspaces.md) | Saved workspaces (schema v2) opened explicitly, connections started one after the other; tab reordering by drag and drop |
| [0015](0015-release-publication.md) | Tagged builds create a draft GitHub release with the portable archives (five with the ARM64 addendum) and SHA-256 sums; publication stays manual |
| [0016](0016-product-rename.md) | Product renamed Pearl Solutions Remote Client; data directories, saved passwords and exports migrated automatically |
| [0017](0017-rdp-sharing-on-by-default.md) | New RDP profiles have the graphics pipeline, audio, text clipboard and file copy-paste on; existing and imported profiles unchanged |
| [0018](0018-auto-update.md) | Update check against GitHub Releases at startup (can be turned off); one-click install of the release archive after its SHA-256 check, then restart |
| [0019](0019-remote-cursor.md) | Remote mouse cursor over the RDP view: native cursor on Windows (window subclass in `pearl-platform`), painted on Linux, local arrow on macOS |
| [0020](0020-ssh-agent-authentication.md) | SSH agent authentication (Unix socket, Windows OpenSSH pipe, Pageant): the agent signs, at most 5 keys tried, never forwarded |
| [0021](0021-file-explorer-sessions.md) | Two-pane file explorer as its own `Files` session (SFTP or FTP), neutral `RemoteFs` contract, bounded transfer queue, folders with limits, never overwrite |
| [0022](0022-ftp-ftps-engine.md) | FTP/FTPS engine (`suppaftp`, rustls): FTPS by default with certificate trust like RDP, plain FTP behind a warning, passive mode only, storage schema 3 |
| [0023](0023-encrypted-connection-archive.md) | Export/import through an archive encrypted with a password (Argon2id, AES-256-GCM); saved passwords only when ticked; replaces the plain JSON export |
| [0024](0024-rd-gateway.md) | RD Gateway per RDP profile: session credentials by default, otherwise its own user name and keychain password; gateway certificate verified like the server's |
| [0025](0025-local-terminal.md) | Local terminal (`local-engine`, `alacritty_terminal::tty`): default shell, detected shells, WSL or a custom command, quick tab without saving, storage schema 4; imports skip custom commands |
| [0026](0026-bulk-profile-import.md) | Preview bounded RDP and CSV imports and insert only new profiles after confirmation |
| [0027](0027-local-profile-details.md) | Store favorites, colors and plain-text notes locally in schema 5 and edit selected profiles in one transaction |
