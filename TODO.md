# TODO

## Candidate connection types

Ideas for new connection types. Items ticked below are implemented. Each one
needs a product decision from the owner and an ADR in `docs/decisions/`
before work starts (see `AGENTS.md`). `PLAN.md` keeps VNC and Telnet out of
the initial scope (FTP was added by ADR 0022) and lists the RDP/SSH
extensions under phase 6.

Effort figures are rough estimates, not measurements. Licences and
maintenance status of the libraries named here have not been checked yet.

### Recommended first

- [x] **RD Gateway** — reach VMs behind an HTTPS gateway, common in
      companies. Effort: low. FreeRDP already supports it; needs profile
      fields and gateway secrets in the credential store. Done in
      ADR 0024 (not yet verified against a real gateway).
- [x] **SSH agent** (Pageant / OpenSSH agent on Windows, `ssh-agent`
      elsewhere) — use keys without handing them to the application.
      Effort: low to medium. `russh` ships an agent client. Done in
      ADR 0020.
- [x] **Local terminal** (PowerShell, WSL, bash) — a shell in a tab, like
      Windows Terminal. Effort: low. Reuses the terminal engine. Done in
      ADR 0025.

### RDP and SSH extensions (PLAN.md phase 6)

- [ ] **Jump host / ProxyJump** — reach an internal server through a
      bastion. Effort: medium. SSH over SSH; the host key of every hop must
      be verified.
- [ ] **SSH tunnels** — local forwarding (`-L`) first, dynamic (`-D`) after
      the security audit PLAN.md asks for. Effort: medium. Tunnels must stay
      off unless the user opens them explicitly.

### New protocols

- [ ] **Serial port** — network gear, embedded boards. Effort: low to
      medium. Same terminal engine plus a small serial dependency.
- [ ] **VNC** — Linux and macOS desktops, Proxmox, Raspberry Pi. Effort:
      medium to high. New graphical engine; check the licence first
      (libvncclient is GPL).
- [ ] **Telnet** — legacy network equipment. Effort: low. Traffic is not
      encrypted: only behind a clear warning.
- [ ] **SPICE** (Proxmox, QEMU consoles) — VM consoles without RDP. Effort:
      high. C library to integrate behind an FFI crate.
- [ ] **FTP/FTPS, S3** — file transfer. Effort: medium. Outside the core
      product; SFTP already covers the main need.
  - [x] FTP/FTPS (ADR 0022, in the file explorer of ADR 0021).
  - [ ] S3.

## Other improvements

Found by a review of the code and docs at version 1.1.0; each gap was
checked against the current code. Items marked *(decision)* need a product
or cost decision from the owner first.

### Security

- [x] **Zeroize the RDP password copy** passed to FreeRDP. Effort: low.
      `rdp-ffi/src/client.rs` `set_str` copies it (and the gateway password)
      into a plain `CString` that is freed without being wiped, against the
      promise in `docs/SECURITY.md`.
- [ ] **Sign `SHA256SUMS.txt`** (for example minisign) and check the
      signature in the updater before extracting. Effort: medium.
      *(decision: the owner creates the key and the GitHub secret)*. Today a
      compromised GitHub account can push an update to every client
      (ADR 0018, "Authenticity").
- [ ] **Harden the release pipeline**: pin actions to commit SHAs, pin the
      Homebrew FreeRDP version, add build provenance and an SBOM per release
      (PLAN.md §8.7, §12.5). Effort: low.
- [ ] **Fuzz the parsers of remote data** (clipboard file list, cursor
      bitmaps, updater sums and archives) with `cargo-fuzz`, and add
      workspace lints for unsafe code (`clippy::undocumented_unsafe_blocks`).
      Effort: medium.
- [ ] **Code-sign** the Windows binaries and sign and notarize the macOS
      bundle. Effort: high. *(decision: certificate and Apple account cost)*
- [ ] **Revisit ADR 0003**: run FreeRDP in a separate process, so a hostile
      server cannot crash every session or read secrets. The ADR still says
      "to be revisited before release". Effort: high. *(decision)*

