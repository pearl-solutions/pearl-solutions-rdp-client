# 0003 — RDP engine threading and isolation

- Date: 2026-12-01
- Status: accepted (to be revisited before release). *Note 2026-12-20:
  releases have shipped since 1.0.0 with this model; the move to a worker
  process is still open and needs an owner decision (`TODO.md`).*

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

The supervisor gives each attempt a lifetime token. A separate Tokio task
waits for the native loop to return or unwind, then joins the thread off the
runtime workers and releases the token. Aborting the command forwarding task
after the stop timeout cannot release that token. Reconnecting the same
session is refused until the join completes. A later retry is always explicit.
Closing waits in `Closing` and keeps the session slot reserved until then.
Other sessions continue and the application shutdown deadline still applies.

## Consequences
Isolation from the UI and from other sessions for errors and panics. A memory
corruption inside FreeRDP still terminates the whole process.

## Risks
There is no safe way to forcibly terminate a stalled native thread. A stuck
worker can therefore hold its resources and one session slot until process
exit. The join runs only after the native loop exits, so a stalled FreeRDP
call does not occupy a blocking pool worker.

Process isolation (option 3) remains the plan's preferred direction if crash
tests on Windows show instability; the `SessionEngine` contract already allows
an out-of-process engine.
