# 0002 — FreeRDP integration

- Date: 2026-12-01
- Status: accepted (default channel options amended by ADR 0017; see the
  notes below)

## Context
RDP requires a mature implementation (NLA/CredSSP, TLS, codecs). `PLAN.md`
selects FreeRDP behind a dedicated FFI crate.

## Options
1. Hand-written declarations of the FreeRDP structures.
2. bindgen at build time against the installed headers.
3. A Rust RDP implementation (IronRDP) — excluded by the plan.

## Decision
FreeRDP 3 (≥ 3.10 enforced, verified 3.32.2), found with pkg-config. `rdp-ffi` generates
bindings with bindgen from the installed headers (allowlisted symbols only, with
layout tests) and exposes a RAII `RdpClient`. Only the public client API is
used (`freerdp_client_context_new`, settings setters, `freerdp_connect`, event
handles, GDI, input). No FreeRDP call happens outside `rdp-ffi`.

Security settings are forced: NLA/TLS only, certificate validation on, no
auto-accept, device redirection (drives, printers, smart cards, ports,
WebAuthn, microphone) always off, no auto-reconnect, a private configuration
directory, FreeRDP console logs off. Since ADR 0012, the graphics pipeline,
audio playback and a text-only clipboard can be enabled per profile (all off
by default; *note 2026-12-20: since ADR 0017 new profiles have them on,
  imported profiles still off*); the channel loader is wrapped so that a connection whose loaded
channels do not match that policy is refused before any network traffic.

## Consequences
Struct layouts always match the installed library. Building requires FreeRDP
development files and libclang. Without opt-in options, dynamic channels are
limited to Display Control for dynamic resolution (ADR 0011) and the classic
bitmap update path is used. The opt-in channels and their threading are
described in ADR 0012.

## Risks
FreeRDP API/ABI changes between 3.x releases; packaging must ship FreeRDP on
Windows/macOS (not done yet).

*Note (2026-12-20):* since 1.0.0 the Windows archive ships the FreeRDP,
WinPR and OpenSSL DLLs built by vcpkg (ADR 0015). The macOS archive still
links Homebrew's FreeRDP, which the user installs (`brew install freerdp`);
`scripts/package-macos.sh --bundle-dylibs` can bundle it but the release
job does not use it. Linux archives use the distribution's FreeRDP 3.
