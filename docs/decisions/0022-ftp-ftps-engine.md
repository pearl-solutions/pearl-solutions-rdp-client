# 0022 — FTP and FTPS engine

- Date: 2026-12-15
- Status: accepted (product decision of the project owner: FTPS by default,
  plain FTP only behind a clear warning). Amends `PLAN.md`, which kept FTP
  out of the initial scope.

## Context
Some servers (shared hosting, NAS, legacy equipment) offer FTP or FTPS but no
SFTP. The file explorer (ADR 0021) gives FTP a natural home. FTP has no
terminal, sends commands as text lines, and plain FTP sends the password and
the files unencrypted.

## Options
1. `suppaftp` 13 (MIT OR Apache-2.0), async over Tokio, rustls 0.23 through
   tokio-rustls 0.26: the TLS stack already in the dependency tree.
2. `async_ftp` 6: dormant since 2021, an old rustls 0.20.
3. libcurl: a native library and a licence outside `deny.toml`.

## Decision
Option 1, in a new `ftp-engine` crate.

- **Profile.** `Protocol::Ftp` (storage id `ftp`, default port 21) and
  `FtpOptions`: `security` (`ExplicitTls`, the default, or `Plain`), the
  connect timeout and the remote start folder (optional, absolute, at most
  4,096 bytes, no control character). Host, port and user name are the
  profile's common fields; the user name is required (type `anonymous`
  explicitly for anonymous servers). The password is stored like other
  passwords (`profile:<id>:password`); a password containing CR or LF is
  refused, as are user names and paths containing them.
- **Plain FTP.** Only when the profile says `Plain`. The editor shows a
  warning that the password and the files travel unencrypted, and the
  explorer shows "Not encrypted" for these sessions. An `ExplicitTls`
  profile never falls back to plain FTP: if the server refuses `AUTH TLS`,
  the connection fails. Imported profiles always come in as `ExplicitTls`.
  Implicit TLS (port 990) is not offered.
- **TLS.** rustls with the aws-lc-rs provider passed explicitly
  (`ClientConfig::builder_with_provider`: two providers are compiled in,
  so the process default is ambiguous) and the operating system's verifier
  (`rustls-platform-verifier`), like the updater. TLS 1.2 and 1.3 only.
  Data connections use `PROT P` and reuse the control connection's
  configuration, so TLS sessions resume (required by servers such as
  vsftpd).
- **Certificate trust**, the same flow as RDP. If the operating system
  rejects the certificate (unknown issuer, expired, name mismatch...), the
  handshake is allowed to finish but **no user data is sent** until the user
  decides: only `AUTH TLS`, then `PBSZ 0` and `PROT P` (sent by `suppaftp`
  as part of switching to TLS) and, on rejection, `QUIT` go out before the
  decision; the user name and password are sent only after it. The engine
  asks the trust service with the certificate's common name, subject,
  issuer, problem and SHA-256 fingerprint of the leaf. "Accept once" or
  "Accept and remember" (stored in known hosts as protocol `ftp`, key type
  `x509`) let the login go on; data connections and the transfer connection
  then accept only that exact certificate. Handshake signatures are always
  checked, so the server proves it holds the certificate's key. Reject
  closes the connection and fails the session with `Certificate`; a
  certificate that differs from the remembered one fails it with
  `HostKeyChanged`, like a changed SSH host key.
- **Passive mode only.** Extended passive (`EPSV`, which reuses the control
  connection's address). Each control connection sends `EPSV` once after
  login; when the server answers 500, 501, 502 or 504, that connection uses
  `PASV` (a refused data command never changes the mode). The address the
  server announces in the `PASV` reply is ignored and replaced by the
  control connection's address (protection against FTP bounce). Active mode
  is not offered: it would open a local listener.
- **Listings.** `MLSD` when the server announces `MLST`, otherwise `LIST`
  parsed as Unix or DOS format. Listings are read line by line and stopped
  at 10,000 entries and 1 MiB; every name goes through the shared name rules
  (ADR 0021). Transfers are binary (`TYPE I`). A TLS data connection
  closed without `close_notify` ends the data; the completion reply (226 or
  250) on the control connection decides whether it is whole, and a failed
  listing fails only that listing, not the session.
- **Uploads never overwrite, with a limit.** FTP has no exclusive create.
  Before `STOR` (and before `RNTO` or `MKD`) the engine checks that the
  name is free: `MLST` when the server announces it, otherwise the folder
  listing and probes of the exact path (`SIZE`, `MDTM`, `CWD`), because
  `LIST` often hides dot-files. When the server cannot confirm the name is
  free, the operation is refused. A file created by someone else between
  that check and `STOR` can still be overwritten. A failed or cancelled
  upload removes the partial file it created, in a task of its own that
  still runs when the transfer queue gives up on the upload.
- **Time limits.** Each browsing operation (commands and listing) has 60 s
  (`OP_TIMEOUT`); a transfer stops when no data moves for 60 s
  (`IDLE_TIMEOUT`). A timeout leaves the connection unusable, so it is
  dropped. The idle browsing connection sends `NOOP` every 30 s.
- **Start folder.** When the profile's start folder does not exist (or
  cannot be entered), the explorer opens the folder the server gives after
  login (`PWD`).
- **Connections.** One control connection for browsing and a second one,
  opened on the first transfer, for the transfer queue (FTP allows one data
  transfer per control connection). Both log in with the same credentials,
  which the engine keeps in memory (zeroized) for the life of the session.
  A cancelled transfer closes the transfer connection; the next transfer
  opens a new one. Losing the browsing connection (or a failed keepalive)
  ends the session (`Disconnected`); a failure of the transfer connection
  only fails that transfer.
- **Logs.** `suppaftp` logs commands, paths and server replies at debug
  level through the `log` crate; the application limits it to errors.

## Consequences
- **Storage schema 3.** The profile and known-host tables restrict the
  protocol to `ssh` and `rdp` with a `CHECK` constraint that SQLite cannot
  alter, so migration 3 rebuilds both tables (foreign keys off during the
  copy, checked afterwards, tags and workspace entries kept). A database
  upgraded to schema 3 is refused by versions before this one (they report a
  newer schema); downgrading needs a backup of the database.
- New dependencies: `suppaftp`, `rustls-platform-verifier` (already in the
  tree through the updater), `x509-cert` to show certificate names; `rcgen`
  for tests only.

## Risks
- FTP servers differ a lot; `LIST` lines that are neither Unix nor DOS
  format are skipped.
- Automated tests use an in-process test server only; real vsftpd, ProFTPD
  and FileZilla Server (TLS session reuse, `MLSD`) are to be checked by hand.
