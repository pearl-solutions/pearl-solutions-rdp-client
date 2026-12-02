# 0016 — Rename to Pearl Solutions Remote Client

- Date: 2026-12-02
- Status: accepted

## Context
The product was called "Remote Manager" (binary `remote-manager`, crates
`rm-*`). It is renamed "Pearl Solutions Remote Client"; the repository is
expected to be renamed too. Several old names are identifiers of user data:
renaming them blindly would lose profiles, trusted hosts and saved
passwords.

## Decision
New names:

| What | Before | After |
|---|---|---|
| Display name | Remote Manager | Pearl Solutions Remote Client ("Remote Client" next to "Pearl Solutions" in the sidebar) |
| Binary, Cargo package, Linux app id and desktop file, log prefix | `remote-manager` | `pearl-solutions-remote-client` |
| Library crates | `rm-*` | `pearl-*` (library names such as `rdp_ffi` unchanged) |
| Data and configuration directories | `ProjectDirs("com", "PearlSolutions", "RemoteManager")` | `ProjectDirs("com", "PearlSolutions", "RemoteClient")` |
| macOS bundle identifier and app | `com.PearlSolutions.RemoteManager`, `Remote Manager.app` | `com.PearlSolutions.RemoteClient`, `Pearl Solutions Remote Client.app` |
| Credential store service | `remote-manager` | `pearl-solutions-remote-client` |
| Profile export format | `remote-manager.profiles` | `pearl-solutions-remote-client.profiles` |
| Log filter variable | `REMOTE_MANAGER_LOG` | `PEARL_REMOTE_CLIENT_LOG` |
| Release archives and workflow artifacts | `remote-manager-<version>-…` | `pearl-solutions-remote-client-<version>-…` |

Names that describe the protocol (`rdp-engine`, `rdp-ffi`, RDP options)
are not product names and stay.

Migrations (nothing is ever deleted):

- **Directories**: at start-up, when the new data or configuration
  directory does not exist and the former one does, the former one is
  moved (`crates/app/src/legacy.rs`). If the move fails (for example a
  file is locked), the former directory is used in place and a warning is
  logged; if it fails because another instance started at the same time
  already moved it, the new directory is used. On macOS the configuration
  and data directories are the same and are adopted once. Paths are not
  logged.
- **Saved passwords**: `credentials::MigratingStore` reads the new service
  first, then the former one; a secret found only in the former service is
  copied to the new one and then removed from the former one (removed only
  after the copy succeeded). Writes go to the new service only (it is read
  first, so a stale former copy is never used); deletions apply to both,
  so a forgotten secret never comes back. Operations are serialized, so a
  migration waiting for a Keychain prompt cannot overwrite a newer secret
  or bring back a deleted one.
- **Exports**: imports accept both format identifiers; exports write the
  new one.
- **Log filter**: `REMOTE_MANAGER_LOG` is still read when
  `PEARL_REMOTE_CLIENT_LOG` is not set.

## Consequences
- Existing installations keep their profiles, trusted hosts, saved
  workspaces, preferences and passwords after the update. Logs written
  before the rename keep their old file names in the moved log directory.
- Linux users who installed the former desktop file keep it until they
  install the new one (`pearl-solutions-remote-client.desktop`); the new
  app id no longer matches the former file's `StartupWMClass`.
- On macOS, the new bundle identifier is a new application for the system.
  Migrating a password can show **two** Keychain prompts (reading the former
  item, then removing it: the `keyring` crate reads an item before deleting
  it) unless the user answers "Always Allow". If the removal is denied, the
  former item stays in the Keychain under `remote-manager`; the `keyring`
  crate does not report a refused removal, so it is not retried until the
  profile's password is forgotten or the profile deleted (which can prompt
  again). The migrated copy is used in every case.
- The former launchers (Linux `~/.local/bin/remote-manager` and
  `remote-manager.desktop`, macOS `Remote Manager.app`, Windows shortcuts to
  the former folder) are not removed by the new version. Started after the
  migration, the former binary finds no data and starts empty; what it
  saves is not migrated again. The release guide and the Linux archive
  README tell users to remove them.
- A build older than this change does not see data moved by a newer one
  (it would start empty); downgrades were never supported (ADR 0007).

## Risks
- The migrations are unit-tested (directory move, kept former directory
  on failure, secret move and failure paths) but were not run against a
  real Windows Credential Manager or macOS Keychain.
