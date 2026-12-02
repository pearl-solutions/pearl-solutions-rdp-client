# Releasing a new version

How a change goes from a branch to archives that users download from the
GitHub **Releases** page. The automation is described in
[ADR 0015](decisions/0015-release-publication.md); platform build details are
in [`BUILDING.md`](BUILDING.md).

```text
branch → pull request (CI) → merge into main → bump version → tag vX.Y.Z
      → Package workflow (Windows, Linux, macOS) → draft release → review → publish
```

## What runs when

| Event | Workflow | What it does | Publishes? |
|---|---|---|---|
| Pull request, push to `main` | `CI` | Format, Clippy, tests, RDP end-to-end tests, licence/advisory checks | No |
| Push of a `v*` tag | `Package` | Checks the version, builds the three archives, creates a **draft** release | Draft only |
| "Run workflow" in the Actions tab (`Package`) | `Package` | Builds the three archives as run artifacts (test builds) | No, even on a tag |

Building the three platforms takes about 30–60 minutes of runner time
(mostly FreeRDP from vcpkg on Windows), which is why it only runs for
releases.

## Version numbers

The version lives in one place: `[workspace.package] version` in the root
`Cargo.toml`. Every crate and the archive names use it.

Use [semantic versioning](https://semver.org/):

| Change | Example |
|---|---|
| Bug fixes only | `0.2.0` → `0.2.1` |
| New features, nothing broken | `0.2.1` → `0.3.0` |
| Incompatible change (data, settings) | `0.x` → `1.0.0`, then major bumps |
| Test build before a release | `0.3.0-rc.1`, `0.3.0-rc.2` (published as a *pre-release*) |

The tag is always `v` followed by exactly that version: `v0.3.0`,
`v0.3.0-rc.1`. The workflow refuses any other tag before building.

## Quick way: the release script

From an up-to-date `main` with a clean working tree:

```powershell
.\scripts\release.ps1 0.3.0          # Windows
```

```bash
bash scripts/release.sh 0.3.0        # Linux, macOS
```

The script checks the version (semantic, not lower than the current one)
and that the tag does not exist yet, shows what it will do and asks for
confirmation. Then it sets the version in `Cargo.toml` and `Cargo.lock`,
commits `chore: release 0.3.0` on `main`, tags `v0.3.0` and pushes `main`
and the tag in one atomic push. The tag starts the `Package` workflow
(step 4 below); the script prints the link to the runs.

| Option (`.ps1` / `.sh`) | Effect |
|---|---|
| `-DryRun` / `--dry-run` | Checks and shows the plan; changes nothing |
| `-Yes` / `--yes` | No confirmation question |
| `-Retag` / `--retag` | The tag exists but its run failed: deletes it (locally and on GitHub) and tags the current `main` again. Same version only; never for a published release |

The script commits directly on `main`. To go through a pull request
instead, follow steps 2 and 3 by hand.

## Step by step

### 1. Merge the work into `main`

Open a pull request for each change. Merge it only when the `CI` checks are
green. Release notes are generated from the titles of merged pull requests,
so give them clear titles (Conventional Commits, for example
`feat(rdp): copy and paste files`).

### 2. Bump the version

On a branch from an up-to-date `main`:

```bash
git checkout main && git pull
git checkout -b chore/release-0.3.0
# Edit Cargo.toml: [workspace.package] version = "0.3.0"
cargo check --workspace          # updates the versions in Cargo.lock
git commit -am "chore: release 0.3.0"
git push -u origin chore/release-0.3.0
```

Open a pull request, wait for CI, merge it.

You can check a tag against `Cargo.toml` locally:

```bash
scripts/check-release-version.sh v0.3.0   # prints 0.3.0, or an error
```

### 3. Tag the release

Tag the merge commit on `main`, not a commit on a feature branch:

```bash
git checkout main && git pull
git tag v0.3.0
git push origin v0.3.0
```

### 4. Let the `Package` workflow run

In the **Actions** tab, open the `Package` run for the tag. It runs:

1. **Release version**: the tag must equal `v` + the `Cargo.toml` version;
   otherwise the run stops before building anything.
2. **Windows x86_64**, **Linux x86_64**, **macOS arm64**, in parallel. Each
   runs its packaging script (`scripts/package-*.{ps1,sh}`).
3. **Draft GitHub release**, only if the three builds succeeded. It creates
   the draft release `v0.3.0` with:
   - `pearl-solutions-remote-client-0.3.0-windows-x86_64.zip`
   - `pearl-solutions-remote-client-0.3.0-linux-x86_64.tar.gz`
   - `pearl-solutions-remote-client-0.3.0-macos-arm64.zip`
   - `SHA256SUMS.txt`
   - notes generated from the merged pull requests.

   A tag containing `-` (for example `v0.3.0-rc.1`) is marked as a
   pre-release.

### 5. Review and publish

1. Open **Releases** on GitHub. The new release shows as **Draft** (only
   people with write access can see drafts).
2. Download the archive for your platform and try it: start the
   application, open an SSH and an RDP session.
3. Edit the notes if needed: highlights, known issues, requirements.
4. Click **Publish release**. Users can now download it.

Once published, the files of a release are never replaced by the workflow.
To ship new builds, release a new version.

## What users download

| Platform | File | Requirements and first launch |
|---|---|---|
| Windows 10/11 x64 | `…-windows-x86_64.zip` | Unzip and run `pearl-solutions-remote-client.exe`; FreeRDP is included. The executable is not signed: SmartScreen warns ("More info" → "Run anyway"). |
| macOS (Apple Silicon) | `…-macos-arm64.zip` | `brew install freerdp`, unzip, move `Pearl Solutions Remote Client.app` to Applications. Not notarized: right-click → Open the first time. |
| Linux x86_64 | `…-linux-x86_64.tar.gz` | Ubuntu 24.04 or newer (or equivalent) with the FreeRDP 3 libraries (on Ubuntu: `sudo apt install libfreerdp3-3 libfreerdp-client3-3 libwinpr3-3`); see the README inside the archive. |

### Upgrading from Remote Manager

The application was called Remote Manager in earlier versions. On first
start, the new version moves its data (profiles, trusted hosts,
workspaces, settings) and saved passwords to the new names. Users should
then remove the former launchers so the old version is not started by
mistake (it would start empty):

- Linux: `rm ~/.local/bin/remote-manager ~/.local/share/applications/remote-manager.desktop`
  and `find ~/.local/share/icons -name remote-manager.png -delete`.
- macOS: move `Remote Manager.app` to the Trash. The first start of the new
  app can ask for Keychain access to the saved passwords (once or twice per
  password; "Always Allow" avoids repeated prompts).
- Windows: delete the former `remote-manager-…` folder and its shortcuts.

Users can check a download with:

```bash
sha256sum -c SHA256SUMS.txt --ignore-missing     # Linux
shasum -a 256 -c SHA256SUMS.txt --ignore-missing # macOS
```

On Windows: `Get-FileHash .\pearl-solutions-remote-client-0.3.0-windows-x86_64.zip` and
compare with the line in `SHA256SUMS.txt`.

If the repository is private, only its members can see and download
releases.

## Troubleshooting

| Symptom | Cause and fix |
|---|---|
| "Release version" fails: `tag "vX" does not match the Cargo.toml version` | The tag points to a commit whose `Cargo.toml` has another version. Delete the tag (`git push --delete origin vX && git tag -d vX`), fix the version on `main`, tag again. |
| One platform job fails | No release is created. Fix the cause, then use **Re-run failed jobs** on the same run, or once the fix is merged, tag the new `main` again: `.\scripts\release.ps1 X.Y.Z -Retag` (or `bash scripts/release.sh X.Y.Z --retag`). |
| A job is cancelled after a second with `The configuration '…' is not supported` | GitHub retired that runner image (this happened to `macos-14`). Change its `runs-on` in `.github/workflows/package.yml` to a label listed at https://github.com/actions/runner-images, merge, then delete and push the tag again. **Re-run** is not enough: it uses the workflow of the tagged commit, still with the old label. |
| Re-run fails with `Release vX is already published` | Intended: published files are never changed. Release a new version. |
| The release job fails with a gh error other than "release not found" | A GitHub API problem; nothing was created. Re-run the failed job. If it fails the same way on the first release of a tag, the gh CLI may have changed its "release not found" message: update the match in `.github/workflows/package.yml`. |
| Two drafts for the same tag | Should not happen; delete the extra draft on the Releases page. |
| Notes are empty or incomplete | Notes list merged pull requests only; edit them by hand before publishing. |

## Building a version locally

For a local build to start directly rather than an archive,
`.\scripts\build-windows.ps1` (Windows) or `bash scripts/build.sh` (Linux,
macOS) writes the application into `build/` (ignored by git); see
`BUILDING.md`.

To build an archive on your own machine instead of on GitHub (same scripts
as the workflow):

| Platform | Command | Output |
|---|---|---|
| Windows | `.\scripts\package-windows.ps1` (FreeRDP from vcpkg, see `BUILDING.md`) | `dist\pearl-solutions-remote-client-<version>-windows-x86_64.zip` |
| Linux | `bash scripts/package-linux.sh` | `dist/pearl-solutions-remote-client-<version>-linux-x86_64.tar.gz` |
| macOS | `bash scripts/package-macos.sh` | `dist/pearl-solutions-remote-client-<version>-macos-arm64.zip` |

Each script builds in release mode for the machine it runs on; there is no
cross-compilation.

## Checklist

- [ ] Every change merged into `main` through a pull request, CI green
- [ ] `Cargo.toml` version bumped and merged (`chore: release X.Y.Z`)
- [ ] Tag `vX.Y.Z` pushed from `main`
- [ ] `Package` run green (version, three platforms, draft release)
- [ ] One archive downloaded and tried
- [ ] Notes reviewed, then **Publish release**
