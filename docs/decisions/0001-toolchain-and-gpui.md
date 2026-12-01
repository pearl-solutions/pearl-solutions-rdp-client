# 0001 — Toolchain and GPUI version

- Date: 2026-12-01
- Status: accepted

## Context
`PLAN.md` selects Rust stable and GPUI. GPUI is published on crates.io
(0.2.2) in addition to the Zed repository.

## Options
1. GPUI from the Zed git repository (moving target, large checkout).
2. GPUI 0.2.2 from crates.io.

## Decision
Use GPUI 0.2.2 from crates.io, Rust stable (edition 2024, MSRV 1.89, tested
1.97). `xattr 0.2.3`, a transitive dependency, is patched locally because it no
longer compiles against current `libc` on Linux (`third_party/README.md`).

## Consequences
Reproducible builds through `Cargo.lock`; GPUI API changes are adopted
deliberately. The local patch must be removed when GPUI drops `xattr 0.2`.

## Risks
GPUI's crates.io releases lag behind Zed; documentation is sparse. On-screen
rendering could not be verified on Xvfb/llvmpipe (GPUI's own examples render
black there); views are covered by GPUI's headless test platform.
