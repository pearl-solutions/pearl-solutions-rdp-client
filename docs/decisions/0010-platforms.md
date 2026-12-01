# 0010 — Platforms

- Date: 2026-12-01
- Status: accepted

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
