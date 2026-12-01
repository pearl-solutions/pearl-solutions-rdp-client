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
  library. Verified with FreeRDP 3.32.2.
- GPUI needs X11/Wayland, xkbcommon, fontconfig and a Vulkan driver at run time.
- The credential store uses the Secret Service (GNOME Keyring, KeePassXC...)
  through D-Bus. Without it, saving a secret fails with an explicit error and
  passwords are asked at each connection.

### Building without FreeRDP

```bash
cargo build -p rm-application --no-default-features
```

The `rdp` feature of `remote-manager` and `rm-application` (enabled by default)
links FreeRDP. Without it, RDP profiles can be edited but connecting reports
"not supported".

### Windows and macOS

Not verified. Expected requirements: FreeRDP 3 development files reachable by
pkg-config (e.g. vcpkg on Windows, Homebrew on macOS), GPUI's platform
requirements, and the native credential store (built in). Packaging, signing
and notarization are not implemented yet (see `PLAN.md` §12).

## Build and run

```bash
cargo run -p remote-manager --release
```

Data directory (Linux): `~/.local/share/remotemanager/` (database, logs,
private FreeRDP directory). Configuration: `~/.config/remotemanager/config.toml`.
Log filter override: `REMOTE_MANAGER_LOG=debug`.

## Checks

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

The tests use only local resources: an in-process SSH server (russh), an
in-memory SFTP server, in-memory SQLite and credential stores, GPUI's headless
test platform.

### RDP end-to-end tests

```bash
sudo apt-get install -y xvfb freerdp3-shadow-x11 winpr3-utils
scripts/rdp-shadow-test.sh
```

The script starts Xvfb and a FreeRDP shadow server on `127.0.0.1` with a
throw-away NLA account and runs `crates/rdp-engine/tests/shadow_e2e.rs`. Without
the `RM_RDP_TEST_*` variables these tests are skipped.

## Third-party patch

`third_party/xattr` is a one-line patch of `xattr 0.2.3`, a transitive GPUI
dependency that no longer compiles with current `libc`. See
[`third_party/README.md`](../third_party/README.md).
