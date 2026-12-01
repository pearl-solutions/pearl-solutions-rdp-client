# 0004 — RDP frame transport to GPUI

- Date: 2026-12-01
- Status: accepted

## Decision
FreeRDP's software GDI decodes into its primary buffer (BGRA32). In `EndPaint`
the engine copies only the invalid rectangle into a shared `FrameBuffer`
(allocated once per desktop size) and raises a coalescing `RenderSignal`. The
UI, only when the session is visible, copies the buffer into a GPUI
`RenderImage` (GPUI expects BGRA) and releases the previous texture with
`Window::drop_image`.

## Consequences
At most one copy on the RDP thread (dirty area) and one on the UI thread per
rendered change; no unbounded frame queue; hidden sessions cost no UI work.

## Risks
Full-frame upload per change on large desktops; a GPU texture update path
should be measured and considered later (benchmarks first).
