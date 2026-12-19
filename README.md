<p align="center">
  <a href="https://github.com/pearl-solutions/pearl-solutions-rdp-client/releases/latest"><img src="docs/images/banner.png" width="830" alt="Pearl Solutions Remote Client: all your servers in one window, with a saved workspace of SSH sessions open"></a>
</p>

<p align="center">
  <a href="https://github.com/pearl-solutions/pearl-solutions-rdp-client/releases/latest"><strong>Download</strong></a> &middot;
  <a href="#install"><strong>Install</strong></a> &middot;
  <a href="#usage"><strong>Usage</strong></a> &middot;
  <a href="docs/SECURITY.md"><strong>Security</strong></a> &middot;
  <a href="docs/BUILDING.md"><strong>Build it yourself</strong></a>
</p>

<p align="center">
  <a href="https://github.com/pearl-solutions/pearl-solutions-rdp-client/releases/latest"><img src="https://img.shields.io/github/v/release/pearl-solutions/pearl-solutions-rdp-client?color=a8ece1&label=release" alt="Latest release"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-a8ece1" alt="MIT licence"></a>
  <img src="https://img.shields.io/badge/platforms-Windows%20%C2%B7%20macOS%20%C2%B7%20Linux-a8ece1" alt="Windows, macOS and Linux">
</p>

<br/>

# Pearl Solutions Remote Client

**Your Windows machines and your Linux servers, side by side in tabs.** Open a
whole set of connections in one click, and close a window without losing what
runs in it.

<table>
  <tr>
    <td align="center" valign="top" width="33%"><h3>🖥️ Windows desktops</h3>RDP that follows the size of your window, with sound and a shared clipboard.</td>
    <td align="center" valign="top" width="33%"><h3>⌨️ SSH terminals</h3>True colours, scrollback and encrypted keys, next to your remote desktops.</td>
    <td align="center" valign="top" width="33%"><h3>📁 Files both ways</h3>A two-pane file explorer for SFTP and FTPS, and the clipboard for RDP.</td>
  </tr>
  <tr>
    <td align="center" valign="top"><h3>🗂️ Workspaces</h3>Save the tabs you open every morning and bring them all back with one click.</td>
    <td align="center" valign="top"><h3>🔁 Sessions that stay</h3>Switch tabs, hide a session or close its window: it stays connected.</td>
    <td align="center" valign="top"><h3>🎛️ Keys that get through</h3>Send Ctrl+Alt+Del, the Windows key or Alt+Tab to the remote computer.</td>
  </tr>
  <tr>
    <td align="center" valign="top"><h3>🔐 Passwords kept safe</h3>Stored in your system keychain only, never in a log; they leave it only in an archive encrypted with your password, if you ask.</td>
    <td align="center" valign="top"><h3>🛡️ No silent trust</h3>Unknown servers need your approval, and a changed SSH key is blocked.</td>
    <td align="center" valign="top"><h3>⬆️ One-click updates</h3>New versions are checked against their SHA-256 before they are installed.</td>
  </tr>
</table>

## Install

**Upgrading to 1.10.0** — Before the first launch, back up your profile
database if you might need to downgrade. Startup migrates it to schema 5.
Older clients refuse the upgraded database.

