# 0019 — Remote mouse cursor

- Date: 2026-12-14
- Status: accepted

## Context
The local arrow was always shown over an RDP session: no text cursor, no
resize arrows, and two cursors when the remote application hides its own.
The server sends every cursor (shape or "hidden"), but FreeRDP's pointer
callbacks were not registered. GPUI 0.2.2 only offers the system cursors: on
Windows its window procedure calls `SetCursor` with its own cursor on every
`WM_SETCURSOR`.

## Options
1. Map the remote cursor to the nearest system cursor. The protocol sends
   images, not names; guessing is unreliable.
2. Hide the local cursor and paint the image at the pointer. Works everywhere
   but the cursor then follows the frame rate and each mouse move redraws.
3. A native cursor. No latency and no redraw, but needs platform code.

## Decision
Option 3 on Windows, option 2 on Linux. macOS keeps the local arrow for now.

- **Conversion** (`rdp-ffi::pointer`). An `rdpPointer` prototype is
  registered after the GDI is created. FreeRDP's cache owns the objects and
  their masks; `New` converts the masks once with
  `freerdp_image_copy_from_pointer_data` and `Free` releases only the
  converted image. Server data is untrusted: each side is limited to 384 px,
  the mask lengths are checked, and a cursor that cannot be converted is
  shown as the arrow. These callbacks always report success, because a
  failure would end the session. `SetPosition` is ignored: the server never
  moves the local mouse.
- **Transport.** The cursor is stored in the shared `FrameBuffer`
  (`RemoteCursor`: default, hidden or a validated image). A change raises the
  same `RenderSignal` as a frame but keeps the frame generation, so the
  desktop texture is not uploaded again. It is reset when a connection
  starts and ends.
- **Windows** (`platform::window_cursor`). The image becomes an `HCURSOR`
  (destroyed when dropped, after it was replaced). A window subclass answers
  `WM_SETCURSOR` before GPUI, only for the client area, inside the remote
  image and while GPUI reports that nothing is drawn above it (menu, dialog,
  banner). Every other message goes to GPUI. The area belongs to the frame
  that drew the view: it disappears when the next frame does not draw it.
  The subclass follows the view to another window and removes itself when the
  window closes. It is installed with the first remote cursor.
  Finding the window under the pointer sends it a hit test, which the
  subclass answers itself: GPUI cannot handle it in the middle of an update.
  A window without a subclass (no remote cursor yet) under the pointer still
  passes it to GPUI, which only logs an error.
- **Linux.** `CursorStyle::None` over the image and the cursor painted at the
  pointer, scaled like the desktop. The view is redrawn on mouse moves only
  while such a cursor is shown.
- **macOS.** Nothing changes: GPUI 0.2.2 implements `CursorStyle::None` with
  `setHiddenUntilMouseMoves`, so the arrow comes back at each move and would
  be drawn over the remote cursor. Showing it needs an `NSCursor` guard (or a
  native cursor) in `pearl-platform`.

The frame also counts connections. The view uses it to send its size again
after a reconnect (the desktop otherwise stayed at the profile's size).

## Consequences
- The native cursor keeps its pixel size when the desktop is scaled down.
- Pixels that invert the screen (the classic text cursor) become FreeRDP's
  black and white checkerboard, as in FreeRDP's other clients. They stay
  visible on any background but do not look exactly like the local cursor.
- `raw-window-handle` becomes a direct dependency of `pearl-platform` (it
  was already in the graph through GPUI).

## Risks
- The subclass relies on GPUI running its window on the thread that renders,
  and on `WM_SETCURSOR`; check both when GPUI is upgraded.
- Not verified yet against a real server, nor on macOS and Linux. The shadow
  server of `scripts/rdp-shadow-test.sh` sends cursors on X11 (24 bpp only),
  but the end-to-end tests do not check them.
