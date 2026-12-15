# 0023 — Encrypted connection archive

- Date: 2026-12-15
- Status: accepted (product decision of the project owner: export and
  import through an archive encrypted with a password; saved passwords only
  when the user ticks a box, off by default; the archive replaces the plain
  JSON export)

## Context
Moving connections to another computer used a plain JSON export without
secrets: every password had to be typed again, and the file showed hosts
and user names to anyone who found it.

## Decision
- **Buttons.** **Export…** and **Import…** sit at the bottom of the
  connection list. The plain JSON export is gone; imports still accept the
  JSON files of earlier versions (always without secrets).
- **Export.** The user chooses a password (at least 8 characters, typed
  twice) and whether to **Include the saved passwords** (off by default).
  The archive holds every profile and group, in the JSON structure of the
  former export, and, when asked, the saved password or key passphrase of
  each profile read from the credential store.
- **Format.** A 49-byte header — magic `PEARLARC`, version 1, the Argon2id
  costs (memory, passes, lanes), a random 16-byte salt and 12-byte nonce —
  then the AES-256-GCM ciphertext of the JSON payload. The header is the
  associated data, so changing any byte of the file makes it unreadable.
  The key is derived from the password with Argon2id (64 MiB, 3 passes,
  1 lane). A wrong password and a damaged file give the same error.
- **Import.** Same validation as before: size limits (4 MiB archive),
  unknown fields refused, never an overwrite (a conflicting identifier gets
  a new one), redirections off and FTPS forced (ADR 0012, 0013, 0022).
  Costs read from a file are bounded (256 MiB, 10 passes, 4 lanes) before
  any key derivation. Each secret is saved in the credential store for the
  imported profile (under its new identifier if it changed); one the store
  refuses (empty, over 4 KiB) is reported as not saved. The profile is
  marked as having one only once it is stored. If storing the profiles
  fails, the secrets of the profiles that were not stored are removed
  again.
- **Memory.** The plaintext payload, the derived key and imported secrets
  are zeroized when dropped; the payload buffer is sized before the secrets
  are written into it, so it never reallocates. Best effort only: while
  parsing, `serde_json` copies a value containing a JSON escape (`"`, `\`,
  control characters) into a scratch buffer that is not wiped.

## Consequences and limits
- The archive is as strong as its password: Argon2id slows guessing, it
  does not stop it for a weak password. The dialog says that anyone with the
  archive and its password gets the saved passwords.
- The password cannot be recovered; an archive whose password is lost is
  lost.
- Key derivation takes a fraction of a second and 64 MiB on the background
  runtime, never on the UI thread. Debug builds optimise `argon2` and
  `blake2` (`[profile.dev.package]`) for the same reason.
- The archive file is written with default permissions; it is encrypted, so
  no stricter mode is set.
- New direct dependencies `argon2`, `aes-gcm` and `getrandom` were already
  in the graph through `russh` (see `docs/DEPENDENCIES.md`).
