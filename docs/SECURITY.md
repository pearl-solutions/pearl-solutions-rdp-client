# Security

## Threat model (summary)

Protected against: theft of the profile database or configuration, secrets in
logs or exports, spoofed SSH servers and changed host keys, untrusted RDP
and FTPS certificates, malicious terminal output, hostile SFTP and FTP file
names and listings, accidental device redirection, agent forwarding or
tunnels. Not protected against a compromised local
machine or a malicious local administrator.

## Properties

### Secrets

- Passwords and passphrases are stored only in the OS credential store
  (`credentials` crate, `keyring` 3 with the Secret Service, Keychain and
  Credential Manager backends). Entries are named `profile:<uuid>:<kind>` under
  the service `pearl-solutions-remote-client`; no host or user name is used.
  Secrets saved under the former service `remote-manager` are moved there
  on first read and removed from the former service (ADR 0016). On macOS
  that removal can need its own Keychain confirmation; if it is denied, the
  former item stays until the password is forgotten or the profile
  deleted.
- SQLite only stores a `has_saved_secret` flag. Saved secrets leave the
  credential store only in an encrypted archive, when the user ticks
  **Include the saved passwords** (ADR 0023): Argon2id (64 MiB, 3 passes)
  derives the key from the archive password, AES-256-GCM encrypts the
  content and authenticates the header. Imports bound the key costs and
  sizes, and reject unknown fields (e.g. a `password` smuggled into a JSON
  export of an earlier version).
- `SecretString` zeroizes on drop and never prints its content. The copy
  of a string setting handed to FreeRDP (passwords included) is wiped once
  FreeRDP has copied it; FreeRDP's own copy lives in its settings. Secrets typed
  for a session are kept in memory for that session only (for explicit
  reconnects); a secret typed again after a refusal replaces the previous
  one, wins over the saved one, and is saved only once the server accepted
  it, and only if the connection still has the same server, user name,
  domain and key file.
- A session never sends a refused password or passphrase again: reconnecting
  asks for it first, and nothing is sent until the user submits the dialog
  (an account can be locked after a few failures, ADR 0008). A refused SSH
  key offers an ordinary reconnection, since no passphrase can change it.
  When the saved password could not be read and nothing was sent (locked
  keychain), an empty field reads the keychain again, unless the server or
  the account of the connection was edited meanwhile.
- Limit: for RDP without NLA (security set to TLS, or a server that does not
  offer NLA), the remote logon screen checks the password after the
  connection and the application does not see the result. "Accepted" then
  only means "connected": a wrong password can be saved, and an ordinary
  reconnection sends it again.
- Text fields marked as secret are masked and cannot be copied.
- Errors from the credential store are mapped to categories without their
  source (`keyring::Error::BadEncoding` carries raw bytes).

### Catalog and group operations

- Local notes are plain text in SQLite. They are excluded from exports,
  duplicates and diagnostics. Do not enter credentials there (ADR 0027).
- Remove credentials before using **RDP / CSV**. This import accepts a
  fixed set of fields, rejects unsupported CSV headers and saved RDP
  password fields, and never opens sessions. Imported desktop profiles
  use a direct connection and start with sharing and graphics disabled.
  Review the destination before connecting (ADR 0026).
- Group launch excludes local terminals, even when the group also contains
  shell commands. Each new session follows the ordinary credential and
  trust flow. A connection loss alert requires a click to retry.
- Bulk edits cannot set credentials, trust decisions or device redirection.

### SSH

- Every host key goes through the trust service: known and matching → accepted;
  unknown → explicit decision (reject, accept once, accept and remember);
  changed → blocked, with a separate, explicitly worded "replace" action.
  Unanswered prompts are rejected after `prompt_timeout_secs`.
- Algorithms: russh's safe defaults (Curve25519/ML-KEM, ChaCha20-Poly1305,
  AES-GCM/CTR, SHA-2 MACs) without the SHA-1 `ssh-rsa` host key signature. No
  silent downgrade.
- Only a PTY and a login shell are requested; no command runs automatically.
  No agent forwarding, X11 forwarding or tunnels.
- Private key files readable by other users (Unix mode & 077) or larger than
  64 KiB are refused.
- SSH agent authentication (ADR 0020): the local agent (`SSH_AUTH_SOCK`;
  on Windows also the OpenSSH agent pipe, then Pageant) is used for
  signing the authentication only; keys never pass through the application
  and the agent connection is closed right after authentication. At most 5
  of its identities are offered, so a large agent cannot exhaust the
  server's attempts. The agent is never forwarded: forwarding is never
  requested and agent-forward channels opened by the server are rejected.
  Agent comments, key paths and socket paths are never logged.

### Terminal

- OSC 52 clipboard access is disabled; colour and size queries are not
  answered. Titles are sanitized and bounded; automatic responses are bounded.
- Bracketed paste strips escape characters from pasted text.
- Terminal content is never logged.

### Local terminal (ADR 0025)

