# Building and testing

## Toolchain

- Rust stable (edition 2024, MSRV 1.89; tested with 1.97). `rust-toolchain.toml`
  selects the stable channel with rustfmt and Clippy.
- A C toolchain, `cmake` and `clang`/`libclang` (bindgen for FreeRDP, aws-lc
  for russh).

## Native dependencies

### Linux (Debian/Ubuntu 24.04)

```bash
sudo apt-get install -y pkg-config clang libclang-dev cmake freerdp3-dev libdbus-1-dev \
  libssl-dev libzstd-dev libxkbcommon-dev libxkbcommon-x11-dev libwayland-dev \
  libx11-xcb-dev libxcb1-dev libfontconfig-dev libvulkan-dev libasound2-dev
```

- **FreeRDP 3** (`freerdp3-dev`, ≥ 3.10 enforced) is found with pkg-config
  (`freerdp3`, `freerdp-client3`, `winpr3`). Bindings are generated at build
  time from the installed headers, so the build always matches the installed
  library. Verified with FreeRDP 3.32.2 (Linux) and 3.34.0 (macOS).
- GPUI needs X11/Wayland, xkbcommon, fontconfig and a Vulkan driver at run time.
- The credential store uses the Secret Service (GNOME Keyring, KeePassXC...)
  through D-Bus. Without it, saving a secret fails with an explicit error and
  passwords are asked at each connection.

#### Local build folder

`bash scripts/build.sh` builds the release binary into `build/` at the root
of the repository (with the `.desktop` file, icons and licence) to start
`build/pearl-solutions-remote-client` directly. The folder is updated in
place and ignored by git: the script adds `/build` to `.gitignore` if the
entry is missing. The same script builds the macOS bundle on a Mac.

#### Portable folder

`scripts/package-linux.sh` builds the release binary and writes
`dist/pearl-solutions-remote-client-<version>-linux-<arch>/` and a `.tar.gz` of it: the
binary, `pearl-solutions-remote-client.desktop`, the Pearl icons (hicolor sizes 32 to 512),
the licence and a README with the per-user install commands. Shared
libraries (FreeRDP 3, Vulkan, fontconfig, xkbcommon, X11/Wayland) are not
bundled: the target system must provide them, so a build made on Ubuntu
24.04 runs on distributions at least as recent (glibc, `freerdp3`). The
`Package` workflow runs this script on Ubuntu 24.04 for every release tag
(since v1.0.0); the resulting archive has not been tried on a physical
Linux display (see `README.md`, "Verification status").

### Building without FreeRDP

```bash
cargo build -p pearl-application --no-default-features
```

The `rdp` feature of `pearl-solutions-remote-client` and `pearl-application` (enabled by default)
links FreeRDP. Without it, RDP profiles can be edited but connecting reports
"not supported".

### macOS

Verified on Apple Silicon (arm64) with Homebrew, Rust 1.100.1 and FreeRDP
3.34.0: the release build starts, finds FreeRDP, creates its data directory and
renders its window. Intel Macs were not tested.

```bash
brew install rustup cmake pkgconf freerdp
export PATH="$(brew --prefix rustup)/bin:$PATH"
rustup default stable
```

- `rustup` from Homebrew is keg-only: add `$(brew --prefix rustup)/bin` to
  `PATH` in your shell profile.
- Homebrew's `freerdp` formula ships the pkg-config files (`freerdp3`,
  `freerdp-client3`, `winpr3`) that `rdp-ffi` finds with `pkgconf`.
- The Command Line Tools (`xcode-select --install`) provide `clang` for bindgen
  and aws-lc.
- **Metal shaders.** By default GPUI compiles its Metal shaders at build time
  with `xcrun metal`, which exists only in a full Xcode installation. With only
  the Command Line Tools the build fails with
  `unable to find utility "metal"`. Either install Xcode and select it
  (`sudo xcode-select -s /Applications/Xcode.app`), or enable GPUI's
  `runtime_shaders` feature, which compiles the shaders when the app starts:

  ```bash
  cargo build -p pearl-ui -p pearl-solutions-remote-client --release --features gpui/runtime_shaders
  cargo clippy --workspace --all-targets --features gpui/runtime_shaders -- -D warnings
  cargo test --workspace --features gpui/runtime_shaders
  ```

  Then start `target/release/pearl-solutions-remote-client`. `gpui` is not a direct
  dependency of `pearl-solutions-remote-client`, so `pearl-ui` must be selected too for the
  feature flag to apply. Only the `runtime_shaders` path
  was verified; the Xcode path was not.

