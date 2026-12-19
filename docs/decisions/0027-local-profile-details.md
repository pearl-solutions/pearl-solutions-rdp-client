# 0027 — Local profile details and bulk edits

- Status: accepted

## Context
Users need to distinguish similar connections, keep favorites at hand and
adjust several saved profiles together. Personal notes should stay on the
machine where they were written.

## Decision
Schema 5 adds an optional `profile_details` row keyed by the profile ID.
It stores a favorite flag, a color from a fixed palette and a single line of
up to 512 printable characters. Notes are plain text. The editor warns users
to keep secrets out of them. Diagnostics omit their contents.

Only the local catalog loads these details. They are separate from the
connection draft, so exports and duplicates retain normal tags but omit
local details. Existing profiles start with no details. Changing a group
keeps the details and deleting a profile cascades to its details.

The editor writes a profile and its details in one SQLite transaction.
Bulk edits re-read up to 1,000 distinct profiles in a write transaction and
apply only the selected fields. A missing profile, a missing target group,
invalid input or a resolution change targeting a non-RDP profile rejects
the whole edit. The bulk operation cannot change notes, credentials, trust
or redirection settings. Open sessions keep their original settings.

## Consequences
Older builds refuse schema 5. The migration adds a table and leaves the
existing profile data and the encrypted archive format unchanged.