### User experience

- [x] **Native file picker** for profile import/export and SFTP upload
      instead of typing a path (GPUI has system open/save dialogs).
      Effort: low.
- [x] **Recent connections / sort by last used**: `last_connected_at` is
      already stored on every connect but never shown. Effort: low.
- [x] **Keyboard launcher**: a shortcut to focus the search, arrows to pick,
      Enter to connect. Effort: low.
- [x] **Terminal font size** (Ctrl+= / Ctrl+- / Ctrl+0) and font family
      setting; the size is fixed at 14 px today. Mind the keys sent to the
      remote side. Effort: low.
- [x] **Bulk import of RDP and CSV profiles** with validation, preview and
      duplicate detection (ADR 0026).
- [ ] **Import `~/.ssh/config`** and open a `.rdp` passed on the command
      line. Effort: medium.
- [x] **Interface languages**: English, French, Spanish and German from
      gettext-style catalogues (`crates/ui/locales/*.po`); the system
      language by default, overridden in About > Language. Messages built by
      lower layers (error details) are still English.

### Reliability and performance

- [x] **Log panics** to the log file with a panic hook. The session
      failure points to the log rather than quoting the message, which may
      hold internal details. Effort: low.
- [ ] **Coalesce SSH `TitleChanged` and `Bell` events** like `OutputReady`,
      so a server spamming them cannot fill the shared UI queue. Effort: low.
- [x] **Track RDP native threads after the stop timeout** and block
      reconnection until the thread has joined (ADR 0003).
- [x] **Benchmarks and a multi-session soak test** (PLAN.md §7.3, §13.4).
      Frame-only and FreeRDP shadow workloads for 4/8/16/32 sessions
      are documented in `docs/BUILDING.md`.
- [ ] **Exportable diagnostic report** with preview and confirmation, and a
      size cap on log files (PLAN.md §8.6). Effort: medium.

### Packaging and CI

- [ ] **Windows and macOS jobs in CI** (clippy and tests) on pull requests
      and `main`; today these platforms are only built when a tag is
      pushed. Effort: medium.
- [ ] **Pin build inputs**: an exact Rust version in `rust-toolchain.toml`
      and the FreeRDP version on macOS and Linux. Effort: low.
- [x] **Release notes from Conventional Commits**: `scripts/release-notes.sh`
      writes the draft's notes, and the update card shows them. A
      `CHANGELOG.md` file is out of scope (the GitHub releases are the
      changelog). Effort: low.
- [ ] **Installable packages**: per-user Windows installer with a winget
      manifest, a `.deb` that depends on FreeRDP, FreeRDP bundled in the
      macOS app. Effort: high. *(decision)*
- [x] **ARM64 builds** (Windows on ARM, Linux aarch64): the `Package`
      workflow builds `windows-aarch64` and `linux-aarch64` archives on
      native ARM runners and the updater picks the running architecture.
      The ARM jobs have not run on GitHub yet (docs/BUILDING.md).

### Code quality and docs

- [ ] **Test `TextInput`** (password field: UTF-8/UTF-16 offsets, masking,
      length limit) and filter control characters on the IME path too.
      Effort: low.
- [x] **Update PLAN.md and stale ADRs**.
- [x] **Split the largest files**: `ui/src/root.rs` (~2,300 lines),
      `ui/src/tests.rs`, `rdp-ffi/src/lib.rs` (~2,000 lines). Effort: medium.
- [x] **User guide and troubleshooting** in `docs/USER_GUIDE.md`.
- [x] **`CONTRIBUTING.md` and a vulnerability reporting channel**
      (`SECURITY.md` at the root or in `.github/`). Effort: low.
      *(decision: contact address)*

## Improvements to existing features

Found by a review of the code at version 1.5.0; each gap was checked against
the current code.

### Terminal (SSH and local)

- [x] **Right-click menu, double-click selects a word, triple-click a line**.
- [x] **Search in the scrollback** (Ctrl+Shift+F, Cmd+F on macOS), plain
      text, case insensitive, highlighted, wrapping around.