#### Local build folder

`bash scripts/build.sh` builds `build/Pearl Solutions Remote Client.app`
(ad-hoc signed, FreeRDP from Homebrew) at the root of the repository, to
start with `open`. Like on Linux, the folder is updated in place and listed
in `.gitignore`; `--runtime-shaders` works as for `package-macos.sh`.

#### App bundle

`scripts/package-macos.sh` builds `Pearl Solutions Remote Client.app` and a zip of it in
`dist/` (`pearl-solutions-remote-client-<version>-macos-<arch>`), with the Pearl icon
(`assets/brand/icon.icns`) and `assets/macos/Info.plist`.

- `--runtime-shaders` builds with `gpui/runtime_shaders`. This is selected
  automatically when `xcrun -f metal` fails (no full Xcode).
- `--out-dir DIR` changes the output directory.
- By default the FreeRDP dylibs are not bundled: the Mac that runs the app
  needs `brew install freerdp`. `--bundle-dylibs` copies them into
  `Contents/Frameworks` with `dylibbundler` (`brew install dylibbundler`).
  Review their licences (for example LGPL/GPL via ffmpeg) before
  redistributing the bundle.
- The bundle is ad-hoc signed and not notarized, so Gatekeeper blocks it on
  other Macs until the user allows it (see `docs/USER_GUIDE.md`). The
  `Package` workflow runs this script on a `macos-15` runner for every
  release tag (since v1.0.0).

Data directory: `~/Library/Application Support/com.PearlSolutions.RemoteClient/`
(database, `logs/`, private FreeRDP directory).

Not verified on macOS: real SSH/RDP connections, Keychain storage in a desktop
session, the RDP shadow end-to-end tests, the first launch of a downloaded
bundle on another Mac, signing and notarization (see `PLAN.md` §12). Local
terminals were tested on macOS (ADR 0025).

### Windows

Verified on Windows 11 x64 with Visual Studio 2022 Build Tools (MSVC), Rust
stable, LLVM 23 and FreeRDP 3.32.2 from vcpkg. The debug build compiles, the
unit tests pass and the app starts. No test against a real RDP server is
recorded here; the project owner reports RDP connections and the text
clipboard working on real servers (manual use, see `README.md`,
"Verification status").

```powershell
winget install --id NASM.NASM -e      # assembler for aws-lc (russh crypto)
winget install --id LLVM.LLVM -e      # libclang for bindgen
winget install --id Kitware.CMake -e
git clone https://github.com/microsoft/vcpkg.git C:\dev\vcpkg
C:\dev\vcpkg\bootstrap-vcpkg.bat -disableMetrics
C:\dev\vcpkg\vcpkg install "freerdp[client]:x64-windows-release" pkgconf:x64-windows-release
```

Set these variables in every shell that builds or runs the app (adapt the
vcpkg path):

```powershell
$v = "C:\dev\vcpkg\installed\x64-windows-release"
$env:PKG_CONFIG = "$v\tools\pkgconf\pkgconf.exe"
$env:PKG_CONFIG_PATH = "$v\lib\pkgconfig"
$env:LIBCLANG_PATH = "C:\Program Files\LLVM\bin"
$env:Path = "$env:LOCALAPPDATA\bin\NASM;$v\bin;$env:Path"
cargo run -p pearl-solutions-remote-client
```

- `$v\bin` must be on `PATH` at run time: it holds the FreeRDP, WinPR and
  OpenSSL DLLs.
- Without NASM, `aws-lc-sys` fails with "NASM command not found". Setting
  `AWS_LC_SYS_PREBUILT_NASM=1` uses the objects shipped with the crate
  instead.
- `x64-windows-release` builds only the release variant of the native
  libraries, which halves the vcpkg build time.

#### Local build folder

```powershell
.\scripts\build-windows.ps1
```

