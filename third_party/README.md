# Third-party patched sources

## `xattr` 0.2.3

- Upstream: <https://crates.io/crates/xattr/0.2.3> (MIT OR Apache-2.0).
- Why: GPUI 0.2.2 depends on `zed-async-tar`, which depends on `xattr 0.2.3`.
  Current `libc` releases (>= 0.2.182, required by other GPUI dependencies)
  no longer export `libc::ENOATTR` on Linux, so the crate fails to compile.
- Patch: `src/sys/mod.rs` defines `ENOATTR` as `libc::ENODATA` on
  Linux/Android (the value the kernel actually returns) and keeps
  `libc::ENOATTR` on macOS/BSD. The upstream test directory was removed.
  No other change.
- Remove this patch once GPUI no longer depends on `xattr 0.2.x`.
