# 0011 — RDP dynamic resolution

- Date: 2026-12-01
- Status: accepted

## Context
The product decision is that an RDP session adapts to the view that shows it:
resizing the Remote Manager window changes the remote desktop resolution.
ADR 0002 disabled every dynamic channel, so the desktop kept the size stored
in the profile and the view could only scale it down to fit.

## Options
1. Scale the image locally ("smart sizing"). The resolution never changes and
   text becomes blurry.
2. Reconnect with the new size. This interrupts the session on every resize
   and the policy forbids automatic reconnection (ADR 0008).
3. The Display Control Virtual Channel (MS-RDPEDISP). The client sends a
   monitor layout and the server changes its desktop size in the running
   session (Windows 8.1 / Server 2012 R2 and later, and FreeRDP-based
   servers that implement it).

## Decision
Option 3, with option 1 as the fallback.

- `rdp-ffi` enables `SupportDynamicChannels`, `SupportDisplayControl` and
  `DesktopResize`. FreeRDP then loads the `drdynvc` static channel and the
  `disp` dynamic channel. GFX, audio and the clipboard are opt-in per profile
  since ADR 0012 (on for new profiles since ADR 0017); device redirection stays disabled.
- FreeRDP announces the channel (`ChannelConnected`) and the server
  capabilities (`DisplayControlCaps`). When this ADR was written that
  happened on FreeRDP's internal `drdynvc` thread; since ADR 0012 the
  dynamic channels are synchronous and these callbacks run on the engine
  thread. The code stays correct in both modes: the callbacks only update a
  `DisplayControl` value. That value is shared through
  an `Arc`, protected by a mutex and an atomic flag, and outlives the native
  context. A layout is sent from the engine thread only after the server
  announced its capabilities, with the channel mutex held.
- The RDP view reports its size in device pixels and its scale factor
  (`EngineCommand::RdpResize`). The engine keeps only the latest request
  (single slot, no queue) and sends it after it has been stable for 300 ms.
  The request is normalized to the ranges the protocol accepts: each side in
  200–8192, an even width, and a scale factor of 100–500 %.
- The server answers with a deactivation/reactivation. The existing
  `DesktopResize` callback resizes the GDI surface and the shared frame.
- The profile width and height are the initial desktop size. Servers without
  the channel keep that size, and the view scales the image down to fit.

## Consequences
The channel sends only the requested layout (size, scale factor and a
physical size derived from 96 DPI). It exposes no local resource. The
session continues during resizes. Each accepted resize costs one full-frame
redraw by the server.

## Risks
- Callbacks on a FreeRDP-owned thread break the "single thread" rule of ADR
  0003 for this channel only. The shared state is limited to what the mutex
  and the atomic flag protect.
- A server that closes the channel while a layout is being sent waits on the
  channel mutex for the duration of that call.
- Not verified against a Windows server yet. FreeRDP's shadow server does not
  implement MS-RDPEDISP, so the end-to-end tests cover only the fallback.
