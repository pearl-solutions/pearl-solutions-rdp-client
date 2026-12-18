# 0018 — Updates from GitHub Releases

- Date: 2026-12-05
- Status: accepted (product decision of the project owner: notify, then
  install in one click)

## Context
Releases are portable archives published on GitHub Releases (ADR 0015).
Users had to notice new versions themselves and replace the files by hand.

## Decision
- **Check.** Once per start, a few seconds after the window opens, the
  application asks the GitHub API for the latest published release
  (`GET https://api.github.com/repos/<repository>/releases/latest`; drafts
  and pre-releases are never returned). Only the tag is used: it must be
  `v` followed by a semantic version greater than the running version. The
  check can be turned off with `[updates] check_at_startup = false` in
  `config.toml`. **Check for updates** in the About dialog runs the same
  check at once, even when the start-up check is off, and says when the
  version is the latest or the check failed. It sends no user or connection data: GitHub sees the IP
  address and the User-Agent `pearl-solutions-remote-client/<version>`.
- **Notify.** A card offers "Install and restart", "Release notes" (the
  release page) and "Later". Nothing is downloaded before the click.
  Under "What's new" it shows the notes of every published release newer
  than the running version and not newer than the offered one (versions
  skipped by the user included), newest first. They come from a second
  request, `GET …/releases?per_page=20` (answer capped at 4 MiB; older
  releases than the 20 latest are not shown). The notes are untrusted:
  control and invisible formatting characters are dropped, Markdown
  markers are removed, the text is shown as plain text (no clickable
  links) and capped at 16 KiB and 200 lines in all. When this request
  fails, the update is offered without notes.
- **Download.** The archive name is built from the version and the platform
  (`pearl-solutions-remote-client-<version>-<os>-<arch>.<zip|tar.gz>`, the
  names of ADR 0015), and downloaded with `SHA256SUMS.txt` from
  `https://github.com/<repository>/releases/download/<tag>/`. HTTPS only;
  redirects are followed only to `github.com` and `*.githubusercontent.com`.
  Sizes are capped (API answer 1 MiB, sums 64 KiB, archive 512 MiB,
  extracted content 1 GiB and 10 000 entries). The archive's SHA-256 must
  match its line in `SHA256SUMS.txt`.
- **Extract.** In a staging folder next to the installation (same volume,
  so files are replaced by renames). Entries with absolute paths, `..`,
  links or special types are rejected.
- **Install**, by layout of the running copy (`std::env::current_exe`):
  - Windows portable folder (exe next to `freerdp3.dll`): each file of the
    new version replaces the old one; the old file is first renamed
    `*.old` (Windows allows renaming a running exe or a loaded DLL). On an
    error, the renamed files are put back.
  - macOS bundle (`….app/Contents/MacOS/…`): the old bundle is moved into
    the staging folder and the new one takes its place.
  - Linux binary: the new binary is renamed over the running one (the
    running process keeps the old inode).
  - Any other layout (development builds under `target/`): no install,
    only the link to the release page.
  The leftovers (`*.old`, staging folder) are removed at the next start.
- **Restart.** "Restart now" goes through the normal quit (open sessions
  are closed only after confirmation, as for quitting); once the
  application has shut down, `main` starts the new version.

## Consequences and limits
- **Authenticity.** `SHA256SUMS.txt` comes from the same release: it
  detects a corrupted or truncated download, not a malicious release. The
  trust anchor is TLS to GitHub and control of the repository. Signing the
  sums (for example minisign, public key embedded in the application,
  private key in a GitHub secret created by the owner) is the next step and
  needs no change to this flow beyond a signature check.
- The archives are not code-signed (ADR 0015): SmartScreen and Gatekeeper
  behave as for a manual download. Downloads by the application carry no
  quarantine attribute on macOS.
- macOS and Linux still need FreeRDP from the system (Homebrew,
  distribution packages); an update does not change them.
- A folder the user cannot write to (for example a system-wide install)
  makes the install fail with an explicit message; the release page link
  stays available.
- New dependencies: `reqwest` (HTTP, rustls with the system roots, the TLS
  stack already used by GPUI), `zip` (deflate only), `tar`, `semver`,
  `sha2`; see `docs/DEPENDENCIES.md`.
