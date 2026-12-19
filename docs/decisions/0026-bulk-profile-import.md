# 0026 — Preview external RDP and CSV profiles

- Status: accepted
- Related: [0017](0017-rdp-sharing-on-by-default.md), [0022](0022-ftp-ftps-engine.md), [0023](0023-encrypted-connection-archive.md)

## Decision

Bulk import is separate from restoring an encrypted archive. Selecting files
starts a read-only preview. The user can cancel or confirm the new profiles.
Confirmation consumes the reviewed snapshot. It never reopens a source file,
accesses the credential store, opens a session or executes a command.

One selection accepts up to 128 regular files, 2 MiB of input in total and
5,000 records. Each decoded line is limited to 4,096 UTF-8 bytes. File I/O
and parsing run on a blocking worker. Errors identify the file by position
and CSV records by line number. They never quote source data.

- RDP files accept UTF-8 or UTF-16 with a byte order mark, up to 512 lines.
  The file stem supplies the name. The supported settings are
  `full address:s:`, `server port:i:`, `username:s:`, `domain:s:`,
  `desktopwidth:i:` and `desktopheight:i:`. An inline port is allowed.
  IPv6 with a port requires brackets. Duplicate supported settings,
  conflicting ports and saved password fields are rejected. Other settings,
  including gateway, RemoteApp, shell and sharing options, have no effect.
  This imports a direct desktop profile.
- CSV accepts UTF-8, a header, comma separators, quoted fields and doubled
  quotes. Each record occupies one physical line. A small reader enforces
  this restricted dialect and the six-column limit. The only required
  column is `host`. Optional columns are `name`, `port`, `username`, `domain`
  and `protocol`. Unknown and duplicate headers reject the file. The
  protocol defaults to RDP. SSH and FTPS are supported, and FTP selects
  explicit TLS. Only RDP accepts a domain. A malformed record boundary
  stops that file to avoid interpreting a multiline field as a new host.
- The same option sanitization and domain validation as archive imports
  apply. All four optional RDP features, including graphics, start disabled
  for these external formats.

## Consequences

The first valid record for a protocol, normalized host, port and account
wins. RDP account comparison includes the domain and ignores case. SSH and
FTPS preserve account case. DNS comparison ignores case and a trailing dot.
IP literals use their canonical form. No network lookup occurs.

Profiles already present in the catalog or repeated within a selection are
shown as duplicates. Confirmation checks the catalog again under the storage
lock. Newly conflicting records are skipped. The remaining records receive
fresh identifiers and are inserted in one SQLite transaction. No existing
profile is overwritten. No schema change is needed for this import.