Builds the release binary and copies it with the vcpkg DLLs and their
licence notices into `build\` at the root of the repository, to start
`build\pearl-solutions-remote-client.exe` without setting `PATH`. The folder
is updated in place (existing files replaced, other files kept) and is
ignored by git: the script adds `/build` to `.gitignore` if the entry is
missing. It refuses to run while the application is started from `build\`,
because Windows locks the running exe and DLLs. `-OutDir` writes elsewhere
(`.gitignore` is then left alone).

#### Portable folder

```powershell
.\scripts\package-windows.ps1
```

The script builds the release binary and writes
`dist\pearl-solutions-remote-client-<version>-windows-<arch>\` and a zip of it:
`pearl-solutions-remote-client.exe` (Pearl icon and version information embedded by
`crates/app/build.rs`), the vcpkg DLLs (FreeRDP, WinPR, OpenSSL, zlib,
cJSON) and their licence notices in `licenses\`. Release builds open no
console window; diagnostics go to the log files. Pass `-VcpkgInstalled` when
`PKG_CONFIG_PATH` is not set.

The `Package` workflow builds this archive for every release tag (since
v1.0.0). Not done: installer (MSI/EXE), code signing, Start menu entry.
OpenSSL's legacy provider (MD4 for NTLM) may need `OPENSSL_MODULES`
pointing to the folder on some PCs (not verified).

## Release builds

The `Package` workflow (`.github/workflows/package.yml`) builds five
portable archives on GitHub runners: Windows x86_64 and aarch64 (FreeRDP
from vcpkg at a pinned commit), Linux x86_64 and aarch64 (Ubuntu 24.04
packages) and macOS arm64 (Homebrew). Each job runs the platform script
above on a native runner of its architecture (no cross-compilation). No
installer, signing or notarization yet (`PLAN.md` §12).

### ARM64 builds (not verified yet)

The aarch64 jobs were added without running them: GitHub Actions could not
be run while writing them, and no ARM64 device was available. Until a
tagged run succeeds and an archive has been tried on a device, treat them
as unverified.

| Job | Runner | Native inputs | Open questions |
|---|---|---|---|
| Linux aarch64 | `ubuntu-24.04-arm` | `freerdp3-dev` and the other Ubuntu packages, arm64 builds of the same versions as x86_64 | GPUI (Vulkan, Wayland/X11) has not been built or run on aarch64 here. |
| Windows aarch64 | `windows-11-arm` | vcpkg triplet `arm64-windows` (the release-only triplet used on x64 has no ARM64 counterpart in vcpkg's community triplets), same vcpkg commit | The job needs an ARM64 `libclang.dll` in `C:\Program Files\LLVM\bin` for bindgen and fails early with a clear error if the runner image has none or only an x64 one (the image lists LLVM, of unknown architecture); aws-lc (russh) needs clang rather than NASM on ARM64; GPUI's DirectX renderer is untested on ARM64. |

`scripts/package-windows.ps1` names the archive after the rustc host
(`x86_64` or `aarch64`), so an emulated x64 shell cannot mislabel it, and
each job uploads only the archive whose name carries its architecture.

- **From the Actions tab** (`Run workflow`): the archives are attached to the
  run as artifacts (test builds; nothing is published, even when the run is
  started on a tag).
- **From a `v*` tag**: the archives are also attached to a **draft** GitHub
  release (ADR 0015).

The `CI` workflow is separate: it runs formatting, Clippy and the tests on
every pull request and every push to `main`, and never builds release
archives.

### Publishing a release

The full guide, from merged pull requests to the downloadable release
(versioning, troubleshooting, what users download), is
[`RELEASING.md`](RELEASING.md). `scripts/release.ps1 X.Y.Z` (Windows) or
`bash scripts/release.sh X.Y.Z` (Linux, macOS) does steps 2 and 3 from an
up-to-date `main`. In short:

1. Merge the changes into `main` through pull requests (CI green).
2. Set the new version in `[workspace.package]` of `Cargo.toml` (for
   example `0.2.0`; a pre-release is `0.2.0-rc.1`), update `Cargo.lock`
   with `cargo check`, and merge that change.
3. Tag the merged commit and push the tag:

   ```bash
   git checkout main && git pull
   git tag v0.2.0
   git push origin v0.2.0
   ```

4. The `Package` workflow checks that the tag is `v` followed by the
   `Cargo.toml` version (`scripts/check-release-version.sh`; a mismatch
   stops the run before any build), builds the five archives, computes
   `SHA256SUMS.txt`, and creates a draft release `v0.2.0` with the six
   files and notes generated from the commits since the previous tag
   (`scripts/release-notes.sh`). Pre-release
   tags (with `-`) create a pre-release. If an x86_64 or the macOS build
   fails, no release is created (a failed aarch64 build is not meant to
   block it, see `RELEASING.md`). Re-running the workflow replaces the files of the draft; once
   the release is published, a re-run fails instead of changing its files
   (publish a new version to ship new builds).
5. Download one archive from the draft, try it, edit the notes if needed,
   then **Publish release**.

The archives are not signed: Windows SmartScreen and macOS Gatekeeper warn
on first launch. The Linux archive and, by default, the macOS bundle need
FreeRDP 3 installed on the target machine (see the platform sections
above). Releases of a private repository are only visible to people with
access to it.

## Branding

`assets/brand/` holds the icons and the logo generated from the Pearl
Solutions brand kit (`pearl` colourway). Regenerate them after a brand
change (requires Pillow):

```bash
python scripts/brand-assets.py PATH/TO/brand-kit/pearl
```

The logo is embedded in the UI (`crates/ui/src/brand.rs`), `icon.ico` in the
Windows executable, `icon.icns` in the macOS bundle and the PNG sizes in the
Linux folder. The colours of the interface are in `crates/ui/src/theme.rs`.

## Build and run

```bash
cargo run -p pearl-solutions-remote-client --release
```

Data directory (Linux): `~/.local/share/remoteclient/` (database, logs,
private FreeRDP directory). Configuration: `~/.config/remoteclient/config.toml`.
Log filter override: `PEARL_REMOTE_CLIENT_LOG=debug`.

## Checks

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

The tests use only local resources: an in-process SSH server and SSH agent
(russh), an in-memory SFTP server, an in-process FTP/FTPS server with a test
certificate authority, a loopback HTTP server for the updater client, real
local programs (`/bin/sh`) for the local terminal tests (Unix only),
in-memory SQLite and credential stores, GPUI's headless test platform. The
updater test against the real GitHub releases needs the network and is
ignored by default.

### RDP end-to-end tests

```bash
sudo apt-get install -y xvfb freerdp3-shadow-x11 winpr3-utils
scripts/rdp-shadow-test.sh
```

The script starts Xvfb and a FreeRDP shadow server on `127.0.0.1` with a
throw-away NLA account and runs `crates/rdp-engine/tests/shadow_e2e.rs`. Without
the `RM_RDP_TEST_*` variables these tests are skipped.

### Multi-session RDP measurements

Run from the repository root with Python 3.9+ and the native RDP build
dependencies installed. Each command runs 4, 8, 16 and 32 sessions in
separate release-mode test processes. The default is 900 seconds per
level. For a smoke test, replace 900 with 10. Append `--sessions 8` to
run just one level.

```bash
# macOS or Linux, synthetic frame transport only, no server or network
python3 scripts/rdp-soak.py frames 900

