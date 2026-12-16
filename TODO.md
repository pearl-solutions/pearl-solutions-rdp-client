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

- [ ] **Zeroize the RDP password copy** passed to FreeRDP. Effort: low.
      `rdp-ffi/src/lib.rs` `set_str` copies it into a plain `CString` that is
      freed without being wiped, against the promise in `docs/SECURITY.md`.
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

- [ ] **Native file picker** for profile import/export and SFTP upload
      instead of typing a path (GPUI has system open/save dialogs).
      Effort: low.
- [ ] **Recent connections / sort by last used**: `last_connected_at` is
      already stored on every connect but never shown. Effort: low.
- [ ] **Keyboard launcher**: a shortcut to focus the search, arrows to pick,
      Enter to connect. Effort: low.
- [x] **Terminal font size** (Ctrl+= / Ctrl+- / Ctrl+0) and font family
      setting; the size is fixed at 14 px today. Mind the keys sent to the
      remote side. Effort: low.
- [ ] **Import `~/.ssh/config` and `.rdp` files**, and open a `.rdp` passed
      on the command line, with a strict, size-limited parser and malformed
      input tests. Effort: medium.
- [ ] **French interface** with a string catalogue so other languages can
      follow. Effort: high. *(decision)*

### Reliability and performance

- [ ] **Log panics** to the log file with a panic hook, and put the message
      in the session failure. The Windows release has no console, so panics
      leave no trace today. Effort: low.
- [ ] **Coalesce SSH `TitleChanged` and `Bell` events** like `OutputReady`,
      so a server spamming them cannot fill the shared UI queue. Effort: low.
- [ ] **Track RDP native threads left after the stop timeout** and block a
      reconnect while they live; today the thread is detached and keeps its
      socket and memory. Effort: medium.
- [ ] **Benchmarks and a multi-session soak test** (PLAN.md §7.3, §13.4),
      starting with the RDP frame path. Effort: medium.
- [ ] **Exportable diagnostic report** with preview and confirmation, and a
      size cap on log files (PLAN.md §8.6). Effort: medium.

### Packaging and CI

- [ ] **Windows and macOS jobs in CI** (clippy and tests) on pull requests
      and `main`; today these platforms are only built when a tag is
      pushed. Effort: medium.
- [ ] **Pin build inputs**: an exact Rust version in `rust-toolchain.toml`
      and the FreeRDP version on macOS and Linux. Effort: low.
- [ ] **Release notes from Conventional Commits** (and a `CHANGELOG.md`):
      `--generate-notes` only lists merged pull requests, and most commits go
      straight to `main`. Effort: low.
- [ ] **Installable packages**: per-user Windows installer with a winget
      manifest, a `.deb` that depends on FreeRDP, FreeRDP bundled in the
      macOS app. Effort: high. *(decision)*
- [ ] **ARM64 builds** (Windows on ARM, Linux aarch64); the updater already
      handles `aarch64` but no archive exists. Effort: medium. *(decision)*

### Code quality and docs

- [ ] **Test `TextInput`** (password field: UTF-8/UTF-16 offsets, masking,
      length limit) and filter control characters on the IME path too.
      Effort: low.
- [ ] **Update PLAN.md and stale ADRs**: the status dates from before the
      three releases and does not mention ADR 0018 and 0019. Effort: low.
- [x] **Split the largest files**: `ui/src/root.rs` (~2,300 lines),
      `ui/src/tests.rs`, `rdp-ffi/src/lib.rs` (~2,000 lines). Effort: medium.
- [ ] **User guide and troubleshooting** separate from the README (logs
      location, certificate and host key prompts, how to report a bug).
      Effort: low.
- [x] **`CONTRIBUTING.md` and a vulnerability reporting channel**
      (`SECURITY.md` at the root or in `.github/`). Effort: low.
      *(decision: contact address)*
