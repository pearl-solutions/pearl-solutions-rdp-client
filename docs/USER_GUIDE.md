# User guide

How to install and use Pearl Solutions Remote Client, and what to do when
something goes wrong. The feature overview is in the
[README](../README.md); security properties are in
[`SECURITY.md`](SECURITY.md); building from source is in
[`BUILDING.md`](BUILDING.md).

Contents:

1. [Install and first launch](#1-install-and-first-launch)
2. [Connections](#2-connections)
3. [Terminals](#3-terminals)
4. [Remote desktops (RDP)](#4-remote-desktops-rdp)
5. [Files: SFTP, FTP and FTPS](#5-files-sftp-ftp-and-ftps)
6. [Tabs, windows, workspaces and full screen](#6-tabs-windows-workspaces-and-full-screen)
7. [Organising connections](#7-organising-connections)
8. [Import and export](#8-import-and-export)
9. [Updates and the changelog](#9-updates-and-the-changelog)
10. [Language](#10-language)
11. [Settings and files](#11-settings-and-files)
12. [Keyboard shortcuts](#12-keyboard-shortcuts)
13. [Privacy and security](#13-privacy-and-security)
14. [Troubleshooting](#14-troubleshooting)
15. [Reporting a bug or a vulnerability](#15-reporting-a-bug-or-a-vulnerability)

## 1. Install and first launch

Download the archive for your system from the
[latest release](https://github.com/pearl-solutions/pearl-solutions-rdp-client/releases/latest).
Each release also has `SHA256SUMS.txt`: compare it with the archive's
SHA-256 if you want to be sure the download is intact. The archives are
portable (no installer) and **not code-signed**, so the system warns the
first time.

**Before upgrading**, back up your profile database (see
[Back up before upgrading](#back-up-before-upgrading)): a new version may
migrate it, and older versions then refuse it.

### Windows

| Archive | Systems |
|---|---|
| `…-windows-x86_64.zip` | Windows 10 and 11, x64 |
| `…-windows-aarch64.zip` | Windows 11 on ARM. Not tested on a device yet. |

1. Unzip the archive in a folder you can write to (for example in your
   user folder). Keep the files together: FreeRDP and its DLLs are next to
   the executable. A folder you cannot write to prevents one-click updates.
2. Run `pearl-solutions-remote-client.exe`.
3. SmartScreen says the app is unrecognised: click **More info**, then
   **Run anyway**.

### macOS (Apple Silicon)

The archive is `…-macos-arm64.zip`. Intel Macs are not supported by the
release archives.

1. Install FreeRDP with [Homebrew](https://brew.sh): `brew install freerdp`.
   The app does not start without it.
2. Unzip the archive and move **Pearl Solutions Remote Client.app** to
   **Applications** with the Finder (drag it). Do this before the first
   launch: macOS runs an app opened where it was unzipped from a hidden
   read-only copy, and that copy cannot update itself ("macOS runs this
   copy from a read-only location"). If that message appears, quit the app,
   move it with the Finder, and open it again.
3. Open it. The app is not notarized, so macOS refuses to open it the first
   time:
   - **macOS 15 (Sequoia) and later:** click **Done** in the warning, open
     **System Settings → Privacy & Security**, scroll to the message about
     the app and click **Open Anyway**, then confirm. Right-click → **Open**
     no longer bypasses this check on macOS 15.
   - **macOS 14 and earlier:** right-click the app → **Open**, then
     **Open**.
   - Alternatively, in Terminal, remove the quarantine attribute of the
     downloaded copy, then open it normally:

     ```bash
     xattr -dr com.apple.quarantine "/Applications/Pearl Solutions Remote Client.app"
     ```

     Only do this for an archive you downloaded from the release page and
     checked against `SHA256SUMS.txt`.

Updates installed by the app itself carry no quarantine attribute, so this
is needed only once.

### Linux

| Archive | Systems |
|---|---|
| `…-linux-x86_64.tar.gz` | Ubuntu 24.04 or newer, or a distribution at least as recent |
| `…-linux-aarch64.tar.gz` | Same, on 64-bit ARM. Not tested on a device yet. |

1. Install FreeRDP 3. On Ubuntu:
   `sudo apt install libfreerdp3-3 libfreerdp-client3-3 libwinpr3-3`.
   The system must also provide a Vulkan driver, fontconfig, xkbcommon and
   X11 or Wayland.
2. Extract the archive and run `./pearl-solutions-remote-client` in the
   extracted folder. `ldd ./pearl-solutions-remote-client | grep "not found"`
   lists missing libraries.
3. Optional: the `README.txt` in the archive has the commands that install
   a launcher and icons for your user.

Saved passwords use the Secret Service (GNOME Keyring, KeePassXC…). Without
one, passwords are asked at each connection.

### First steps

Press **+ New connection**, choose SSH, RDP, FTP or Local terminal at the
top of the form, fill it in and save. A click on the connection in the list
opens it in a tab. Nothing connects by itself when the application starts.

Coming from **Remote Manager** (the former name)? Profiles, trusted hosts,
workspaces, settings and saved passwords are moved to the new names on the
first start.

## 2. Connections

### The connection form

- **+ New connection** opens the form in front of the window; **✎** next to
  a connection (on hover), or **Edit** in its right-click menu, edits it.
- `Tab` and `Shift+Tab` move between fields, `Enter` in a field saves, `Esc`
  closes the form.
- Passwords typed in the form are saved in the system keychain. Leave the
  field empty to be asked at connection time ("Leave empty to keep / not
  save" when editing).
- **Delete…** asks for confirmation and removes the saved password; open
  sessions of that connection keep running until you close them.

When a server refuses the user name or password (or a key passphrase is
wrong), the question is asked again for the same session. Nothing is sent
again until you confirm. With **Save the password in the system keychain**
ticked, the new password replaces the saved one once the server accepts it.

### SSH

- **Authentication:** **Password**, **Private key** (a key file; an
  encrypted key needs its passphrase) or **SSH agent**.
- **SSH agent** uses the keys of your running agent: `ssh-agent` (through
  `SSH_AUTH_SOCK`), the Windows OpenSSH agent or Pageant. The agent signs;
  the keys never reach the application, at most 5 keys are tried, and the
  agent is never forwarded to the server. On Linux, an application started
  from a desktop launcher may not see `SSH_AUTH_SOCK`; start it from a
  terminal where the agent works. Pageant and the Windows OpenSSH agent
  have not been tested on Windows yet.
- **Host keys:** the first connection to a server shows its key fingerprint.
  Compare it with the fingerprint your administrator gives you, then choose
  **Accept once**, **Accept and remember** or **Reject (do not connect)**.
  A key that differs from the remembered one is blocked: see
  [Host key changed](#ssh-host-key-changed).
- Keepalive, timeouts and scrollback lines are under **Terminal and
  network**.

### RDP

- **Server**, **User name**, **Domain (optional)** and **Password**.
- **Display:** initial width and height. The resolution then follows the
  window size when the server supports it; otherwise the desktop keeps the
  profile size, scaled to fit.
- **Security:** **Negotiate**, **NLA only** or **TLS only**. Certificates
  are always verified; legacy RDP security is not offered.
- **Optional features** (all on for new connections; audio, clipboard and
  files are off for imported ones):
  - **Graphics pipeline (RDP 8+)** — modern codecs, decoded in software (no
    H.264).
  - **Play remote audio on this computer** — the microphone is never
    shared.
  - **Share clipboard text** — up to 1 MiB, both ways. Text copied here
    becomes available to the server when you return to the session. Images
    are not shared.
  - **Copy and paste files** — needs clipboard text sharing; see
    [Files over the RDP clipboard](#files-over-the-rdp-clipboard).

  Turn the clipboard and file options off for servers you do not trust:
  such a server can read what you copy while the session is in front.
  Drives, printers, smart cards and ports are never redirected.
- **Gateway:** tick **Connect through an RD Gateway** to reach the server
  through a Remote Desktop Gateway over HTTPS (port 443 by default). With
  **Use the same credentials as the session** ticked, the gateway receives
  the session's user name and password; otherwise give the gateway its own
  user name (`user@domain` for a domain account) and password, kept in the
  system keychain. The gateway certificate is verified like the server's.
  Not yet tested against a real gateway.

### FTP and FTPS

- FTP connections use **FTPS (explicit TLS)** unless you choose **Plain FTP
  (unencrypted)**, which sends the password and the files in clear text.
  Use plain FTP only for servers without FTPS.
- Passive mode only. Implicit FTPS (port 990) and active FTP are not
  supported.
- The FTPS certificate is verified like an RDP certificate.
- **Connect** on an FTP connection opens the file explorer
  ([section 5](#5-files-sftp-ftp-and-ftps)). Tested against a test server
  only, not yet against real FTP servers.

### Local terminal

- **+** after the last tab, or `Ctrl+Alt+T`, opens your default shell in a
  new tab without saving anything. Some Linux desktops keep `Ctrl+Alt+T`
  for their own terminal; use the button there.
- **▾** next to **+** (or a right click on **+**) lists the shells found on
  this computer: PowerShell, PowerShell 7, `cmd` and WSL distributions on
  Windows; `$SHELL` and `/etc/shells` elsewhere.
- To keep one, create a connection of type **Local terminal** and pick
  **Default shell**, a detected shell or **Custom command** (program and
  arguments separated by spaces), with an optional start folder.
- When the program exits (`exit`, `Ctrl+D`), the tab offers **Restart** (a
  new shell in the same tab) and **Close** (no question). Closing a running
  session ends the program.
- A local terminal that runs a custom program is not imported from a file:
  create it again in the form.
- Tested on macOS. Windows (ConPTY) and WSL have not been tested yet.

## 3. Terminals

SSH and local terminals share these features:

- **Select** with the mouse; a double click selects a word, a triple click a
  line.
- **Copy and paste:** `Ctrl+Shift+C` / `Ctrl+Shift+V`; on macOS also
  `Cmd+C` / `Cmd+V`. A right click opens **Copy**, **Paste**, **Select
  all** and **Find…**. Select all: `Cmd+A` on macOS, or the menu.
- **Safe paste:** pasting several lines asks first. The dialog shows the
  number of lines and the first ones; `Enter` pastes, `Esc` cancels. A single
  line is pasted at once. Oversized pastes are refused with a notice
  (clipboard text up to 1 MiB; encoded input up to 64 KiB for SSH and 1 MiB
  for local terminals).
- **Find in the scrollback:** `Ctrl+Shift+F` (`Cmd+F` on macOS) opens a
  search bar. Plain text, case insensitive; matches are highlighted.
  `Enter` or **↑** goes to the next older match, `Shift+Enter` or **↓** to
  the next newer one; the search wraps around. `Esc` closes the bar.
- **Links:** `Ctrl+click` (`Cmd+click` on macOS) opens an `http` or `https`
  link in your browser, whether written in the text or sent as an OSC 8
  hyperlink; it is underlined while the key is held. Other schemes
  (`file:`, `javascript:`, custom ones) are never opened. A link wrapped
  over two lines is not detected.
- **Scrollback:** mouse wheel or `Shift+PageUp` / `Shift+PageDown`.
- **Font size:** `Ctrl+=` / `Ctrl+-` / `Ctrl+0` (`Cmd` on macOS), for every
  terminal at once. These keys are not sent to the remote side;
  `Ctrl+Shift+-` still sends `Ctrl+_`. The size is remembered.
- **Font family:** the platform's monospace font by default. To use another
  installed font, quit the application and set `"terminal_font_family":
  "Fira Code"` (for example) in `ui-prefs.json`
  ([section 11](#11-settings-and-files)).
- **Bell:** a bell in a background terminal shows a **Bell** badge until you
  view that session.
- Servers cannot write to your clipboard (OSC 52 is disabled).

## 4. Remote desktops (RDP)

- **Keys ▾** (right end of the tab bar, for a connected remote desktop)
  sends the combinations your own computer keeps for itself: Ctrl+Alt+Del,
  Ctrl+Shift+Esc, the Windows key, Win+R, Win+E, Alt+Tab, Alt+F4 and Print
  Screen. The same entries are in the session menu (**⋯**), under **Send
  keys**.
- The remote computer's mouse cursor is shown natively on Windows and
  painted on Linux; macOS shows the local arrow.
- **Full screen:** see [Full screen](#full-screen).

### Files over the RDP clipboard

With **Copy and paste files** ticked:

- **To the remote computer:** drop files or folders on the session, or copy
  them in your file manager (Windows and macOS) and return to the session,
  then paste in the remote session (`Ctrl+V`).
- **From the remote computer:** copy files in the session; a banner offers
  **Save to Downloads**. Existing files are never overwritten. On Windows and
  macOS the saved files are also put on the local clipboard, so you can
  paste them in any folder.

Linux file managers' clipboard formats are not supported: drop files on the
session instead. Graphics, audio, file copy-paste and the remote cursor
have not been verified against a real Windows server yet.

## 5. Files: SFTP, FTP and FTPS

### File explorer

**Open file explorer** in the menu of an SSH connection (or of a running SSH
terminal), or **Connect** on an FTP connection, opens a two-pane explorer
in its own tab. For SSH it is a separate session: closing the terminal does
not close it, and the other way round.

- The local pane (left) starts in your Downloads folder; the server pane is
  on the right. Each pane has a clickable path, **Up**, **Refresh** and
  sorting by name, size or date. Select several entries with Ctrl/Cmd and
  Shift click.
- **Upload →** and **← Download**, or drag and drop between the panes (or
  from your file manager onto the server pane), queue the selection.
- The transfer queue shows progress and **Cancel** for up to 1,000 pending
  transfers per session; the last 50 results are kept.
- Existing files are never overwritten: downloads get a numbered name, and
  an upload to a name that exists fails for that file.
- An SFTP upload appears under its real name once it is complete. If the
  connection drops, a `.pearl-upload-….part` file may stay on the server:
  you can delete it. An account that may not rename or delete files gets
  them directly under their real name, and an empty `.part` file may stay.
- **New folder** works on both panes; **Rename** and **Delete** act on the
  server only (Delete asks first and removes files and empty folders only).
- Folders are transferred with limits (32 levels, 10,000 entries);
  symbolic links are skipped.
- SFTP explorer sessions are not saved in workspaces; FTP ones are.

### SFTP panel of an SSH terminal

**Files** on an SSH terminal opens a side panel. Downloads go to your
Downloads folder. Upload by typing a local path, with **Choose files…** or
by dropping files on the panel (folders are skipped; existing remote names
are never overwritten). **New folder** creates a folder; **…** on an entry
offers **Rename** and **Delete** (with confirmation; only empty folders).

## 6. Tabs, windows, workspaces and full screen

Sessions belong to the application, not to tabs: switching tabs, sending a
session to the background, moving it to another window or closing a window
never disconnects it. Closing a session is always an explicit action, and
nothing reconnects automatically.

### Tabs and windows

- Drag a tab to reorder it; sessions keep running.
- **×**, a middle click on the tab or the close shortcut asks before closing
  a running session (or sends it to the background). A session that has
  already ended closes at once.
- The tab menu (**⋯** or right click) has **Disconnect** / **Reconnect**,
  **Duplicate** (a second session to the same connection, or the same local
  shell), **Full screen**, **Send to background**, **Move to a new window**
  and **Close session**.
- **Dashboard** shows open sessions across all windows, background ones
  included. **Needs attention** gathers errors, remote disconnections and
  unread bells. **View** or **Move here** shows a session.
- When a connected remote session ends unexpectedly (or the server logs you
  out), an alert offers a manual retry. Disconnecting or closing a session
  yourself stays quiet.
- **«** in the tab bar hides the connections list; **»** shows it again.

### Full screen

- **⛶** in the tab bar (or `F11` outside a session, `Ctrl+Alt+Enter`
  everywhere) switches the window to full screen and back. Sessions keep
  running and remote desktops adapt to the new size.
- A **remote desktop in full screen** fills the whole screen: the tab bar
  and the connections list are hidden and the remote resolution follows.
  Move the pointer to the top edge to show a bar with the session name,
  **Keys ▾**, **Exit full screen** and **Disconnect**. The keyboard stays
  with the remote desktop; `Ctrl+Alt+Enter` leaves full screen. Other tabs
  keep the tab bar in full screen.

### Workspaces

- **+ Save tabs** (top of the connections list) saves the connections open
  as tabs in this window, in tab order, under a name.
- **Open** (or a click on the workspace) brings existing sessions into this
  window and starts the others in the saved order. Password prompts appear
  one at a time.
- If the workspace exceeds the session limit (32 by default), you review
  the counts first: **Open what fits** or **Cancel**.
- Hover a workspace for **⟳** (replace with the current tabs), **✎**
  (rename) and **×** (delete; connections and sessions are kept).

The layout is remembered across restarts: connections list shown or hidden,
collapsed groups, the main window size, position and maximized or full
screen state, and the terminal font size.

## 7. Organising connections

- **Search connections** (top of the list) filters by name, host or tag,
  ignoring case. `Ctrl+K` shows the list and puts the cursor in the search;
  `↓` / `↑` pick a connection, `Enter` opens it, `Esc` clears the search.
- **Recent** shows up to five recently used connections, except favorites.
  It is hidden during a search and when there are five connections or
  fewer.
- While a search is active, groups without a match are hidden and matching
  groups are shown expanded.
- **Favorite**, a label color and a one-line note (up to 512 characters,
  plain text) are set in the connection editor. A favorite is listed under
  **Favorites** only, not again in its group (it still counts in the group
  and connects with it). They stay on this device and are not exported. Keep passwords out of notes. Tags travel with the
  connection.
- **+ Group** creates a group; drag a connection onto it to move it.
- **Group connect:** click **↗** next to a group name, uncheck the servers
  to skip, then **Connect**. Clear the search first to see the whole group.
  Local terminals are excluded. Open sessions move to this window, and the
  session limit is checked as for workspaces.
- **Bulk edit:** **Edit…** beside **Connections** selects up to 1,000
  connections from the current search. **Next** lets you change the group,
  favorite flag or color, replace all tags, or set the initial resolution of
  an RDP-only selection. An empty tag replacement clears the tags. Fields
  you leave unselected stay unchanged. The
  edit succeeds or fails as a whole; open sessions keep their settings.
- The right-click menu of a connection has **Connect** (or **Open
  session**), **Open another session**, **Session actions…**, **Edit**,
  **Duplicate** (without the saved password), **Move to group** and
  **Delete…**.

## 8. Import and export

### Encrypted archive

**Export…** at the bottom of the connection list writes every connection
and group to an archive encrypted with a password you choose (at least 8
characters). Saved passwords are included only if you tick **Include the
saved passwords**. Anyone who has the archive and its password gets those
passwords; a lost archive password cannot be recovered.

**Import…** reads such an archive (or a JSON export of an earlier version).
Nothing is overwritten: a conflicting connection gets a new identity.
Imported RDP connections have audio, clipboard and file sharing turned off.

### RDP and CSV files

**RDP / CSV** previews up to 128 files at once (2 MiB in total, 5,000
connections). Remove credentials from the files first. Confirm to save only
the valid new entries; duplicates (same protocol, host, port and account)
are skipped. This never opens sessions or changes existing connections.
Gateway and command settings of `.rdp` files are ignored.

- **CSV:** UTF-8, commas, one record per line. The header must include
  `host`; optional columns are `name`, `port`, `username`, `domain` and
  `protocol` (RDP by default). SSH and FTPS need a user name; `ftp` means
  explicit TLS; only RDP accepts a domain. Example:

  ```csv
  name,host,port,username,protocol
  Build server,build.example.test,22,deploy,ssh
  Office desktop,desktop.example.test,,,rdp
  ```

- **`.rdp`:** needs `full address:s:` and may include a port, user name,
  domain and desktop size. Full format and limits:
  [ADR 0026](decisions/0026-bulk-profile-import.md).

## 9. Updates and the changelog

- At startup the application asks GitHub, once, whether a newer published
  release exists. **Check for updates** in **About** (next to the version at
  the top of the connections list) checks at once.
- A card then offers **Install and restart**, **Release notes** and
  **Later**. Under **What's new** it lists the notes of every version
  between yours and the new one, so skipped versions are included (up to
  the 20 latest releases).
- **Install and restart** downloads the archive for your system and
  architecture, checks it against the release's `SHA256SUMS.txt`, replaces
  the installed files and restarts. Open sessions are closed only after
  you confirm. Nothing is downloaded before you click.
- The application must be able to write to its own folder. Otherwise, or
  for a development build, only the release page link is offered.
- To never contact GitHub, set `check_at_startup = false` under
  `[updates]` in `config.toml` ([section 11](#11-settings-and-files)).
- macOS and Linux updates do not update FreeRDP: keep it up to date with
  Homebrew or your distribution.
- Back up your profile database before upgrading
  ([why](#back-up-before-upgrading)).

## 10. Language

The interface is available in English, French, Spanish and German. By
default it uses the first of your system's preferred languages that it
supports, and English otherwise. To choose another one, open **About**
(top of the sidebar, next to the product name) and pick it on the
**Language** row: **System** follows the system again. The change
applies at once, without a restart, and is remembered in `ui-prefs.json`. Remote content (terminal output,
remote desktops, file names) is never translated, and some error details
from the connection engines stay in English.

Version 1.10.0 and earlier are English only.

## 11. Settings and files

| What | Windows | macOS | Linux |
|---|---|---|---|
| Data folder (database, `ui-prefs.json`, logs, FreeRDP folder) | `%LOCALAPPDATA%\PearlSolutions\RemoteClient\data\` | `~/Library/Application Support/com.PearlSolutions.RemoteClient/` | `~/.local/share/remoteclient/` (or `$XDG_DATA_HOME/remoteclient/`) |
| Configuration (`config.toml`) | `%APPDATA%\PearlSolutions\RemoteClient\config\` | same folder as the data | `~/.config/remoteclient/` (or `$XDG_CONFIG_HOME/remoteclient/`) |
| Logs | `logs\` in the data folder | `logs/` in the data folder | `logs/` in the data folder |
| Saved passwords | Windows Credential Manager | Keychain | Secret Service (GNOME Keyring, KeePassXC…) |
| Downloads (explorer, SFTP panel, RDP files) | your Downloads folder | your Downloads folder | your Downloads folder (XDG) |

The data folder holds:

- `profiles.sqlite3` (with `-wal` and `-shm` files while the application
  runs): connections, groups, tags, trusted hosts, workspaces, favorites,
  colors and notes. No password.
- `ui-prefs.json`: window layout and terminal font. No host, user name or
  password.
- `logs/`: daily log files and `panic.log`.

`config.toml` is optional; every key has a default:

```toml
[limits]
max_sessions = 32          # 1 to 256
prompt_timeout_secs = 300  # 10 to 3600
stop_timeout_secs = 5      # 1 to 60

[logging]
level = "info"   # or set PEARL_REMOTE_CLIENT_LOG
max_files = 7    # daily log files kept, 1 to 365

[updates]
check_at_startup = true   # false: never contact GitHub
```

An invalid file is ignored (defaults apply) and a warning is written to the
log.

## 12. Keyboard shortcuts

On macOS, `Ctrl` is the Control key and `Alt` is Option.

### Application

| Action | Windows and Linux | macOS |
|---|---|---|
| Next / previous tab (outside a session) | `Ctrl+Tab` / `Ctrl+Shift+Tab` | `Ctrl+Tab` / `Ctrl+Shift+Tab` |
| Next / previous tab (everywhere) | `Ctrl+Alt+PageDown` / `Ctrl+Alt+PageUp` | `Ctrl+Alt+PageDown` / `Ctrl+Alt+PageUp` |
| Go to tab 1 to 9 | `Ctrl+Alt+1` … `Ctrl+Alt+9` | `Cmd+1` … `Cmd+9` |
| Close the tab | `Ctrl+Shift+W` | `Cmd+W` |
| Reconnect an ended session (restart a local shell) | `Ctrl+Shift+R` | `Cmd+R` |
| Show / hide the connections | `Ctrl+Alt+B` | `Ctrl+Alt+B` |
| Full screen (outside a session) | `F11` | `F11` |
| Full screen, or leave RDP full screen (everywhere) | `Ctrl+Alt+Enter` | `Ctrl+Alt+Enter` |
| New local terminal | `Ctrl+Alt+T` | `Ctrl+Alt+T` |
| Search the connections (outside a session) | `Ctrl+K` | `Ctrl+K` |
| In the search: pick, open, clear | `↓` `↑`, `Enter`, `Esc` | `↓` `↑`, `Enter`, `Esc` |
| In a dialog: cancel or close (a trust prompt is refused) | `Esc` | `Esc` |
| Connection form: next / previous field, save, close | `Tab` / `Shift+Tab`, `Enter`, `Esc` | `Tab` / `Shift+Tab`, `Enter`, `Esc` |

"Outside a session" shortcuts are left to the focused terminal or remote
desktop, because remote applications use them. The `Ctrl+Alt` shortcuts
are handled by the application and never sent to the remote side, except a
`Ctrl+Alt+digit` that types a character on your keyboard layout (AltGr on
Windows, for example `@` on a Belgian keyboard): it types the character. The
reconnect shortcut and a tab number with no tab still reach the session.
`Ctrl+W` is not used, because terminals send it to the remote shell.

### Terminal

| Action | Windows and Linux | macOS |
|---|---|---|
| Copy | `Ctrl+Shift+C` | `Cmd+C` or `Ctrl+Shift+C` |
| Paste | `Ctrl+Shift+V` | `Cmd+V` or `Ctrl+Shift+V` |
| Select all | right-click menu | `Cmd+A` |
| Find in the scrollback | `Ctrl+Shift+F` | `Cmd+F` |
| In the search bar: older match, newer match, close | `Enter`, `Shift+Enter`, `Esc` | `Enter`, `Shift+Enter`, `Esc` |
| Scroll one page | `Shift+PageUp` / `Shift+PageDown` | `Shift+PageUp` / `Shift+PageDown` |
| Font size bigger / smaller / default | `Ctrl+=` / `Ctrl+-` / `Ctrl+0` | `Cmd+=` / `Cmd+-` / `Cmd+0` |
| Open a link | `Ctrl+click` | `Cmd+click` |
| Multi-line paste dialog: paste, cancel | `Enter`, `Esc` | `Enter`, `Esc` |

### Remote desktop

Every key goes to the remote computer except the application's `Ctrl+Alt`
shortcuts above. Use **Keys ▾** for Ctrl+Alt+Del, the Windows key, Alt+Tab
and the other combinations your own system keeps
([section 4](#4-remote-desktops-rdp)).

## 13. Privacy and security

- **Passwords** are stored only in the system keychain (Credential Manager,
  Keychain, Secret Service), never in the database, the logs or a plain
  file. They leave it only inside an encrypted archive, when you ask for it.
- **SSH host keys** and **RDP, RD Gateway and FTPS certificates** need your
  decision the first time; a changed key or certificate is blocked until you
  replace it explicitly. **Trusted hosts** lists them and lets you forget
  one.
- **RDP sharing:** with the clipboard options on, the server can read text
  and files you copy here once you return to its session. Turn them off for
  servers you do not trust.
- **Logs** never contain passwords, host names, user names, file names or
  terminal content by design. Still review a log before sharing it,
  especially at `debug` or `trace` level.
- **Network:** the application opens no listening port. Apart from your
  connections, it contacts only GitHub for the update check, which you can
  turn off. No telemetry.
- Details: [`SECURITY.md`](SECURITY.md).

## 14. Troubleshooting

### Logs

Logs are in the `logs` folder of the data folder
([section 11](#11-settings-and-files)), one file per day:
`pearl-solutions-remote-client.YYYY-MM-DD.log`. The last 7 days are kept by
default (`max_files`). Crashes are also written to `panic.log` in the same
folder.

To get more detail, raise the log level before starting the application,
reproduce the problem, then set it back:

- for one run, set the environment variable `PEARL_REMOTE_CLIENT_LOG`
  (`debug`, or a filter such as `info,ssh_engine=debug`):
  - Windows (PowerShell, in the application folder):
    `$env:PEARL_REMOTE_CLIENT_LOG = "debug"; .\pearl-solutions-remote-client.exe`
  - macOS: `PEARL_REMOTE_CLIENT_LOG=debug "/Applications/Pearl Solutions Remote Client.app/Contents/MacOS/pearl-solutions-remote-client"`
  - Linux: `PEARL_REMOTE_CLIENT_LOG=debug ./pearl-solutions-remote-client`
- or permanently, `level = "debug"` under `[logging]` in `config.toml`.

The environment variable wins over `config.toml`. On macOS and Linux,
warnings and errors are also printed to the terminal the application was
started from.

**About** shows the version, commit, build date, platform, FreeRDP and
Rust versions and the location of the running program. **Copy details**
copies them for a bug report, without the location.

### SSH host key changed

The dialog **SSH host key changed** (red frame) means the server presented
a different key from the one you trusted. It can be a man-in-the-middle
attack. Do not replace it unless the server administrator confirms that the
server was reinstalled or its key rotated, and the new fingerprint matches
what they give you. Then **Replace the trusted key and connect**; otherwise
**Reject (do not connect)**. A rejected key ends with "Host key changed" or
"Host key not trusted".

### Certificate not trusted or changed

RDP servers often use a self-signed certificate. The first connection shows
its details: check the fingerprint with the administrator, then **Accept
once** or **Accept and remember**. "Certificate not trusted" means it was
rejected. **RDP certificate changed**, **RD Gateway certificate changed** or
a changed FTPS certificate is blocked like a changed SSH key; replace it
only if you know it was renewed. To start over, forget the entry in
**Trusted hosts**.

### Authentication failed (RDP, NLA)

- "Authentication failed": the password is asked again for the same
  session. Check the user name and the **Domain (optional)** field
  against what your server expects.
- Several failures can lock the account on the server: nothing is sent
  again until you confirm the dialog.
- If the server does not support NLA, set **Security** to **Negotiate** or
  **TLS only**. Without NLA, the password is checked by the remote logon
  screen, and the application cannot tell whether it was right.
- "Credentials unavailable": no password was saved and none was given, or
  the keychain could not be read (see below).

### Gateway login failed

"Gateway login failed" means the RD Gateway refused or could not get its
credentials. If **Use the same credentials as the session** is ticked, the
session account must also be allowed on the gateway; otherwise check the
gateway user name (`user@domain` for a domain account) and its saved
password. A gateway certificate prompt is handled like a server certificate.

### FreeRDP missing (macOS and Linux)

The application links FreeRDP 3 from the system and does not start without
it:

- **macOS:** the app closes at once. Started from Terminal (command in
  [Logs](#logs)), it reports `Library not loaded` for a FreeRDP library
  (`libfreerdp…` or `libwinpr…`). Run
  `brew install freerdp`; after `brew upgrade`, reopen the app.
- **Linux:** started from a terminal, it reports
  `error while loading shared libraries: libfreerdp…`. Install the
  packages from [section 1](#linux); `ldd` lists what is missing.
- **Windows:** the DLLs are in the archive. Keep them next to the
  executable.

**About** shows the FreeRDP version in use; "FreeRDP: not included" means a
build without RDP support.

### Keychain locked or unavailable

- "access to the system credential store was denied": the keychain is
  locked or you declined its prompt. Unlock it (macOS: allow the
  application in the Keychain prompt) and connect again; leaving the
  password field empty reads the keychain again.
- "the system credential store is unavailable": on Linux, no Secret
  Service is running. Start GNOME Keyring or KeePassXC (with Secret Service
  integration) in your session. Meanwhile, passwords are asked at each
  connection.

### Other messages

| Message | Meaning |
|---|---|
| Host name could not be resolved | DNS: check the host name and your network or VPN. |
| Connection refused / Connection timed out | Wrong port, firewall, or the service is not running. |
| Resource limit reached | The session limit (`max_sessions`) or a size limit was reached. |
| Not supported | The feature is not available in this build (for example RDP without FreeRDP). |
| Internal error | A bug: see `panic.log` and the log, then report it. |

An RDP session that is still stopping must release its native thread
before it can reconnect: retry once it has stopped. A closing session keeps
its slot in the session limit until then.

### Back up before upgrading

Schema migrations are one-way: when a new version upgrades the profile
database (for example 1.10.0 moves it to schema 5), older versions refuse
to open it. To be able to go back:

1. Quit the application (all windows).
2. Copy `profiles.sqlite3`, and the `profiles.sqlite3-wal` and
   `profiles.sqlite3-shm` files if they exist, from the data folder to a
   safe place. Copy `ui-prefs.json` and `config.toml` too if you changed
   them.
3. Upgrade.

To go back, quit, put the copied files back in place of the new ones, and
run the older version. Saved passwords stay in the keychain and are not
affected. An encrypted export ([section 8](#8-import-and-export)) is a
second, portable backup.

## 15. Reporting a bug or a vulnerability

- **Bug:** open an issue on the
  [GitHub repository](https://github.com/pearl-solutions/pearl-solutions-rdp-client/issues).
  Include **About** → **Copy details**, the operating system, the protocol,
  the steps to reproduce, and the relevant log lines. Replace host names,
  addresses, user names and fingerprints with placeholders, and never
  include passwords or keys. See [`CONTRIBUTING.md`](../CONTRIBUTING.md).
- **Vulnerability:** do not open a public issue. Report it privately as
  described in [`SECURITY.md`](../SECURITY.md) (GitHub private
  vulnerability reporting).
