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
| suppaftp (`pearl-ftp-engine`) | 13.1 | MIT OR Apache-2.0 | FTP/FTPS client over Tokio (ADR 0022); default features off, `tokio-rustls-aws-lc-rs` only, so rustls and aws-lc are the ones already in the graph. New transitive crates: `jiff` (Unlicense OR MIT) and `lazy-regex` (MIT), used by its listing parser, and `portable-atomic` (Apache-2.0 OR MIT). It logs commands and replies through `log` at debug level; the application caps it to errors |
| rustls-platform-verifier (`pearl-ftp-engine`) | 0.7 | MIT OR Apache-2.0 | Operating system certificate verification for FTPS; already in the graph through `reqwest` in the updater |
| x509-cert (`pearl-ftp-engine`) | 0.3 | Apache-2.0 OR MIT | Names (common name, subject, issuer) of an FTPS certificate shown in the trust prompt; default features off. New transitive crates: `der_derive` (Apache-2.0 OR MIT), `flagset` (Apache-2.0); `der`, `spki` and `const-oid` were already in the graph |
| sha2 (`pearl-ftp-engine`) | 0.10 | MIT OR Apache-2.0 | SHA-256 fingerprint of FTPS certificates (known-hosts format); already in the graph |
| rcgen (dev, `pearl-ftp-engine` tests) | 0.14 | MIT OR Apache-2.0 | Test certificate authority and server certificates for the in-process FTPS test server; never shipped. Pulls `x509-parser`, `asn1-rs`, `der-parser`, `oid-registry`, `rusticata-macros`, `yasna` (MIT OR Apache-2.0) and `synstructure` (MIT) for tests only |
| argon2 / aes-gcm / getrandom (`pearl-application`) | 0.6 / 0.11 / 0.4 | MIT OR Apache-2.0 | Encrypted connection archives (ADR 0023): Argon2id key derivation, AES-256-GCM, random salt and nonce; all already in the graph through `russh` |
| polling / libc (`pearl-local-engine`) | 3 / 0.2 | Apache-2.0 OR MIT / MIT OR Apache-2.0 | Waiting on the local terminal's PTY and child exit; PTY resize and signals on Unix (ADR 0025). Both already in the graph through `alacritty_terminal` |
| futures (dev, `pearl-application`, `pearl-ssh-engine` tests) | 0.3 | MIT OR Apache-2.0 | Test helpers; already in the graph |
| image (`pearl-ui`) | 0.25 | MIT OR Apache-2.0 | RDP frames and cursor images handed to GPUI; default features off; already in the graph through GPUI |
| unicode-segmentation (`pearl-ui`) | 1.12 | MIT OR Apache-2.0 | Grapheme boundaries in text fields; already in the graph through GPUI's text stack (cosmic-text) on Linux |
| sys-locale (`pearl-ui`) | 0.3 | MIT OR Apache-2.0 | The operating system's preferred languages, for the interface language (a macOS app started from the Finder has no `LANG`). Already in the graph through GPUI's text stack (cosmic-text) on Linux; its only dependency is `libc` |
| rand (dev, `pearl-ui`, `pearl-application`, `pearl-ssh-engine` tests) | 0.10 | MIT OR Apache-2.0 | Random keys in tests; never shipped |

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
