# 0010 — Platforms

- Date: 2026-12-01
- Status: accepted, partly superseded (see the note at the end)

## Decision
Linux x86_64 (Ubuntu 24.04) is the first verified platform: build, unit and
integration tests, RDP end-to-end against a FreeRDP shadow server. Windows 10/11
x64 remains the priority delivery target of `PLAN.md`. A debug build with
FreeRDP 3.32.2 from vcpkg compiles, passes the unit tests and starts on
Windows 11 (`docs/BUILDING.md`). Connections to real servers and packaging
(MSI/EXE, signing, shipping the FreeRDP DLLs) are not verified yet. macOS
comes later.

## Consequences
Support is announced for Linux only until the other platforms are built and
tested on native runners.

## Note (2026-12-20)
The statements above describe the state on 2026-12-01 and are kept as
written. Since then:

- Every release since 1.0.0 ships portable archives for Windows 10/11 x64
  (FreeRDP DLLs included), macOS on Apple Silicon (Homebrew FreeRDP needed)
  and Linux x86_64 (Ubuntu 24.04 or newer), built on native GitHub runners
  by the `Package` workflow (ADR 0015). Support is no longer announced for
  Linux only.
- The project owner reports RDP connections and the text clipboard
  working against real servers; this is manual use, not a recorded test
  campaign. What was verified on each platform is listed in `README.md`
  ("Verification status") and `docs/BUILDING.md`.
- Windows on ARM64 and Linux aarch64 archives were added to the workflow
  (ADR 0015 addendum). They have not run on GitHub nor been tried on a
  device yet.
- Still not done: installers (MSI/EXE, `.deb`), code signing and
  notarization, Intel Macs (never tested).