- Runs only the program the user chose (default shell, detected shell, WSL
  distribution or custom command), with the user's own rights. No secret is
  stored for it.
- Imports skip local terminals that run a program (custom command or
  detected shell) and say so in the report; only "Default shell" and WSL
  ones are imported.
- Programs, arguments and terminal content are never logged. A program
  that cannot start fails the session without naming it.
- Explicit close ends the program (Unix: `SIGHUP` to its process group,
  `SIGKILL` after 1 s; Windows: the ConPTY is closed). Input waiting for
  the program is capped at 1 MiB.

### RDP

- Legacy RDP security is disabled; NLA and/or TLS only.
- FreeRDP validates certificates against the system trust store. Certificates
  it cannot validate are submitted to the trust service (same decisions as
  SSH). FreeRDP's own certificate store is redirected to a private directory
  and never written (accepted certificates are returned as "temporary").
- `IgnoreCertificate` and `AutoAcceptCertificate` are forced off.
- Drive, home-drive, printer, smart-card, serial/parallel port, WebAuthn and
  microphone redirection are always disabled, whatever the profile says.
  Display Control (dynamic resolution, ADR 0011) is always enabled; it
  sends the requested desktop size and nothing else.
- An RD Gateway is used only when the profile has one (ADR 0024). Its
  certificate is verified like the server's and remembered under the
  gateway host and port. Its own password, when it does not share the
  session's credentials, lives only in the OS credential store.
- Per profile, ticked by default for new profiles (ADR 0012, ADR 0013,
  ADR 0017): the graphics pipeline, playback of remote audio, a text
  clipboard in both directions, and file copy-paste through the clipboard
  (requires the text clipboard). Untick them in the profile editor for
  servers that should not see the local clipboard. Profiles stored before
  these options existed keep them off. Imported profiles never enable
  audio, clipboard or files; the user must enable them again.
- Audio playback makes FreeRDP load the device redirection channel (`rdpdr`;
  it is also loaded for the heartbeat/auto-detect PDUs even without audio).
  No device is ever announced: after FreeRDP loaded its channels the client
  re-checks the settings and refuses to connect if any device, forbidden
  redirection, clipboard file transfer not requested by the profile, or
  other channel not requested by the profile is enabled.
- Clipboard: only `CF_UNICODETEXT`, plus `FileGroupDescriptorW` and file
  contents when file copy-paste is on; images and other formats are never
  announced or requested. Text is limited to 1 MiB (UTF-8; remote
  payloads above 2 MiB are ignored), stops at the first NUL and is never
  logged (only sizes are). Remote text reaches the local clipboard only while
  the session's view is focused in the active window; local text is offered
  to the server only when the user returns to that view, and the local
  clipboard is never read for sessions without clipboard sharing. A server
  with clipboard sharing enabled can read text copied locally once offered.
- File copy-paste (ADR 0013): the server can read only the local files the
  user offered (dropped on the session, or copied in the file manager and
  read when the user returns to the session), by index into that offer,
  while it is the current clipboard content. Folders are expanded with a
  depth and count limit; symbolic links inside folders are skipped. Files
  announced by the server are untrusted: every name is validated as a
  portable relative file name (no `..`, absolute or drive paths, stream
  markers, device names, control characters, duplicates), and one invalid
  entry refuses the whole list. Nothing is written until the user clicks
  "Save to Downloads"; items get free names (never overwriting), data
  beyond the requested range or announced size is refused, and partial
  files are removed. File names and paths are never logged.
- FreeRDP processes the virtual channels whose callbacks reach this
  application (graphics, Display Control, clipboard) on the session's engine
  thread (`SynchronousDynamicChannels`, `THREADING_FLAGS_DISABLE_THREADS`);
  see ADR 0012 for the threading analysis.
- FreeRDP's console logging is disabled because it prints host names, ports and
  user names; failures are reported through typed errors.
- The FreeRDP client runs on its own thread; memory corruption inside FreeRDP
  would still terminate the process (process isolation is a documented
  follow-up, see ADR 0003).

### FTPS and FTP (ADR 0022)

- New FTP profiles use FTPS (explicit TLS, `AUTH TLS`); imported profiles
  always come in as FTPS. A FTPS profile never falls back to plain FTP: if
  the server refuses TLS, the connection fails. Implicit TLS is not
  offered. TLS 1.2 and 1.3 only, rustls with the operating system's
  certificate verifier; data connections are protected (`PROT P`).
- Certificates the operating system cannot validate are submitted to the
  trust service (same decisions as SSH and RDP: reject, accept once, accept
  and remember; stored in known hosts as protocol `ftp`). Before the
  decision only `AUTH TLS`, `PBSZ 0` and `PROT P` (and `QUIT` on rejection)
  are sent; the user name and password are sent only after the certificate
  is trusted. A rejected certificate fails the session with `Certificate`;
  a certificate different from the remembered one is blocked like a changed
  SSH host key (`HostKeyChanged`). Data and transfer connections accept
  only the exact certificate that was trusted.
