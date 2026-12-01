# 0006 — Tokio runtime and GPUI integration

- Date: 2026-12-01
- Status: accepted

## Decision
The binary owns a multi-threaded Tokio runtime (2–4 workers). The UI never
awaits I/O directly: futures are spawned on Tokio and their `JoinHandle` is
awaited from GPUI tasks; events flow through bounded `tokio::sync::mpsc`
channels read by GPUI tasks. SQLite and keychain calls use `spawn_blocking`.
On quit, sessions are closed with a bounded timeout.

## Consequences
The UI thread never blocks; protocol work is independent of GPUI's frame loop.
