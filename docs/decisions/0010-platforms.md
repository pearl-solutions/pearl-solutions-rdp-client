# 0010 — Platforms

- Date: 2026-12-01
- Status: accepted

## Decision
Linux x86_64 (Ubuntu 24.04) is the first verified platform: build, unit and
integration tests, RDP end-to-end against a FreeRDP shadow server. Windows 10/11
x64 remains the priority delivery target of `PLAN.md` but is not verified yet:
FreeRDP must be provided (vcpkg or a pinned build) and packaging (MSI/EXE,
signing) is pending. macOS comes later.

## Consequences
Support is announced for Linux only until the other platforms are built and
tested on native runners.