- **Plain FTP** is used only when the profile says so. The user name, the
  password, the listings and the files then travel unencrypted and can be
  read or changed on the network. The profile editor warns about it and the
  explorer shows "Not encrypted" for these sessions.
- User names, passwords and paths containing CR or LF are refused (no
  command injection on the control connection).
- Passive mode only: `EPSV`, or `PASV` whose announced address is ignored
  and replaced by the control connection's address (no FTP bounce to
  another host). Active mode is never used, so no local listener is opened.
- Listings (`MLSD` or `LIST`) are read line by line and stopped at 10,000
  entries and 1 MiB; names go through the same rules as SFTP. Browsing
  operations time out after 60 s, transfers after 60 s without data.
- FTP has no exclusive create: an upload checks that the name is free
  (`MLST`, or the listing plus `SIZE`/`MDTM`/`CWD` probes of the exact path,
  refusing when unsure) before `STOR`, so an existing file is never
  overwritten, but a file created by someone else between the check and
  the upload can be.

### SFTP

- Remote names containing `/`, `\`, `:`, control characters, `.` or `..` are
  hidden and refused. Downloads never overwrite local files (numbered names,
  `.part` + atomic rename). Uploads check that the remote name is free, send
  the data to a new `.pearl-upload-….part` file (`CREATE|EXCLUDE`), check the
  name again and rename: they never overwrite, and a lost connection leaves
  no truncated file under the real name. The first upload into a folder
  tries this with an empty file: a server that refuses the temporary name,
  or to rename or delete it, gets the files directly under their real name
  (`CREATE|EXCLUDE`). On a server whose rename replaces its target, a file
  that someone else creates between the last check and the rename is lost.
  Dropped files are uploaded in batches of at most 100; folders are skipped.
- File management stays inside the current directory: new names are trimmed
  and validated (no `/`, `\`, `:`, control characters including NUL, `.`,
  `..`, at most 255 bytes) and paths are built from validated components.
  Creating a folder or renaming never replaces an existing entry. Deleting
  requires an inline confirmation; only files and empty folders can be
  deleted (no recursive delete), and symbolic links are removed, not followed.
- Listings are capped at 10,000 entries. Limit: the cap applies after
  `russh-sftp` has read the whole directory, so a huge remote folder still
  costs memory before it is cut.

### File explorer transfers (ADR 0021)

- Files sessions (SFTP or FTP) have their own connection and their own
  transfer queue, bounded to 1,000 pending transfers; closing or
  disconnecting the session cancels its transfers.
- Folder transfers are recursive with limits: depth 32 and 10,000 entries
  per transfer. Symbolic links are never followed (they are skipped and
  reported), and every remote and local name goes through the shared name
  rules; unsafe names are skipped and reported.
- Nothing is overwritten. A download claims a free local name atomically
  (`name`, `name (1)`...) before data arrives, writes into a hidden
  `.pearl-download-N.part` file and renames it over the claimed name when
  complete; a failed or cancelled download removes both. An upload to a
  name that exists fails for that file.
- Delete removes files and empty folders only, after a confirmation that
  says how many items it removes (changing the selection cancels it);
  there is no recursive delete. Local files
  are never renamed or deleted by the explorer.

### Logs

- Structured `tracing` logs in the data directory (daily rotation, bounded
  number of files). Logs carry session identifiers, protocol and failure
  categories, never host names, user names, secrets, file names, paths or
  terminal content.
- Third-party crates that log sensitive data at debug level are capped
  whatever the configured level: `suppaftp` (FTP commands, paths, server
  replies) to errors only, russh's agent client (`russh::keys::agent`,
  agent frames and key comments) to `info`.

### Updates (ADR 0018)

- At startup the application asks the GitHub API for the latest release of
  its own repository, once. The request carries only the User-Agent
  `pearl-solutions-remote-client/<version>`; no profile, host or user data
  is sent. Turn it off with `[updates] check_at_startup = false`.
- Only HTTPS, with system certificate verification, to `github.com`,
  `api.github.com` and `*.githubusercontent.com` (also for redirects).
  Answers are size-limited (API 1 MiB, checksums 64 KiB, archive 512 MiB);
  drafts, pre-releases and non-semver tags are ignored.
- Nothing is downloaded or installed without a click. The archive is checked
  against the release's `SHA256SUMS.txt` before it is unpacked; entries
  that escape the folder, links and special files are refused, and the
  extracted size and entry count are capped.
- Limit: the checksum file comes from the same release, so it detects
  corruption, not a compromised GitHub account or release. Signed releases
  (minisign) are the planned next step.
- Development builds (run from `target/`) and unknown layouts never replace
  themselves; they only link to the release page.

### Local files

- Data, configuration and log directories are created with mode 700 on Unix.
- No local network listener is opened (FTP uses passive mode only).

## Reporting

Report vulnerabilities privately through GitHub's private vulnerability
reporting, as described in [`SECURITY.md`](../SECURITY.md) at the root of the
repository; do not open public issues with exploit details.
