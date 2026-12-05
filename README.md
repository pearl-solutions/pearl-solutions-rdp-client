# Pearl Solutions Remote Client

![Pearl Solutions Remote Client: the connection list on the left and the welcome screen](docs/images/main-window.png)

Native desktop client for **RDP** and **SSH** sessions, written in Rust with
[GPUI](https://www.gpui.rs/) for the interface, [russh](https://crates.io/crates/russh)
for SSH/SFTP and [FreeRDP 3](https://www.freerdp.com/) for RDP.

Sessions are owned by a session manager, not by tabs: switching tabs, sending
a session to the background, moving it to another window or closing a window
never disconnects it. Closing a session is always an explicit action.

> Formerly **Remote Manager**. Updating from it keeps profiles, trusted
> hosts, workspaces, settings and saved passwords: they are moved to the new
> names automatically on first start (ADR 0016).

> Status: first implementation of the V1 scope described in [`PLAN.md`](PLAN.md).
> Verified on Linux x86_64 only (see [Verification status](#verification-status)).

## Features

| Area | Implemented |
|---|---|
| Profiles | SSH and RDP profiles, collapsible groups in the sidebar (create, rename, delete, drag a connection onto a group), tags, validation, SQLite storage with versioned migrations |
| Secrets | OS credential store only (Secret Service / Keychain / Credential Manager via `keyring`); never in SQLite, exports or logs |
| SSH | Password and private-key authentication, encrypted keys (passphrase), strict host-key verification (unknown → explicit decision, changed → blocked unless explicitly replaced), keepalive, timeouts, PTY resize |
| Terminal | `alacritty_terminal` VT engine: UTF-8, 16/256/true colour, wide characters, bounded scrollback, selection/copy, bracketed paste, OSC 52 disabled |
| SFTP | Browse, download (never overwrites, `.part` + rename), upload (never overwrites, also by drag and drop from the file explorer), create folder, rename, delete files and empty folders, hostile remote names filtered |
| RDP | FreeRDP 3 on a dedicated thread per session, NLA/TLS (legacy RDP security disabled), certificate verification with explicit trust decisions, frame rendering, keyboard (scancodes + Unicode), mouse and wheel, server-side desktop resize, dynamic resolution following the window size (Display Control channel; servers without it keep the profile size, scaled to fit) |
| RDP options (per profile, on for new profiles, ADR 0017) | Graphics pipeline (RDP 8 GFX, software codecs, no H.264), playback of remote audio, text clipboard in both directions (1 MiB limit), file copy-paste through the clipboard in both directions (ADR 0013). Drives, printers, smart cards, ports and microphone are never redirected. Graphics, audio and files not yet verified against a real Windows server |
| Sessions | Explicit connect / disconnect / reconnect / close, typed failures, bounded queues, background sessions, multiple windows, tabs reordered by drag and drop |
| Workspaces | Save the tabs of a window under a name; open a workspace to show its open sessions and connect the others in order, one credential prompt at a time (ADR 0014) |
| Import/export | Versioned JSON, strict validation, size limits, no secrets |
| Updates | Checks GitHub Releases at startup (can be turned off); one click downloads the new version, verifies its SHA-256, installs it and restarts (ADR 0018). Install verified on Windows only |

Not implemented in V1 (by design, see `PLAN.md`): RDP drive/printer/smart-card/port
and microphone redirection, clipboard images, RD Gateway, SSH agent,
tunnels, jump hosts, automatic reconnection.

## Quick start (Linux)

```bash
sudo apt-get install -y pkg-config clang libclang-dev cmake freerdp3-dev libdbus-1-dev \
  libssl-dev libzstd-dev libxkbcommon-dev libxkbcommon-x11-dev libwayland-dev \
  libx11-xcb-dev libxcb1-dev libfontconfig-dev libvulkan-dev libasound2-dev
cargo run -p pearl-solutions-remote-client --release
```

See [`docs/BUILDING.md`](docs/BUILDING.md) for details, other platforms and the
test procedure.

## Usage

- **+ New connection** opens the connection form in front of the window;
  choose SSH or RDP at the top. `Enter` in a field saves, `Esc` closes it.
  Passwords typed in the form are saved in the system keychain; leave the
  field empty to be asked at connection time.
- **+ Group** creates a group; drag a connection onto a group to move it.
- **Search connections** (top of the list) filters by name, host or tag,
  ignoring case. Groups without a match are hidden and matching groups are
  shown expanded while the search is active (their saved state is kept).
  **×** or `Esc` in the field clears the search.
- **Connect** opens a session in a tab. Unknown host keys and untrusted
  certificates require an explicit decision.
- Right click on a connection opens its menu: **Connect** (or **Open
  session**), **Session actions…** when a session is open, **Edit**,
  **Duplicate**, **Move to group**, **Delete…**. A duplicate keeps the
  settings, group and tags but not the saved password (it is asked at the
  first connection). Deleting a connection asks for confirmation, removes its
  saved password, and leaves its open sessions running until you close them.
- **«** in the tab bar hides the connections list, so the session uses the
  whole window; **»** shows it again. **⛶** next to it switches the window to
  full screen and back; sessions keep running and remote desktops adapt to
  the new size.
- **Tabs** can be dragged to another place in the tab bar; sessions keep
  running.
- **Workspaces** (top of the connections list): **+ Save tabs** saves the
  connections open as tabs in this window, in tab order. **Open** (or a
  click on the workspace) shows the sessions already open and connects the
  others one after the other; connections that need a password ask for it
  in turn. Hover a workspace for **⟳** (replace with the current tabs),
  **✎** (rename) and **×** (delete; connections and sessions are kept).
  Nothing connects when the application starts.
- **RDP file copy-paste** (tick **Copy and paste files** in the connection
  form; it also needs **Share clipboard text**):
  - to the remote computer: drop files or folders on the session, or copy
    them in the file manager (Windows and macOS) and return to the session,
    then paste in the remote session (`Ctrl+V`);
  - from the remote computer: copy files in the session; a banner offers
    **Save to Downloads** (existing files are never overwritten). On
    Windows and macOS the saved files are also put on the local clipboard,
    so they can be pasted in any folder.
- Session actions are in the tab menu (**⋯** or right click): **Disconnect** /
  **Reconnect**, **Full screen**, **Send to background**, **Move to a new
  window**, **Close session**. Terminal copy/paste: `Ctrl+Shift+C` /
  `Ctrl+Shift+V`; scrollback: mouse wheel or `Shift+PageUp/PageDown`.
- Keyboard shortcuts:

  | Action | Outside a session | Everywhere, including inside a session |
  |---|---|---|
  | Next / previous tab | `Ctrl+Tab` / `Ctrl+Shift+Tab` | `Ctrl+Alt+PageDown` / `Ctrl+Alt+PageUp` |
  | Show / hide the connections | `Ctrl+Alt+B` | `Ctrl+Alt+B` |
  | Full screen | `F11` | `Ctrl+Alt+Enter` |

  `Ctrl+Tab`, `Ctrl+Shift+Tab` and `F11` are left to the focused terminal or
  remote desktop (remote applications use them); the `Ctrl+Alt` shortcuts are
  handled by Pearl Solutions Remote Client and are not sent to the remote side.
- The layout is remembered across restarts: connections list shown or hidden,
  collapsed groups, and the main window size, position and maximized / full
  screen state (`ui-prefs.json` in the application data directory; it holds no
  host, user name or password). A saved position that is no longer on a
  connected display is ignored.
- **Files** (SSH) opens the SFTP panel. Downloads go to the user's Downloads
  directory. Upload by typing a local path or by dropping files from the file
  explorer onto the panel (folders are skipped; existing remote names are
  never overwritten). **New folder** creates a folder; **…** on an entry
  offers **Rename** and **Delete** (with confirmation; only empty folders).
- **Trusted hosts** lists and forgets trusted SSH keys and RDP certificates.

Configuration (optional): `config.toml` in the platform configuration directory
(`~/.config/remoteclient/` on Linux):

```toml
[limits]
max_sessions = 32
prompt_timeout_secs = 300
stop_timeout_secs = 5

[logging]
level = "info"   # or set PEARL_REMOTE_CLIENT_LOG
max_files = 7

[updates]
check_at_startup = true   # false: never contact GitHub
```

## Repository layout

| Crate | Role |
|---|---|
| `crates/domain` | Identifiers, profiles and validation, session state machine, secret type |
| `crates/protocol-api` | Engine contracts: commands, events, surfaces, trust verification |
| `crates/session-manager` | Session ownership and supervision |
| `crates/terminal-engine` | Terminal state (alacritty_terminal) and key encoding |
| `crates/ssh-engine` | SSH engine (russh) |
| `crates/sftp-engine` | SFTP client (russh-sftp) |
| `crates/rdp-ffi` | FreeRDP 3 bindings (bindgen) and RAII client |
| `crates/rdp-engine` | RDP engine thread, frames and input |
| `crates/storage` | SQLite storage and migrations |
| `crates/credentials` | OS credential store |
| `crates/platform` | Platform services GPUI lacks (file lists on the system clipboard, Windows/macOS) |
| `crates/application` | Use cases, trust service, import/export, window/tab model, update service |
| `crates/updater` | Release check, download and checksum, archive extraction, self-install (ADR 0018) |
| `crates/ui` | GPUI presentation |
| `crates/app` | `pearl-solutions-remote-client` binary |

Documentation: [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md),
[`docs/SECURITY.md`](docs/SECURITY.md), [`docs/BUILDING.md`](docs/BUILDING.md),
[`docs/DEPENDENCIES.md`](docs/DEPENDENCIES.md),
[`docs/RELEASING.md`](docs/RELEASING.md) (publishing a version), decisions in
[`docs/decisions/`](docs/decisions/).

## Verification status

Verified in this repository's environment (Ubuntu 24.04, x86_64):

- `cargo fmt`, `cargo clippy --workspace --all-targets -D warnings`, `cargo test --workspace`;
- SSH engine against an in-process russh server (host-key decisions, password and
  key authentication, shell I/O, PTY resize, remote close, cancellation);
- SFTP client against an in-memory SFTP server;
- RDP engine against a local FreeRDP 3.32 shadow server (NLA, self-signed
  certificate accepted/rejected, wrong password, frames, input, cancellation
  during connect) with `scripts/rdp-shadow-test.sh`;
- UI views on GPUI's headless test platform (profile creation, credential
  prompt, session tab, background, explicit close).

macOS (Apple Silicon, Homebrew FreeRDP 3.34): release build, start-up and
on-screen rendering of the main window and profile form; build notes in
[`docs/BUILDING.md`](docs/BUILDING.md#macos).

Windows 11 x64 (MSVC, FreeRDP 3.32.2 from vcpkg): debug build, unit tests,
start-up and on-screen rendering of the main window and profile form; build
notes in [`docs/BUILDING.md`](docs/BUILDING.md#windows).

Not verified: connections to real Windows servers for dynamic resolution,
the graphics pipeline, audio and file copy-paste (the RDP connection and
text clipboard were reported working by the project owner), the Windows and
macOS clipboard file-list code (type-checked with `cargo clippy --target`
only), Intel
Macs, packaging and signing, on-screen rendering on a physical Linux display
(GPUI did not present frames on the Xvfb/llvmpipe setup available here,
including GPUI's own examples), Secret Service/Keychain integration on a
desktop session.

## Licence

MIT — see [`LICENSE`](LICENSE). Third-party licences: [`docs/DEPENDENCIES.md`](docs/DEPENDENCIES.md).
