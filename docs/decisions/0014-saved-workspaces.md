# 0014 — Saved workspaces and tab reordering

- Date: 2026-12-02
- Status: accepted

## Context
Users work with the same set of connections every day and want to open them
in one action, in a chosen order. PLAN §10 rule 7 forbids reconnecting
restored windows without a defined policy and consent, and ADR 0008 makes
every reconnection explicit.

## Decision
- A **saved workspace** (`domain::SavedWorkspace`) is a name and an ordered
  list of profile identifiers (1 to 64, no duplicates). It holds no host,
  credential or session.
- Storage: schema version 2 adds `saved_workspaces` and
  `saved_workspace_entries` (`position`, `profile_id` with
  `ON DELETE CASCADE`). Deleting a profile removes it from workspaces and
  deletes workspaces left empty. Version 1 databases are upgraded in place;
  a downgrade is refused as before (ADR 0007).
- "Save tabs" records the connections shown as tabs in the window, in tab
  order. Opening a workspace is an explicit click: sessions already open
  are shown in this window (never duplicated), the other connections are
  connected through the normal flow (saved or prompted credentials,
  host-key and certificate checks), one after the other, so credential
  prompts never overlap. One queue interleaves view moves and new
  connections in saved order, after unrelated tabs. A session closed
  while waiting for its turn is skipped. Nothing connects at start-up.
- The session limit applies across all windows, including detached and
  file sessions. When the remaining slots cannot accommodate all new
  connections, show the counts before moving views or connecting.
  **Cancel** leaves the layout untouched. **Open what fits** includes
  all reusable sessions and the first new connections that fit in saved
  order. If nothing fits, only cancellation is offered. A workspace
  never closes sessions to free slots.
- Saved workspaces are not part of profile exports.
- Tabs can be dragged inside the tab bar. `Workspace::place_tab` moves only
  the view (a dropped tab takes the place of the tab it is dropped on, or
  goes last when dropped after the last tab); the active tab does not
  change. No session is touched.

## Consequences
- One more migration to keep compatible; covered by an upgrade test from a
  version 1 database.
- Opening a large workspace can show several credential prompts in a row;
  cancelling one moves on to the next planned step.
- The capacity preview does not reserve slots. A session started in another
  window can consume a slot in the meantime. The manager still enforces the
  limit on every open.

## Risks
- Dragging tabs between two windows is not offered (GPUI drags stay in
  their window); "Move to a new window" remains the way to split tabs.
