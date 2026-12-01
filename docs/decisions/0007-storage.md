# 0007 — Storage and migrations

- Date: 2026-12-01
- Status: accepted

## Decision
SQLite through rusqlite with the `bundled` feature (no system SQLite needed),
WAL mode, foreign keys on. Ordered SQL migrations recorded in
`schema_migrations`, applied in a transaction; a newer schema is refused.
Connection options are serialized as tagged JSON with an explicit version
(`options_version`), decoded per version. Invalid rows are skipped and logged.
No secret is stored (only `has_saved_secret`).

## Consequences
Backward compatibility is tested with v1 fixtures; future migrations append to
the list and must keep old fixtures loading.
