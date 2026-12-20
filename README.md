<p align="center">
  <a href="https://github.com/pearl-solutions/pearl-solutions-rdp-client/releases/latest"><img src="docs/images/banner.png" width="830" alt="Pearl Solutions Remote Client: all your servers in one window, with a saved workspace of SSH sessions open"></a>
</p>

<p align="center">
  <a href="https://github.com/pearl-solutions/pearl-solutions-rdp-client/releases/latest"><strong>Download</strong></a> &middot;
  <a href="#install"><strong>Install</strong></a> &middot;
  <a href="docs/USER_GUIDE.md"><strong>User guide</strong></a> &middot;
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
Older clients refuse the upgraded database
([how to back it up](docs/USER_GUIDE.md#back-up-before-upgrading)).

Download the file for your system from the [latest release](https://github.com/pearl-solutions/pearl-solutions-rdp-client/releases/latest).

| System | File | First launch |
|---|---|---|
| **Windows** 10/11 x64 | `…-windows-x86_64.zip` | Unzip and run `pearl-solutions-remote-client.exe`. FreeRDP is included. |
| **Windows** 11 on ARM | `…-windows-aarch64.zip` | Same as x64 (not tested on a device yet). |
| **macOS** Apple Silicon | `…-macos-arm64.zip` | `brew install freerdp`, unzip, move the app to Applications and open it. macOS 15 and later: then **System Settings → Privacy & Security → Open Anyway** ([details](docs/USER_GUIDE.md#macos-apple-silicon)). |
| **Linux** x86_64 | `…-linux-x86_64.tar.gz` | Ubuntu 24.04 or newer, with `sudo apt install libfreerdp3-3 libfreerdp-client3-3 libwinpr3-3`. |
| **Linux** aarch64 | `…-linux-aarch64.tar.gz` | Same as x86_64 (not tested on a device yet). |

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
| Terminal | `alacritty_terminal` VT engine: UTF-8, 16/256/true colour, wide characters, bounded scrollback, selection/copy (double click: word, triple click: line), scrollback search, confirmation of multi-line pastes, http/https links (plain text and OSC 8), bracketed paste, OSC 52 disabled |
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

The **[user guide](docs/USER_GUIDE.md)** explains every feature step by
step: connections (SSH and agent, RDP and RD Gateway, FTP/FTPS, local
terminal), terminal copy/paste, search, links and safe paste, tabs,
windows, workspaces and full screen, group connect and bulk edit, import
and export, updates, the language setting, the keyboard shortcuts of each
platform, where the logs and data are, and troubleshooting.

In short:

- **+ New connection** creates a connection; a click on it in the list
  opens a session in a tab. Unknown host keys and certificates need your
  decision; a changed one is blocked.
- Right click a connection or a tab for its actions; **Keys ▾** sends
  Ctrl+Alt+Del and other reserved keys to a remote desktop.
- `Ctrl+K` searches the connections; `Ctrl+Alt+T` opens a local terminal;
  terminal copy/paste is `Ctrl+Shift+C` / `Ctrl+Shift+V` (`Cmd+C` /
  `Cmd+V` on macOS). All shortcuts:
  [user guide, section 12](docs/USER_GUIDE.md#12-keyboard-shortcuts).
- Optional settings live in `config.toml`; logs are in the data folder,
  and `PEARL_REMOTE_CLIENT_LOG=debug` raises their level:
  [settings and files](docs/USER_GUIDE.md#11-settings-and-files),
  [troubleshooting](docs/USER_GUIDE.md#14-troubleshooting).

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
| `crates/platform` | Platform services GPUI lacks: file lists on the system clipboard (Windows/macOS, ADR 0013), the remote RDP cursor over the window (Windows, ADR 0019) |
| `crates/application` | Use cases, trust service, import/export, window/tab model, update service |
| `crates/updater` | Release check, download and checksum, archive extraction, self-install (ADR 0018) |
| `crates/ui` | GPUI presentation |
| `crates/app` | `pearl-solutions-remote-client` binary |

Documentation: [`docs/USER_GUIDE.md`](docs/USER_GUIDE.md) (using the application,
troubleshooting), [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md),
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
Macs, installers and code signing (the portable archives are built by the
`Package` workflow for every release), on-screen rendering on a physical Linux display
(GPUI did not present frames on the Xvfb/llvmpipe setup available here,
including GPUI's own examples), Secret Service/Keychain integration on a
desktop session, FTP/FTPS against real servers (vsftpd, ProFTPD, FileZilla
Server), Pageant and the Windows OpenSSH agent pipe, local terminals on
Windows (ConPTY, PowerShell, `cmd`) and WSL (ADR 0025; tested on macOS
only), the Windows and Linux aarch64 archives (built by a workflow job that
has not run yet, never tried on a device).

## Licence

MIT — see [`LICENSE`](LICENSE). Third-party licences: [`docs/DEPENDENCIES.md`](docs/DEPENDENCIES.md).
