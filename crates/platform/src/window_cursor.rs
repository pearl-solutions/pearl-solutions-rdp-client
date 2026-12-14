//! Custom mouse cursors over a part of a window (ADR 0019).
//!
//! GPUI only offers the system cursors. On Windows its window procedure
//! calls `SetCursor` with its own cursor on every `WM_SETCURSOR`, so a
//! custom cursor needs to answer that message first. [`WindowCursor`] does it
//! with a window subclass that only looks at `WM_SETCURSOR`, and only while
//! the pointer is in the client area, inside the [`CursorArea`] and the area
//! is active (the caller knows what is drawn above it). Everything else goes
//! to GPUI untouched.
//!
//! Supported: Windows. Elsewhere [`WindowCursor::attach`] returns `None` and
//! the caller draws the cursor itself.
//!
//! Every type here belongs to the UI thread (none is `Send`).

use std::rc::Rc;

use raw_window_handle::HasWindowHandle;

/// Largest accepted cursor side in pixels.
const MAX_DIMENSION: u32 = 512;

/// A cursor image owned by the system, destroyed when dropped.
pub struct NativeCursor(imp::Cursor);

impl NativeCursor {
    /// Creates a cursor from tightly packed, top-down, straight-alpha BGRA
    /// rows. `None` when the platform does not support it, when the size is
    /// empty or too large, when the hotspot is outside the image or when the
    /// system refuses it.
    pub fn from_bgra(width: u32, height: u32, hotspot: (u32, u32), pixels: &[u8]) -> Option<Self> {
        let valid = 1..=MAX_DIMENSION;
        if !valid.contains(&width)
            || !valid.contains(&height)
            || hotspot.0 >= width
            || hotspot.1 >= height
            || pixels.len() != width as usize * height as usize * 4
        {
            return None;
        }
        imp::Cursor::new(width, height, hotspot, pixels).map(Self)
    }
}

/// What to show over the area.
#[derive(Clone, Default)]
pub enum CursorShape {
    /// The cursor GPUI chose (the normal arrow unless an element asked for
    /// another one).
    #[default]
    Default,
    /// No cursor.
    Hidden,
    /// A custom image.
    Image(Rc<NativeCursor>),
}

/// A rectangle in device pixels, relative to the window's client area.
/// `right` and `bottom` are excluded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeviceRect {
    /// Left edge.
    pub left: i32,
    /// Top edge.
    pub top: i32,
    /// Right edge, excluded.
    pub right: i32,
    /// Bottom edge, excluded.
    pub bottom: i32,
}

/// Shows a custom cursor over a part of one window. Several can be attached
/// to the same window. Dropping it, or closing the window, gives the cursor
/// back to GPUI.
pub struct WindowCursor(imp::Window);

impl WindowCursor {
    /// Attaches to `window`, which must belong to the current thread. `None`
    /// when the platform does not support it or when attaching failed.
    pub fn attach(window: &dyn HasWindowHandle) -> Option<Self> {
        imp::Window::attach(window).map(Self)
    }

    /// Changes the cursor. Visible at once if the pointer is over the area.
    pub fn set_shape(&self, shape: CursorShape) {
        self.0.set_shape(shape);
    }

    /// Declares the area, replacing the previous one. `active` tells whether
    /// the pointer, if it is inside, is really over it (nothing drawn above).
    /// The area exists until the returned guard is dropped.
    #[must_use]
    pub fn cover(&self, area: DeviceRect, active: bool) -> CursorArea {
        CursorArea(self.0.cover(area, active))
    }
}

/// The area of a [`WindowCursor`]. Dropping it removes the area, unless a
/// newer one replaced it meanwhile.
pub struct CursorArea(imp::Area);

impl CursorArea {
    /// See [`WindowCursor::cover`]. No effect once the area was replaced.
    pub fn set_active(&self, active: bool) {
        self.0.set_active(active);
    }
}