# Linux, in addition to the shadow dependencies above
sudo apt-get install -y x11-xserver-utils
scripts/rdp-shadow-test.sh --soak 900
```

The manual **RDP soak** workflow runs the second workload on four
independent Ubuntu runners. It does not publish artifacts.

- **Frames** exercises the shared 1920×1080 BGRA buffer, dirty rectangles
  (320×180, full refresh every twentieth copy) and coalescing signal with
  one producer per session and a 50 ms delay between writes.
- **Shadow** connects native FreeRDP clients to a single disposable
  Xvfb desktop on loopback. The background changes twice a second. Each
  session must receive pixels, keep updating and stop within the shared
  30-second shutdown deadline. Only this test exercises RDP connections.
- Both workloads rotate the active buffer with a 250 ms delay. The
  95th percentile measures time to lock and copy a frame before GPU
  upload. CPU is process CPU time divided by wall time (100% per core).
  Peak RSS is in MiB. Both include client startup and shutdown and exclude
  compilation and the server. Record OS, CPU, RAM, FreeRDP version for
  shadow, session count, resolution and duration alongside the results.
  These measurements do not cover GPUI rendering, WAN latency, or Windows
  Server interoperability.

## Third-party patch

`third_party/xattr` is a one-line patch of `xattr 0.2.3`, a transitive GPUI
dependency that no longer compiles with current `libc`. See
[`third_party/README.md`](../third_party/README.md).
