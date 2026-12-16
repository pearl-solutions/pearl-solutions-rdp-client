# 0009 — Credential store abstraction

- Date: 2026-12-01
- Status: accepted

## Decision
`keyring` 3.6 with the `apple-native`, `windows-native` and
`sync-secret-service` (pure-Rust crypto) backends behind the
`CredentialStore` trait. Keys: service `remote-manager` (renamed
`pearl-solutions-remote-client` with a migration, ADR 0016), account
`profile:<uuid>:password|key-passphrase|gateway-password` (the last one since
ADR 0024). An in-memory store is used in tests.
`keyring` 4 (new architecture) was not adopted yet.

## Consequences
No secret in SQLite/TOML/JSON. On Linux a Secret Service provider is required
to save secrets; without it the user is asked at each connection.

## Risks
Backend behaviour differs per OS; only the in-memory store is covered by
automated tests here.