Download the file for your system from the [latest release](https://github.com/pearl-solutions/pearl-solutions-rdp-client/releases/latest).

| System | File | First launch |
|---|---|---|
| **Windows** 10/11 x64 | `…-windows-x86_64.zip` | Unzip and run `pearl-solutions-remote-client.exe`. FreeRDP is included. |
| **macOS** Apple Silicon | `…-macos-arm64.zip` | `brew install freerdp`, unzip, move the app to Applications, then right-click → **Open**. |
| **Linux** x86_64 | `…-linux-x86_64.tar.gz` | Ubuntu 24.04 or newer, with `sudo apt install libfreerdp3-3 libfreerdp-client3-3 libwinpr3-3`. |

> The builds are not code-signed yet: Windows SmartScreen warns the first time
> (**More info** → **Run anyway**). Check the file against `SHA256SUMS.txt` if
> you want to be sure.

Then press **+ New connection**, choose SSH, RDP or FTP, and connect:

<p align="center">
  <img src="docs/images/new-connection.png" width="720" alt="The New connection form, with the RDP options">
</p>

## How it is built

Written in Rust with [GPUI](https://www.gpui.rs/) for the interface,
[russh](https://crates.io/crates/russh) for SSH/SFTP,
[suppaftp](https://crates.io/crates/suppaftp) for FTP/FTPS and
[FreeRDP 3](https://www.freerdp.com/) for RDP.

Sessions are owned by a session manager, not by tabs: switching tabs, sending
a session to the background, moving it to another window or closing a window
never disconnects it. Closing a session is always an explicit action.

> Formerly **Remote Manager**. Updating from it keeps profiles, trusted
> hosts, workspaces, settings and saved passwords: they are moved to the new
> names automatically on first start (ADR 0016).

> Status: first implementation of the V1 scope described in [`PLAN.md`](PLAN.md).
> What was tested on each platform: [Verification status](#verification-status).

## Features in detail

| Area | Implemented |
|---|---|
| Profiles | SSH, RDP, FTP and local terminal profiles, collapsible groups in the sidebar (create, rename, delete, drag a connection onto a group), tags, validation, SQLite storage with versioned migrations |
| Secrets | OS credential store only (Secret Service / Keychain / Credential Manager via `keyring`); never in SQLite or logs; in an export only when ticked, inside the encrypted archive |
| SSH | Password, private-key and SSH agent authentication (`ssh-agent`, Windows OpenSSH agent, Pageant; the agent signs, at most 5 keys tried, never forwarded, ADR 0020), encrypted keys (passphrase), strict host-key verification (unknown → explicit decision, changed → blocked unless explicitly replaced), keepalive, timeouts, PTY resize |
| Local terminal (ADR 0025) | The default shell, a detected one (Windows PowerShell, PowerShell 7, `cmd`, WSL distributions; `$SHELL` and `/etc/shells` elsewhere) or a custom command in a tab; **+** after the tabs or `Ctrl+Alt+T` opens one without saving; imports keep only the default shell and WSL. Tested on macOS; Windows (ConPTY) and WSL not yet run |
| Terminal | `alacritty_terminal` VT engine: UTF-8, 16/256/true colour, wide characters, bounded scrollback, selection/copy, bracketed paste, OSC 52 disabled |
| SFTP | Browse, download (never overwrites, `.part` + rename), upload (never overwrites, also by drag and drop from the file explorer), create folder, rename, delete files and empty folders, hostile remote names filtered |
| File explorer (ADR 0021) | Its own tab and session, for SSH (SFTP) and FTP profiles: local and remote panes, sorting, multi-select, drag and drop between the panes and from the system onto the remote pane, folder upload and download (depth 32, 10,000 entries, symbolic links skipped), a transfer queue with progress and Cancel, never overwrites, rename, new folder, delete files and empty folders |
| FTP/FTPS (ADR 0022) | FTPS (explicit TLS) by default, with certificate trust decisions like RDP; plain FTP only when chosen, behind a warning; passive mode only; `MLSD` or Unix/DOS `LIST` listings. Tested against an in-process test server only, not yet against real FTP servers |
| RDP | FreeRDP 3 on a dedicated thread per session, NLA/TLS (legacy RDP security disabled), certificate verification with explicit trust decisions, frame rendering, keyboard (scancodes + Unicode), mouse and wheel, the remote computer's own mouse cursor (native on Windows, painted on Linux, not on macOS yet, ADR 0019), server-side desktop resize, dynamic resolution following the window size (Display Control channel; servers without it keep the profile size, scaled to fit) |
| RDP options (per profile, on for new profiles, ADR 0017) | Graphics pipeline (RDP 8 GFX, software codecs, no H.264), playback of remote audio, text clipboard in both directions (1 MiB limit), file copy-paste through the clipboard in both directions (ADR 0013). Drives, printers, smart cards, ports and microphone are never redirected. Graphics, audio and files not yet verified against a real Windows server |
| RD Gateway (per profile, ADR 0024) | Connect through a Remote Desktop Gateway (HTTPS, port 443 by default) with the session's credentials, or with its own user name and a password kept in the system keychain; the gateway certificate is verified like the server's. Not yet verified against a real gateway |
| Sessions | Explicit connect / disconnect / reconnect / close, typed failures, bounded queues, background sessions, multiple windows, tabs reordered by drag and drop |
| Workspaces | Save the tabs of a window under a name; open a workspace to show its open sessions and connect the others in order, one credential prompt at a time (ADR 0014) |
| Import/export | **Export…** / **Import…** at the bottom of the connection list (**Browse…** opens the system file dialog): archive encrypted with a password (Argon2id, AES-256-GCM), saved passwords included only when ticked (ADR 0023); JSON exports of earlier versions still import. Strict validation, size limits |
| Updates | Checks GitHub Releases at startup (can be turned off) and on **Check for updates** in **About**; one click downloads the new version, verifies its SHA-256, installs it and restarts (ADR 0018). Install verified on Windows only |

Not implemented in V1 (by design, see `PLAN.md`): RDP drive/printer/smart-card/port
and microphone redirection, clipboard images, SSH agent
forwarding, tunnels, jump hosts, automatic reconnection, implicit FTPS (port
990) and active FTP, dragging files from the explorer to the system's file
manager.

## Build from source (Linux)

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
  choose SSH, RDP, FTP or Local terminal at the top. `Enter` in a field saves, `Esc` closes it.
  Passwords typed in the form are saved in the system keychain; leave the
  field empty to be asked at connection time.
- **Dashboard** shows open sessions across all windows, including background
  sessions. **Needs attention** gathers errors, remote disconnections and
  unread terminal bells. Use **View** or **Move here** to see a session.
  When a connected remote session ends, an in-app alert offers a manual
  retry. A server-initiated logout can also trigger it. Disconnecting or
  closing a session yourself leaves it quiet. Nothing reconnects automatically.
- **+ Group** creates a group. Drag a connection onto a group to move it.
  Click **↗** next to its name to review the matching servers, uncheck any
  you want to skip, then click **Connect**. Clear the search first to see
  the whole group. Local terminals are excluded. As with workspaces, open
  sessions move to this window and a capacity check precedes partial opens.
- In the connection editor, set **Favorite** to pin a copy above the list.
  Pick a label color or add a one-line note of up to 512 characters.
  These three settings stay on this device and are excluded from exports
  and duplicates. Notes are plain text. Keep passwords out of them.
  Tags appear in the sidebar and travel with the profile.
- **Edit…** beside **Connections** selects up to 1,000 profiles from the
  current search. Click **Next** to change the group, favorite flag or
  color, replace all tags, or set the initial resolution for an RDP-only
  selection. An empty replacement clears tags. Unselected fields stay
  unchanged. The edit succeeds or fails as a whole and leaves open sessions
  running with their existing settings.
- **RDP / CSV** previews up to 128 files at once (2 MiB total, 5,000
  profiles). Remove credentials first. Confirm to save only valid new
  entries. Duplicates match by protocol, host, port and account. This
  never opens sessions or overwrites profiles. Imported RDP profiles
  start with audio, clipboard and graphics pipeline disabled. Gateway
  and command settings are ignored.
  - CSV uses UTF-8, commas and one record per line. The header must include
    `host`. Optional columns are `name`, `port`, `username`, `domain` and
    `protocol`. RDP is the default. SSH and FTPS require a username. FTP
    selects explicit TLS. Only RDP accepts a domain.
  - A `.rdp` file needs `full address:s:` and may include a port, username,
    domain and desktop size. See [the full format and limits](docs/decisions/0026-bulk-profile-import.md).
- **Search connections** (top of the list) filters by name, host or tag,
  ignoring case. Groups without a match are hidden and matching groups are
  shown expanded while the search is active (their saved state is kept).
  **×** or `Esc` in the field clears the search. `Ctrl+K` shows the list and
  puts the cursor in the search: `↓` / `↑` pick a connection, `Enter` opens
  it (without an arrow, the first match).
- **Recent** shows up to five recently used connections below favorites,
  excluding pinned profiles. It is hidden during search and when there are
  five or fewer connections.
- A click on a connection opens a session in a tab (or shows its open
  session); **✎** on hover edits it. Unknown host keys and untrusted
  certificates require an explicit decision.
- When the server refuses the user name or password (or the passphrase of a
  key is wrong), they are asked again for the same session. The question
  opens by itself when the session is in front; otherwise its banner offers
  **Enter password…**. Nothing is sent again until you confirm. With
  **Save the password in the system keychain** ticked, the new password
  replaces the saved one once the server accepts it.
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
- **Keys ▾** (right end of the tab bar, for a connected remote desktop)
  sends the combinations that your own computer keeps for itself:
  Ctrl+Alt+Del, Ctrl+Shift+Esc, the Windows key, Win+R, Win+E, Alt+Tab,
  Alt+F4 and Print Screen. They act on the remote computer only. The same
  entries are in the session menu (**⋯**), under **Send keys**.
- **Workspaces** (top of the connections list): **+ Save tabs** saves the
  connections open as tabs in this window, in tab order. **Open** (or a
  click on the workspace) brings existing sessions into this window and
  starts new ones in saved order. Password prompts appear one at a time.
  If the workspace exceeds the global session limit, review the counts
  before any tabs move. **Open what fits** reuses existing sessions and
  opens the first new connections that fit. **Cancel** leaves the layout
  unchanged. Hover a workspace for **⟳** (replace with the current tabs),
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
  `Ctrl+Shift+V`; scrollback: mouse wheel or `Shift+PageUp/PageDown`;
  font size: `Ctrl+=` / `Ctrl+-` / `Ctrl+0` (`Cmd` on macOS), for every
  terminal (these keystrokes are not sent to the remote side; `Ctrl+Shift+-`
  still sends `Ctrl+_`).
- A background terminal bell shows a **Bell** badge until you view that
  session. The terminal refuses oversized pastes with a notice. Clipboard
  text is limited to 1 MiB. Encoded input, including bracketed paste
  markers, is limited to 64 KiB for SSH and 1 MiB for local terminals.
- An RDP connection that is still stopping must release its native thread
  before you can reconnect. Retry explicitly once it has stopped. A
  closing session keeps its slot until then.
- Keyboard shortcuts:

  | Action | Outside a session | Everywhere, including inside a session |
  |---|---|---|
  | Next / previous tab | `Ctrl+Tab` / `Ctrl+Shift+Tab` | `Ctrl+Alt+PageDown` / `Ctrl+Alt+PageUp` |
  | Show / hide the connections | `Ctrl+Alt+B` | `Ctrl+Alt+B` |
  | Full screen | `F11` | `Ctrl+Alt+Enter` |
  | New local terminal | `Ctrl+Alt+T` | `Ctrl+Alt+T` |
  | Search the connections | `Ctrl+K` | — |

  `Ctrl+Tab`, `Ctrl+Shift+Tab`, `F11` and `Ctrl+K` are left to the focused terminal or
  remote desktop (remote applications use them); the `Ctrl+Alt` shortcuts are
  handled by Pearl Solutions Remote Client and are not sent to the remote side.
- The layout is remembered across restarts: connections list shown or hidden,
  collapsed groups, the main window size, position and maximized / full
  screen state, and the terminal font size (`ui-prefs.json` in the application
  data directory; it holds no host, user name or password). A saved position
  that is no longer on a connected display is ignored. The terminal font is
  the platform's monospace font; set `"terminal_font_family": "Fira Code"`
  in that file (application closed) to use another installed font.
- **Files** (SSH) opens the SFTP panel. Downloads go to the user's Downloads
  directory. Upload by typing a local path, with **Choose files…** or by
  dropping files from the file explorer onto the panel (folders are skipped; existing remote names are
  never overwritten). **New folder** creates a folder; **…** on an entry
  offers **Rename** and **Delete** (with confirmation; only empty folders).
- **SSH agent**: choose **SSH agent** as the authentication of an SSH
  connection to use the keys of your running agent (`ssh-agent` with
  `SSH_AUTH_SOCK`, the Windows OpenSSH agent or Pageant). Nothing is saved
  and the agent is never forwarded. An application started from a desktop
  launcher on Linux may not see `SSH_AUTH_SOCK`.
- **FTP** connections use FTPS (explicit TLS) unless you choose **Plain FTP
  (unencrypted)**, which sends the password and the files in clear text;
  use it only for servers without FTPS. **Connect** on an FTP connection
  opens the file explorer.
- **File explorer**: **Open file explorer** in the menu of an SSH
  connection, or of a running SSH terminal, opens a separate files session
  in its own tab (closing the terminal does not close it, and the other
  way round). The local pane (left) starts in your Downloads folder, the
  server pane on the right. Each pane has a clickable path, **Up**,
  **Refresh** and sorting by name, size or date; select with Ctrl/Cmd and
  Shift click. **Upload →** and **← Download** (or drag and drop between the
  panes, or from your file manager onto the server pane) queue the
  selection. Scroll through all pending transfers (up to 1,000 per
  session) for progress and **Cancel**. The last 50 results are retained.
  Existing files are never overwritten: downloads get a numbered name, and
  an upload to a name that exists fails for that file. **New folder** works
  on both panes; **Rename** and **Delete** act on the server only (Delete
  asks first, and removes files and empty folders only). Folders are
  transferred with limits (32 levels, 10,000 entries); symbolic links are
  skipped. SFTP files sessions are not saved in workspaces; FTP ones are.
- **Local terminal**: **+** after the last tab, or `Ctrl+Alt+T`, opens your
  default shell in a new tab without saving anything (some Linux desktops
  keep `Ctrl+Alt+T` for their own terminal; use the button there). To keep
  one, create a connection of type **Local terminal** and pick the default
  shell, a detected shell (PowerShell, `cmd`, a WSL distribution, or the
  shells of `/etc/shells`) or **Custom command** (program and arguments
  separated by spaces), with an optional start folder. When the program
  exits, the tab says so and **Reconnect** starts it again; closing the
  session ends the program. A local terminal that runs a program is not
  imported from a file: create it again in the form.
- **Trusted hosts** lists and forgets trusted SSH keys and RDP and FTPS
  certificates.
- The version is shown at the top of the connections list. **About** next to
  it gives the details of the build: commit, build date, platform, FreeRDP
  and Rust versions, and the location of the running executable. **Copy
  details** copies them for a bug report, without the location.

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
| `crates/protocol-api` | Engine contracts: commands, events, surfaces, trust verification, protocol-neutral remote file system (`files`) |
| `crates/session-manager` | Session ownership and supervision |
| `crates/terminal-engine` | Terminal state (alacritty_terminal) and key encoding |
| `crates/ssh-engine` | SSH engine (russh) |
| `crates/sftp-engine` | SFTP client (russh-sftp) |
| `crates/ftp-engine` | FTP and FTPS files sessions (suppaftp, rustls) |
| `crates/local-engine` | Local terminal: program in a pseudo-terminal, shell detection |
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
[`docs/decisions/`](docs/decisions/). Contributing: [`CONTRIBUTING.md`](CONTRIBUTING.md);
reporting a vulnerability: [`SECURITY.md`](SECURITY.md).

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

SSH agent authentication, the file explorer and FTP/FTPS (ADR 0020–0022) come
with automated tests against an in-process SSH agent, an in-process FTP/FTPS
test server (TLS with a test certificate authority) and in-memory file
systems; they have not been tried against real servers yet.

macOS (Apple Silicon, Homebrew FreeRDP 3.34): release build, start-up and
on-screen rendering of the main window and profile form; build notes in
[`docs/BUILDING.md`](docs/BUILDING.md#macos).

Windows 11 x64 (MSVC, FreeRDP 3.32.2 from vcpkg): debug build, unit tests,
start-up and on-screen rendering of the main window and profile form; build
notes in [`docs/BUILDING.md`](docs/BUILDING.md#windows).

Not verified: connections to real Windows servers for dynamic resolution,
the graphics pipeline, audio, file copy-paste, the remote mouse cursor, the
**Keys** menu and a refused RDP password (the RDP connection and
text clipboard were reported working by the project owner), the Windows and
macOS clipboard file-list code (type-checked with `cargo clippy --target`
only), Intel
Macs, packaging and signing, on-screen rendering on a physical Linux display
(GPUI did not present frames on the Xvfb/llvmpipe setup available here,
including GPUI's own examples), Secret Service/Keychain integration on a
desktop session, FTP/FTPS against real servers (vsftpd, ProFTPD, FileZilla
Server), Pageant and the Windows OpenSSH agent pipe, local terminals on
Windows (ConPTY, PowerShell, `cmd`) and WSL (ADR 0025; tested on macOS
only).

## Licence

MIT — see [`LICENSE`](LICENSE). Third-party licences: [`docs/DEPENDENCIES.md`](docs/DEPENDENCIES.md).