#[cfg(windows)]
mod imp {
    use std::cell::{Cell, RefCell};
    use std::ffi::c_void;
    use std::ptr;
    use std::rc::Rc;

    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
    use windows_sys::Win32::Graphics::Gdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateBitmap, CreateDIBSection, DIB_RGB_COLORS, DeleteObject,
        HBITMAP, ScreenToClient,
    };
    use windows_sys::Win32::System::Threading::GetCurrentThreadId;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetCapture, IsWindowEnabled};
    use windows_sys::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateIconIndirect, DestroyCursor, GetCursor, GetCursorPos, GetWindowThreadProcessId, HCURSOR,
        HTCLIENT, ICONINFO, IDC_ARROW, LoadCursorW, PostMessageW, SetCursor, WM_MOUSEMOVE, WM_NCDESTROY,
        WM_NCHITTEST, WM_SETCURSOR, WindowFromPoint,
    };

    use super::{CursorShape, DeviceRect};

    thread_local! {
        /// A hit test sent by `State::has_pointer` is in progress.
        static PROBING: Cell<bool> = const { Cell::new(false) };
    }

    /// The shared system arrow (never destroyed).
    fn arrow() -> HCURSOR {
        // SAFETY: loads a predefined system cursor; null on failure.
        unsafe { LoadCursorW(ptr::null_mut(), IDC_ARROW) }
    }

    /// A GDI bitmap, deleted when dropped.
    struct Bitmap(HBITMAP);

    impl Drop for Bitmap {
        fn drop(&mut self) {
            // SAFETY: created by this module, not selected in any device
            // context and deleted once.
            unsafe { DeleteObject(self.0) };
        }
    }

    /// 32-bit colour bitmap with alpha. Fully transparent pixels are zeroed:
    /// when no pixel has any alpha, Windows ignores the alpha channel and
    /// combines the colours with the screen according to the mask.
    fn colour_bitmap(width: i32, height: i32, pixels: &[u8]) -> Option<Bitmap> {
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                // Negative: top-down rows.
                biHeight: -height,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut c_void = ptr::null_mut();
        // SAFETY: `info` is a valid header without colour table and `bits`
        // receives the address of the pixels.
        let bitmap = unsafe {
            CreateDIBSection(
                ptr::null_mut(),
                &info,
                DIB_RGB_COLORS,
                &mut bits,
                ptr::null_mut(),
                0,
            )
        };
        if bitmap.is_null() {
            return None;
        }
        let bitmap = Bitmap(bitmap);
        if bits.is_null() {
            return None;
        }
        // SAFETY: the section holds `width * height` 32-bit pixels, which is
        // the length of `pixels` (checked by `NativeCursor::from_bgra`), and
        // lives as long as `bitmap`.
        let target = unsafe { std::slice::from_raw_parts_mut(bits.cast::<u8>(), pixels.len()) };
        let (target, pixels) = (target.as_chunks_mut::<4>().0, pixels.as_chunks::<4>().0);
        for (to, from) in target.iter_mut().zip(pixels) {
            *to = if from[3] == 0 { [0; 4] } else { *from };
        }
        Some(bitmap)
    }

    /// Monochrome AND mask: set where the cursor is fully transparent. Only
    /// used by Windows when no pixel has any alpha.
    fn mask_bitmap(width: i32, height: i32, pixels: &[u8]) -> Option<Bitmap> {
        // Rows are padded to 16 bits.
        let stride = (width as usize).div_ceil(16) * 2;
        let mut bits = vec![0u8; stride * height as usize];
        for (index, pixel) in pixels.as_chunks::<4>().0.iter().enumerate() {
            let (x, y) = (index % width as usize, index / width as usize);
            if pixel[3] == 0 {
                bits[y * stride + x / 8] |= 0x80 >> (x % 8);
            }
        }
        // SAFETY: `bits` holds `height` rows of `stride` bytes, the layout
        // of a 1-bit bitmap of this size; GDI copies them.
        let bitmap = unsafe { CreateBitmap(width, height, 1, 1, bits.as_ptr().cast()) };
        (!bitmap.is_null()).then_some(Bitmap(bitmap))
    }

    pub(super) struct Cursor(HCURSOR);

    impl Cursor {
        pub(super) fn new(width: u32, height: u32, hotspot: (u32, u32), pixels: &[u8]) -> Option<Self> {
            let (width, height) = (i32::try_from(width).ok()?, i32::try_from(height).ok()?);
            let colour = colour_bitmap(width, height, pixels)?;
            let mask = mask_bitmap(width, height, pixels)?;
            let info = ICONINFO {
                fIcon: 0,
                xHotspot: hotspot.0,
                yHotspot: hotspot.1,
                hbmMask: mask.0,
                hbmColor: colour.0,
            };
            // SAFETY: both bitmaps are valid and have the same size; the
            // system copies them.
            let cursor = unsafe { CreateIconIndirect(&info) };
            (!cursor.is_null()).then_some(Self(cursor))
        }
    }

    impl Drop for Cursor {
        fn drop(&mut self) {
            // SAFETY: the cursor was created by `new` and is destroyed once,
            // on the UI thread. A cursor in use must not be destroyed, so
            // the arrow replaces it first if it is still the current one.
            unsafe {
                if GetCursor() == self.0 {
                    SetCursor(arrow());
                }
                DestroyCursor(self.0);
            }
        }
    }

    #[derive(Default)]
    struct Overlay {
        shape: CursorShape,
        area: Option<DeviceRect>,
        active: bool,
        /// Number of the newest area; older guards have no effect.
        newest: u64,
    }

    impl Overlay {
        /// Cursor to show at a point of the client area, if it is ours.
        fn cursor_at(&self, point: POINT) -> Option<HCURSOR> {
            let area = self.area.filter(|_| self.active)?;
            let inside =
                (area.left..area.right).contains(&point.x) && (area.top..area.bottom).contains(&point.y);
            match &self.shape {
                _ if !inside => None,
                CursorShape::Default => None,
                CursorShape::Hidden => Some(ptr::null_mut()),
                CursorShape::Image(cursor) => Some(cursor.0.0),
            }
        }
    }

    /// State shared between the handle, the area guards and the subclass.
    struct State {
        hwnd: HWND,
        /// The reference to this state owned by the subclass, from
        /// `Rc::into_raw`. Null when the subclass is not installed.
        subclass: Cell<*const State>,
        /// The current cursor was set by us.
        shown: Cell<bool>,
        overlay: RefCell<Overlay>,
    }

    impl State {
        /// The window is alive while the subclass is installed: it removes
        /// itself when the window is destroyed.
        fn installed(&self) -> bool {
            !self.subclass.get().is_null()
        }

        /// Our cursor for the pointer's position now.
        fn cursor_under_pointer(&self) -> Option<HCURSOR> {
            let mut point = POINT { x: 0, y: 0 };
            // SAFETY: `point` is a valid output; the window is alive while
            // the subclass is installed (checked by the callers).
            if unsafe { GetCursorPos(&mut point) == 0 || ScreenToClient(self.hwnd, &mut point) == 0 } {
                return None;
            }
            self.overlay.try_borrow().ok()?.cursor_at(point)
        }

        /// Whether the pointer is over this window, or captured by it (a
        /// drag: Windows then sends no `WM_SETCURSOR`).
        fn has_pointer(&self) -> bool {
            let mut point = POINT { x: 0, y: 0 };
            // SAFETY: plain queries; `point` is a valid output.
            unsafe {
                if GetCursorPos(&mut point) == 0 {
                    return false;
                }
                if GetCapture() == self.hwnd {
                    return true;
                }
            }
            PROBING.set(true);
            // SAFETY: this sends `WM_NCHITTEST` to the window under the
            // pointer if it belongs to this thread. Subclassed windows answer
            // it themselves while `PROBING` is set. GPUI's handler runs for
            // another window of the application; GPUI is in the middle of an
            // update, which it detects and logs as an error without any other
            // effect. No borrow of this module is held.
            let window = unsafe { WindowFromPoint(point) };
            PROBING.set(false);
            window == self.hwnd
        }

        /// Applies a change without waiting for the mouse to move.
        fn refresh(&self) {
            if !self.installed() || !self.has_pointer() {
                return;
            }
            // SAFETY: the window is alive (see `installed`) and belongs to
            // this thread. The cursor handle is valid: the overlay owns it.
            unsafe {
                if IsWindowEnabled(self.hwnd) == 0 {
                    return;
                }
                if let Some(cursor) = self.cursor_under_pointer() {
                    self.shown.set(true);
                    SetCursor(cursor);
                } else if self.shown.replace(false) {
                    // Let GPUI choose its cursor again. Posted, not sent:
                    // this runs inside GPUI's own message handling.
                    let hit = HTCLIENT as LPARAM | ((WM_MOUSEMOVE as LPARAM) << 16);
                    PostMessageW(self.hwnd, WM_SETCURSOR, self.hwnd as WPARAM, hit);
                }
            }
        }

        /// Removes the subclass and releases its reference to `self`.
        fn uninstall(&self) {
            let reference = self.subclass.get();
            if reference.is_null() {
                return;
            }
            // SAFETY: the window is alive and belongs to this thread; the
            // pair (procedure, id) is the one given to `SetWindowSubclass`.
            if unsafe { RemoveWindowSubclass(self.hwnd, Some(subclass_proc), reference as usize) } != 0 {
                self.subclass.set(ptr::null());
                // SAFETY: `attach` gave this reference to the subclass, which
                // can no longer use it. The caller holds another one.
                drop(unsafe { Rc::from_raw(reference) });
            }
        }
    }

    /// Window subclass procedure. `data` is the [`State`] given by
    /// [`Window::attach`].
    unsafe extern "system" fn subclass_proc(
        hwnd: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
        _id: usize,
        data: usize,
    ) -> LRESULT {
        match message {
            WM_SETCURSOR if wparam as HWND == hwnd && (lparam as u32 & 0xffff) == HTCLIENT => {
                // SAFETY: the subclass holds a reference to the state while
                // it is installed; nothing below can uninstall it.
                let state = unsafe { &*(data as *const State) };
                // SAFETY: plain query on the window being called.
                let enabled = unsafe { IsWindowEnabled(hwnd) } != 0;
                if let Some(cursor) = state.cursor_under_pointer().filter(|_| enabled) {
                    state.shown.set(true);
                    // SAFETY: the overlay keeps the cursor alive.
                    unsafe { SetCursor(cursor) };
                    // TRUE: handled, GPUI does not replace it.
                    return 1;
                }
                state.shown.set(false);
            }
            // Only the window matters to `has_pointer`, not the part hit.
            WM_NCHITTEST if PROBING.get() => return HTCLIENT as LRESULT,
            WM_NCDESTROY => {
                // SAFETY: as above; the additional reference keeps the state
                // alive while the subclass gives up its own.
                let state = unsafe {
                    Rc::increment_strong_count(data as *const State);
                    Rc::from_raw(data as *const State)
                };
                state.uninstall();
            }
            _ => {}
        }
        // The state is not used from here on: the handlers below may drop
        // the `Window` and the state with it.
        // SAFETY: forwards the message unchanged to the next procedure.
        unsafe { DefSubclassProc(hwnd, message, wparam, lparam) }
    }

    pub(super) struct Window(Rc<State>);

    impl Window {
        pub(super) fn attach(window: &dyn HasWindowHandle) -> Option<Self> {
            let handle = window.window_handle().ok()?;
            let RawWindowHandle::Win32(handle) = handle.as_raw() else {
                return None;
            };
            let hwnd = handle.hwnd.get() as HWND;
            // SAFETY: plain query; `window_handle` guarantees a valid window.
            // Subclassing is only possible from the window's own thread.
            if unsafe { GetWindowThreadProcessId(hwnd, ptr::null_mut()) != GetCurrentThreadId() } {
                return None;
            }
            let state = Rc::new(State {
                hwnd,
                subclass: Cell::new(ptr::null()),
                shown: Cell::new(false),
                overlay: RefCell::default(),
            });
            // The subclass owns a reference, released by `uninstall`.
            let data = Rc::into_raw(Rc::clone(&state));
            // SAFETY: the window is valid and belongs to this thread; the
            // procedure has the expected signature, `data` stays valid until
            // `uninstall` and its address makes the id unique.
            if unsafe { SetWindowSubclass(hwnd, Some(subclass_proc), data as usize, data as usize) } == 0 {
                // SAFETY: the reference was not handed over.
                drop(unsafe { Rc::from_raw(data) });
                return None;
            }
            state.subclass.set(data);
            Some(Self(state))
        }

        pub(super) fn set_shape(&self, shape: CursorShape) {
            let previous = std::mem::replace(&mut self.0.overlay.borrow_mut().shape, shape);
            self.0.refresh();
            // Destroyed only now: normally no longer the current cursor.
            drop(previous);
        }

        pub(super) fn cover(&self, area: DeviceRect, active: bool) -> Area {
            let (number, changed) = {
                let mut overlay = self.0.overlay.borrow_mut();
                let changed = (overlay.area, overlay.active) != (Some(area), active);
                overlay.area = Some(area);
                overlay.active = active;
                overlay.newest += 1;
                (overlay.newest, changed)
            };
            if changed {
                self.0.refresh();
            }
            Area {
                state: Rc::clone(&self.0),
                number,
            }
        }
    }

    impl Drop for Window {
        fn drop(&mut self) {
            self.0.overlay.borrow_mut().area = None;
            self.0.refresh();
            self.0.uninstall();
            // Area guards may keep the state a little longer, not the cursor.
            let shape = std::mem::take(&mut self.0.overlay.borrow_mut().shape);
            drop(shape);
        }
    }

    pub(super) struct Area {
        state: Rc<State>,
        number: u64,
    }

    impl Area {
        pub(super) fn set_active(&self, active: bool) {
            {
                let mut overlay = self.state.overlay.borrow_mut();
                if overlay.newest != self.number || overlay.active == active {
                    return;
                }
                overlay.active = active;
            }
            self.state.refresh();
        }
    }

    impl Drop for Area {
        fn drop(&mut self) {
            {
                let mut overlay = self.state.overlay.borrow_mut();
                if overlay.newest != self.number || overlay.area.is_none() {
                    return;
                }
                overlay.area = None;
            }
            self.state.refresh();
        }
    }

    #[cfg(test)]
    mod tests {
        use std::num::NonZeroIsize;

        use raw_window_handle::{HandleError, Win32WindowHandle, WindowHandle};
        use windows_sys::Win32::System::Threading::{
            GR_GDIOBJECTS, GR_USEROBJECTS, GetCurrentProcess, GetGuiResources,
        };
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, GetIconInfo, HTLEFT, SendMessageW, WS_OVERLAPPED,
        };

        use super::*;
        use crate::window_cursor::{CursorArea, NativeCursor, WindowCursor};

        const EVERYWHERE: DeviceRect = DeviceRect {
            left: i32::MIN,
            top: i32::MIN,
            right: i32::MAX,
            bottom: i32::MAX,
        };

        fn cursor(width: u32, height: u32) -> Rc<NativeCursor> {
            let pixels = vec![200u8; (width * height * 4) as usize];
            Rc::new(NativeCursor::from_bgra(width, height, (1, 2), &pixels).expect("cursor"))
        }

        /// A hidden top-level window of a system class.
        struct TestWindow(HWND);

        impl TestWindow {
            fn new() -> Self {
                let class: Vec<u16> = "STATIC\0".encode_utf16().collect();
                // SAFETY: a predefined class; the window is never shown.
                let hwnd = unsafe {
                    CreateWindowExW(
                        0,
                        class.as_ptr(),
                        ptr::null(),
                        WS_OVERLAPPED,
                        0,
                        0,
                        100,
                        100,
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null(),
                    )
                };
                assert!(!hwnd.is_null());
                Self(hwnd)
            }

            fn destroy(&self) {
                // SAFETY: created by this thread.
                assert_ne!(unsafe { DestroyWindow(self.0) }, 0);
            }

            fn set_cursor_message(&self, hit: u32) -> LRESULT {
                // SAFETY: the window is alive and belongs to this thread.
                unsafe {
                    let hit = hit as LPARAM | ((WM_MOUSEMOVE as LPARAM) << 16);
                    SendMessageW(self.0, WM_SETCURSOR, self.0 as WPARAM, hit)
                }
            }
        }

        impl HasWindowHandle for TestWindow {
            fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
                let hwnd = NonZeroIsize::new(self.0 as isize).ok_or(HandleError::Unavailable)?;
                // SAFETY: the window is alive in these tests when attaching.
                Ok(unsafe { WindowHandle::borrow_raw(Win32WindowHandle::new(hwnd).into()) })
            }
        }

        fn current() -> HCURSOR {
            // SAFETY: plain query of this thread's cursor.
            unsafe { GetCursor() }
        }

        #[test]
        fn cursors_are_created_with_their_hotspot() {
            for (width, height) in [(3, 3), (32, 32), (48, 96), (384, 384)] {
                let cursor = cursor(width, height);
                let mut info = ICONINFO::default();
                // SAFETY: valid cursor and output; the bitmaps returned are
                // ours and deleted by `Bitmap`.
                assert_ne!(unsafe { GetIconInfo(cursor.0.0, &mut info) }, 0);
                let _bitmaps = (Bitmap(info.hbmMask), Bitmap(info.hbmColor));
                assert_eq!((info.fIcon, info.xHotspot, info.yHotspot), (0, 1, 2));
                assert!(!info.hbmColor.is_null());
            }
        }

        #[test]
        fn dropped_cursors_release_their_resources() {
            // SAFETY: plain queries on the current process.
            let count = |kind| unsafe { GetGuiResources(GetCurrentProcess(), kind) };
            let before = (count(GR_USEROBJECTS), count(GR_GDIOBJECTS));
            for _ in 0..500 {
                drop(cursor(16, 16));
            }
            let after = (count(GR_USEROBJECTS), count(GR_GDIOBJECTS));
            // Other tests run in parallel and hold a few objects.
            assert!(
                after.0 < before.0 + 100 && after.1 < before.1 + 100,
                "{before:?} -> {after:?}"
            );
        }

        #[test]
        fn a_current_cursor_is_replaced_before_it_is_destroyed() {
            let cursor = cursor(8, 8);
            let handle = cursor.0.0;
            // SAFETY: valid cursor.
            unsafe { SetCursor(handle) };
            assert_eq!(current(), handle);
            drop(cursor);
            assert_eq!(current(), arrow());
        }

        #[test]
        fn the_cursor_is_ours_only_over_the_active_area() {
            let window = TestWindow::new();
            let overlay = WindowCursor::attach(&window).expect("attached");
            let image = cursor(8, 8);
            overlay.set_shape(CursorShape::Image(Rc::clone(&image)));
            // No area yet: the window's own procedure answers.
            window.set_cursor_message(HTCLIENT);
            assert_ne!(current(), image.0.0);

            let area = overlay.cover(EVERYWHERE, true);
            assert_eq!(window.set_cursor_message(HTCLIENT), 1);
            assert_eq!(current(), image.0.0);
            overlay.set_shape(CursorShape::Hidden);
            assert_eq!(window.set_cursor_message(HTCLIENT), 1);
            assert!(current().is_null());
            overlay.set_shape(CursorShape::Default);
            // SAFETY: valid cursor.
            unsafe { SetCursor(image.0.0) };
            window.set_cursor_message(HTCLIENT);
            assert!(!overlay.0.0.shown.get(), "left to the window");

            // Borders, something above the area, or the pointer elsewhere.
            overlay.set_shape(CursorShape::Image(Rc::clone(&image)));
            window.set_cursor_message(HTLEFT);
            assert_ne!(current(), image.0.0);
            window.set_cursor_message(HTCLIENT);
            assert_eq!(current(), image.0.0);
            area.set_active(false);
            window.set_cursor_message(HTCLIENT);
            assert_ne!(current(), image.0.0);
            let empty = DeviceRect {
                right: i32::MIN,
                ..EVERYWHERE
            };
            let moved = overlay.cover(empty, true);
            window.set_cursor_message(HTCLIENT);
            assert_ne!(current(), image.0.0);
            drop(moved);
            drop(overlay);
            window.destroy();
        }

        #[test]
        fn hit_tests_of_the_module_do_not_reach_the_window() {
            let window = TestWindow::new();
            let overlay = WindowCursor::attach(&window).expect("attached");
            // Far outside the window: its own procedure answers "nowhere".
            let point = -30_000i16 as u16 as LPARAM;
            // SAFETY: the window is alive and belongs to this thread.
            let hit_test = || unsafe { SendMessageW(window.0, WM_NCHITTEST, 0, point << 16 | point) };
            assert_ne!(hit_test(), HTCLIENT as LRESULT);
            PROBING.set(true);
            assert_eq!(hit_test(), HTCLIENT as LRESULT);
            PROBING.set(false);
            overlay.set_shape(CursorShape::Hidden);
            assert!(!PROBING.get());
            assert_ne!(hit_test(), HTCLIENT as LRESULT);
            drop(overlay);
            window.destroy();
        }

        #[test]
        fn an_area_replaced_by_a_newer_one_has_no_effect() {
            let window = TestWindow::new();
            let overlay = WindowCursor::attach(&window).expect("attached");
            overlay.set_shape(CursorShape::Hidden);
            let shown = |area: &CursorArea| {
                let _ = area;
                // SAFETY: the shared system arrow.
                unsafe { SetCursor(arrow()) };
                window.set_cursor_message(HTCLIENT);
                current().is_null()
            };
            let old = overlay.cover(EVERYWHERE, true);
            let new = overlay.cover(EVERYWHERE, true);
            old.set_active(false);
            assert!(shown(&new));
            drop(old);
            assert!(shown(&new), "the newer area stays");
            drop(new);
            window.set_cursor_message(HTCLIENT);
            assert!(!overlay.0.0.shown.get(), "no area left");
            drop(overlay);
            window.destroy();
        }

        #[test]
        fn detaching_and_closing_release_the_state() {
            // Handle dropped first, then the window closed.
            let window = TestWindow::new();
            let overlay = WindowCursor::attach(&window).expect("attached");
            let state = Rc::downgrade(&overlay.0.0);
            let area = overlay.cover(EVERYWHERE, true);
            overlay.set_shape(CursorShape::Hidden);
            drop(overlay);
            window.set_cursor_message(HTCLIENT);
            area.set_active(false);
            drop(area);
            assert!(state.upgrade().is_none());
            window.destroy();

            // Window closed first: the handle and the area become inert.
            let window = TestWindow::new();
            let overlay = WindowCursor::attach(&window).expect("attached");
            let state = Rc::downgrade(&overlay.0.0);
            let area = overlay.cover(EVERYWHERE, true);
            window.destroy();
            assert_eq!(state.strong_count(), 2, "the subclass gave up its reference");
            overlay.set_shape(CursorShape::Image(cursor(4, 4)));
            area.set_active(false);
            drop(area);
            drop(overlay);
            assert!(state.upgrade().is_none());
        }

        #[test]
        fn a_window_of_another_thread_is_refused() {
            let (handle, ready) = std::sync::mpsc::channel();
            let (stop, stopped) = std::sync::mpsc::channel::<()>();
            let thread = std::thread::spawn(move || {
                let window = TestWindow::new();
                handle.send(window.0 as isize).expect("send");
                let _ = stopped.recv();
                window.destroy();
            });
            let window = TestWindow(ready.recv().expect("window") as HWND);
            assert!(WindowCursor::attach(&window).is_none());
            stop.send(()).expect("stop");
            thread.join().expect("thread");
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use raw_window_handle::HasWindowHandle;

    use super::{CursorShape, DeviceRect};

    // Never constructed: the platform has no support.
    pub(super) enum Cursor {}

    impl Cursor {
        pub(super) fn new(_width: u32, _height: u32, _hotspot: (u32, u32), _pixels: &[u8]) -> Option<Self> {
            None
        }
    }

    pub(super) enum Window {}

    impl Window {
        pub(super) fn attach(_window: &dyn HasWindowHandle) -> Option<Self> {
            None
        }

        pub(super) fn set_shape(&self, _shape: CursorShape) {
            match *self {}
        }

        pub(super) fn cover(&self, _area: DeviceRect, _active: bool) -> Area {
            match *self {}
        }
    }

    pub(super) enum Area {}

    impl Area {
        pub(super) fn set_active(&self, _active: bool) {
            match *self {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_images_are_rejected() {
        let pixels = |w: u32, h: u32| vec![255u8; (w * h * 4) as usize];
        for (w, h, hotspot, data) in [
            (0, 4, (0, 0), vec![]),
            (4, 0, (0, 0), vec![]),
            (MAX_DIMENSION + 1, 1, (0, 0), pixels(MAX_DIMENSION + 1, 1)),
            (4, 4, (4, 0), pixels(4, 4)),
            (4, 4, (0, 4), pixels(4, 4)),
            (4, 4, (0, 0), vec![255; 4 * 4 * 4 - 1]),
            (4, 4, (0, 0), vec![255; 4 * 4 * 4 + 1]),
        ] {
            assert!(NativeCursor::from_bgra(w, h, hotspot, &data).is_none(), "{w}x{h}");
        }
        assert_eq!(
            NativeCursor::from_bgra(4, 4, (3, 3), &pixels(4, 4)).is_some(),
            cfg!(windows)
        );
    }
}
