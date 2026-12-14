# Dependencies and licences

The project is MIT-licensed. Every dependency must be compatible with
distributing an MIT application; `cargo deny check` enforces the allowed
licence list (`deny.toml`) and the RustSec advisories in CI.

## Main Rust dependencies

| Crate | Version | Licence | Purpose |
|---|---|---|---|
| gpui | 0.2.2 | Apache-2.0 | User interface |
| tokio / tokio-util | 1.x / 0.7 | MIT | Async runtime |
| russh | 0.65 | Apache-2.0 | SSH client (aws-lc-rs crypto backend) |
| russh-sftp | 2.x | Apache-2.0 | SFTP client (compatible with the russh version: russh's own tests use russh-sftp 2.x; the crate only needs a byte stream) |
| alacritty_terminal | 0.26 | Apache-2.0 | Terminal emulation |
| rusqlite (bundled SQLite ≥ 3.54) | 0.43 | MIT (SQLite: public domain) | Storage |
| keyring | 3.6 | MIT OR Apache-2.0 | OS credential store |
| zeroize | 1.x | Apache-2.0 OR MIT | Secret wiping |
| serde / serde_json / toml | 1.x / 1.x / 0.9 | MIT OR Apache-2.0 | Serialization |
| thiserror / anyhow | 2.x / 1.x | MIT OR Apache-2.0 | Errors |
| tracing / tracing-subscriber / tracing-appender | 0.1 / 0.3 / 0.2 | MIT | Logging |
| uuid / time | 1.x / 0.3 | MIT OR Apache-2.0 | Identifiers, timestamps |
| directories | 6 | MIT OR Apache-2.0 | Platform directories |
| bindgen / pkg-config (build) | 0.72 / 0.3 | BSD-3-Clause / MIT OR Apache-2.0 | FreeRDP bindings |
| embed-resource (build, `pearl-solutions-remote-client`) | 3 | MIT | Windows icon and version resources; already in the graph through GPUI (its manifest) |
| time (build, `pearl-solutions-remote-client`) | 0.3 | MIT OR Apache-2.0 | Build date shown in the About dialog; already a runtime dependency of other crates |
| windows-sys (Windows, `pearl-platform`) | 0.61 | MIT OR Apache-2.0 | File lists on the clipboard (`CF_HDROP`), custom cursors (ADR 0019); already in the graph through GPUI |
| raw-window-handle (`pearl-platform`) | 0.6 | MIT OR Apache-2.0 OR Zlib | Window handle of a GPUI window, for custom cursors (ADR 0019); already in the graph through GPUI |
| objc2 / objc2-foundation / objc2-app-kit (macOS, `pearl-platform`) | 0.6 / 0.3 / 0.3 | MIT / MIT / Zlib OR Apache-2.0 OR MIT | File URLs on the pasteboard; already in the graph through GPUI |
| reqwest (`pearl-updater`) | 0.13 | MIT OR Apache-2.0 | HTTPS requests to GitHub Releases (ADR 0018); rustls with aws-lc-rs and `rustls-platform-verifier` (system certificate store). hyper, rustls and aws-lc were already in the graph. Its Android/wasm32-only dependencies (`jni`, `webpki-root-certs`, CDLA-Permissive-2.0, exception in `deny.toml`) are never built for the shipped platforms |
| zip (`pearl-updater`) | 9 | MIT | Windows and macOS release archives; deflate only (`flate2` with zlib-rs, already in the graph) |
| tar / flate2 (`pearl-updater`) | 0.4 / 1 | MIT OR Apache-2.0 | Linux release archives; `tar` without its `xattr` feature |
| semver / sha2 (`pearl-updater`) | 1 / 0.10 | MIT OR Apache-2.0 | Release versions; archive checksums (both already in the graph) |

`Cargo.lock` is committed and pins every transitive version.

## Native libraries

| Library | Version | Licence | Notes |
|---|---|---|---|
| FreeRDP / WinPR | ≥ 3.10 (verified 3.32.2, 3.34.0) | Apache-2.0 | Linked dynamically from the system on Linux. Packaging must ship or depend on it and include its licence and NOTICE. FreeRDP itself depends on OpenSSL (Apache-2.0 for OpenSSL 3). |
| SQLite | bundled by rusqlite | Public domain | Statically compiled |
| aws-lc (via aws-lc-rs) | bundled | ISC, Apache-2.0, MIT, BSD-3-Clause (see the aws-lc-sys `license` field) | Statically compiled cryptography for russh |
| libdbus (Linux) | system | AFL-2.1 OR GPL-2.0-or-later | Dynamically linked by the Secret Service backend |

## Patched sources

- `third_party/xattr` — `xattr` 0.2.3 (MIT OR Apache-2.0) with a one-line
  Linux constant fix; see `third_party/README.md`.

## Policy

- Add a dependency only with a clear technical reason; record it here when it
  affects distribution.
- Run `cargo deny check` (licences, advisories, sources) when changing
  dependencies.
- Verify `russh` / `russh-sftp` compatibility before upgrading either.
