# 0015 — Publishing releases from tags

- Date: 2026-12-02
- Status: accepted (not exercised yet: the first tagged run is planned with
  the next feature)

## Context
The `Package` workflow already built portable archives for Windows x86_64,
Linux x86_64 and macOS arm64 on a `v*` tag or on demand, but only attached
them to the workflow run. Users need a download page. Building the three
platforms takes 30–60 minutes of runner time (mostly vcpkg on Windows), so
it must not run on every commit; the `CI` workflow keeps checking every pull
request and push to `main`.

## Options
1. Publish automatically on every tag.
2. Create a **draft** release on every tag; a maintainer reviews and
   publishes it.
3. Third-party release actions (`softprops/action-gh-release`, …).

## Decision
Option 2, with the GitHub CLI preinstalled on the runners (no third-party
action receives a write token).

- A `version` job runs first: on a tag, `scripts/check-release-version.sh`
  requires the tag to be `v` + the `[workspace.package]` version of
  `Cargo.toml` (semantic version, optional pre-release suffix). The three
  build jobs depend on it, so a mismatch stops the run before any build.
  On a manual run the check is skipped and nothing is published.
- A `release` job runs only for pushed tags (`github.event_name == 'push'`;
  a manual run started on a tag publishes nothing), after the three builds
  succeeded. It downloads their artifacts, writes `SHA256SUMS.txt`, and
  creates a draft release (`--verify-tag`, notes generated from merged pull
  requests, `--prerelease` for tags containing `-`).
- Re-runs: if the release is still a draft, its files are replaced; if it is
  already published, the job fails and changes nothing (builds are not
  reproducible, so published files and checksums must never change). The
  release is created only when gh reports "release not found"; any other
  lookup error fails the job rather than risking a second draft for the
  same tag. The concurrency group includes the event, so a manual run on a
  tag cannot cancel the tag's release run.
- Permissions: the workflow keeps `contents: read`; only the `release` job
  gets `contents: write`. The tag name reaches shell steps through
  environment variables, never through `${{ }}` interpolation in scripts.
- Publishing the draft (after downloading and trying an archive) is manual.

## Consequences
- Release flow: pull requests → `main` → version bump → tag → draft release
  → manual publication (documented in `docs/BUILDING.md`).
- Archives stay unsigned and macOS stays unnotarized (`PLAN.md` §12):
  SmartScreen and Gatekeeper warn. Linux and, by default, macOS need
  FreeRDP 3 installed by the user.
- Releases of a private repository are visible only to its members.

## Risks
- The workflow was linted (YAML parse, shellcheck of the shell steps) and
  reviewed, but never run on GitHub; the first tagged run may need
  adjustments. The "release not found" match depends on the gh CLI's
  message; if it changes, the first release of a tag fails safely (no
  release created) and the match must be updated.
- The notes come from `scripts/release-notes.sh` (Conventional Commits
  since the previous tag) rather than `--generate-notes`, which lists
  merged pull requests only and missed direct pushes to `main`. Commit
  subjects that are not Conventional Commits land in "Other changes".
