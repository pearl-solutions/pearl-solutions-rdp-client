# 0003 — RDP engine threading and isolation

- Date: 2026-12-01
- Status: accepted (to be revisited before release)

## Context
FreeRDP blocks during connect and runs its own event loop; it is native code.

## Options
1. Run FreeRDP on Tokio workers (blocks the runtime — rejected).
2. One dedicated OS thread per connection.
3. One worker process per connection (crash isolation, IPC and packaging cost).

## Decision
Option 2. Each connection attempt gets a thread that owns the FreeRDP client
for its whole life. The async side forwards input through a bounded channel and
wakes the thread with a winpr event. Cancellation uses FreeRDP's thread-safe
`freerdp_abort_connect_context`, guarded by a mutex that is cleared before the
context is freed. Callbacks catch panics; the callback state outlives the
native context.

## Consequences
Isolation from the UI and from other sessions for errors and panics. A memory
corruption inside FreeRDP still terminates the whole process.

## Risks
Process isolation (option 3) remains the plan's preferred direction if crash
tests on Windows show instability; the `SessionEngine` contract already allows
an out-of-process engine.