- [x] **Cmd+C / Cmd+V on macOS** and shortcut labels per platform.
- [x] **Paste size**: validate encoded SSH and local terminal input and
      show a notice when a paste is refused.
- [x] **Safe paste**: confirm a multi-line paste.
- [x] **Clickable links** (Ctrl+click, Cmd+click on macOS, http/https only,
      OSC 8). A link wrapped over two lines is not detected yet.

### Tabs and sessions

- [x] **Session dashboard** across all windows with an attention filter.
- [x] **In-app alerts for remote connection loss** with manual retry.
- [x] **Bell marks** on background terminal tabs and sidebar rows.
- [ ] **Activity marks** for other background output. Effort: low.
- [x] **Saved workspace order and capacity**: keep new and existing
      sessions in order and ask before opening a subset (ADR 0014).
- [x] **Open a second session to the same connection**: **Duplicate** in
      the session menu, **Open another session** in the connection menu.
- [x] **Tab shortcuts**: middle-click closes, no confirmation for a session
      already ended, close (Cmd+W / Ctrl+Shift+W, not Ctrl+W), go to tab
      (Cmd+1..9 / Ctrl+Alt+1..9), reconnect (Cmd+R / Ctrl+Shift+R). The
      close dialog says "local terminal" for a local terminal.
- [x] **Local terminal**: pick the shell from the ▾ next to the + button
      (or right click), and restart or close the tab cleanly after `exit`.
- [x] **True full screen for RDP**: hide tabs and sidebar, show a bar on
      hover.

### Files

- [x] **Transfer queue**: scroll to and cancel any of the 1,000 pending
      transfers in an explorer session.
- [ ] **File explorer conflicts** (replace / rename / skip), rename and
      delete on the local pane, keyboard shortcuts and a context menu; an
      upload to an existing name fails today. Effort: medium.
- [ ] **SFTP side panel on the explorer's transfer queue** (folders,
      progress, cancel) and readable sizes in the progress notice. Effort:
      medium.

### Organisation

- [x] **Group connection** with a server picker, session reuse and capacity check.
- [x] **Pinned favorites, colors, visible tags and local notes** (ADR 0027).
- [x] **Bulk edit** of groups, tags, favorites, colors and RDP resolution.
- [ ] **Search on several words** and pick the group from a list in the
      single-profile editor. Effort: low.

## Features seen in competitors

From a survey of Termius, MobaXterm, Tabby, Xshell, WindTerm, Royal TS,
Devolutions RDM, mRemoteNG, Remmina, Windows App and Jump Desktop
(December 2026). Not yet listed above.

- [ ] **Snippets**: saved commands, run on one or several hosts. Effort: low.
- [ ] **Broadcast input** to several terminals at once. Effort: medium.
- [ ] **Split panes** inside a tab. Effort: medium.
- [ ] **Shared credentials**: one saved identity reused by many
      connections, inherited from the group. Effort: low.
- [ ] **Import from other managers**: PuTTY sessions, mRemoteNG, RDCMan,
      Royal, MobaXterm (extends the `~/.ssh/config` / `.rdp` item). Effort:
      medium.
- [ ] **Session logging** of terminal output to a file, off by default and
      per profile. Effort: low.
- [ ] **Highlight rules** in terminal output (errors, IPs, keywords).
      Effort: low.
- [ ] **Command palette** (all actions and connections from one shortcut).
      Effort: low.
- [ ] **App lock** with the OS (Windows Hello, Touch ID) or a master
      password. Effort: medium.
- [ ] **RDP multi-monitor** (span or pick monitors). Effort: medium.
- [ ] **Connection templates**. Effort: low.
- [ ] **Web connections** in a tab (router, iDRAC/iLO, Proxmox admin
      pages). Effort: high.
- [ ] **Hypervisor and cloud inventory** (Proxmox, Hyper-V, AWS, Azure)
      listed as dynamic folders. Effort: high. *(decision)*
- [ ] **Encrypted sync** of connections across devices, then **team
      vaults** with shared connections and roles. Effort: high.
      *(decision: needs a hosted service; see the premium discussion)*

