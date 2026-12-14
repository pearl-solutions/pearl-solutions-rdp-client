//! Mouse cursors sent by the server (ADR 0019).
//!
//! FreeRDP's pointer cache (`libfreerdp/cache/pointer.c`) allocates one
//! zeroed object of `rdpPointer::size` bytes per cursor and copies the
//! registered prototype over its beginning, so [`NativePointer`] extends
//! `rdpPointer` with the converted image. The cache then calls, on the
//! client thread:
//!
//! * `New` once the masks are filled in: the image is converted here, once;
//! * `Set` each time the server selects the cursor, new or cached;
//! * `Free` when the entry is replaced or the cache is destroyed. FreeRDP
//!   frees the masks and the object itself; only the image is ours;
//! * `SetNull`, `SetDefault` for the two system cursors. `SetDefault` also
//!   runs when the cache is created and destroyed, the latter after the GDI
//!   was freed.
//!
//! A callback that fails ends the session, so these never do: a cursor that
//! cannot be converted is shown as the default one.

use std::ptr;

use crate::{FALSE, PIXEL_FORMAT_BGRA32, TRUE, guard, state_of, sys};

/// Largest accepted cursor side (the protocol maximum, also enforced by
/// FreeRDP's parser).
pub const MAX_POINTER_DIMENSION: u32 = 384;

const BYTES_PER_PIXEL: usize = 4;

/// Cursor chosen by the server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CursorUpdate<'a> {
    /// The normal arrow, or a cursor that could not be converted.
    Default,
    /// No cursor.
    Hidden,
    /// An image.
    Image(&'a PointerImage),
}

/// A cursor converted to 32-bit BGRA.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PointerImage {
    /// Width, `1..=`[`MAX_POINTER_DIMENSION`].
    pub width: u32,
    /// Height, `1..=`[`MAX_POINTER_DIMENSION`].
    pub height: u32,
    /// Hotspot as sent by the server (may be outside the image).
    pub hotspot: (u32, u32),
    /// `width * height * 4` bytes, top-down BGRA rows, straight alpha.
    pub bgra: Vec<u8>,
}

/// `rdpPointer` followed by our image (null when the conversion failed).
/// FreeRDP allocates it, see the module documentation.
#[repr(C)]
struct NativePointer {
    base: sys::rdpPointer,
    image: *mut PointerImage,
}

/// Registers the cursor callbacks. A context without a graphics module only
/// loses the remote cursors.
///
/// # Safety
/// `context` must be a live context created by `RdpClient::new`.
pub(crate) unsafe fn register(context: *mut sys::rdpContext) {
    let prototype = sys::rdpPointer {
        size: size_of::<NativePointer>(),
        New: Some(pointer_new),
        Free: Some(pointer_free),
        Set: Some(pointer_set),
        SetNull: Some(pointer_set_null),
        SetDefault: Some(pointer_set_default),
        SetPosition: Some(pointer_set_position),
        ..Default::default()
    };
    // SAFETY: the context is alive; FreeRDP copies the prototype into its
    // own one, which `graphics_new` always allocates.
    unsafe {
        let graphics = (*context).graphics;
        if !graphics.is_null() && !(*graphics).Pointer_Prototype.is_null() {
            sys::graphics_register_pointer(graphics, &prototype);
        }
    }
}

/// Masks of a cursor as received from the server (untrusted).
struct Masks<'a> {
    width: u32,
    height: u32,
    xor_bpp: u32,
    xor: &'a [u8],
    and: &'a [u8],
}

/// Converts the masks to top-down, straight-alpha BGRA rows. `None` for a
/// size outside the limits, an unsupported depth, masks too short for the
/// size, or an 8 bpp cursor without a palette. Inverted pixels (AND and XOR
/// set, e.g. the classic text cursor) become FreeRDP's black and white
/// checkerboard.
fn convert(masks: &Masks<'_>, palette: Option<&sys::gdiPalette>) -> Option<Vec<u8>> {
    let valid = 1..=MAX_POINTER_DIMENSION;
    if !valid.contains(&masks.width) || !valid.contains(&masks.height) {
        return None;
    }
    let (xor_len, and_len) = (
        u32::try_from(masks.xor.len()).ok()?,
        u32::try_from(masks.and.len()).ok()?,
    );
    // An empty slice has a dangling pointer: FreeRDP expects null.
    let data = |mask: &[u8]| {
        if mask.is_empty() {
            ptr::null()
        } else {
            mask.as_ptr()
        }
    };
    let stride = masks.width as usize * BYTES_PER_PIXEL;
    let mut bgra = vec![0u8; stride * masks.height as usize];
    // SAFETY: the destination holds `stride * height` bytes, all inside the
    // bounds checked above. FreeRDP checks both masks against the lengths
    // given here before reading them and accepts null masks and palettes.
    let converted = unsafe {
        sys::freerdp_image_copy_from_pointer_data(
            bgra.as_mut_ptr(),
            PIXEL_FORMAT_BGRA32,
            stride as u32,
            0,
            0,
            masks.width,
            masks.height,
            data(masks.xor),
            xor_len,
            data(masks.and),
            and_len,
            masks.xor_bpp,
            palette.map_or(ptr::null(), ptr::from_ref),
        )
    };
    (converted != FALSE).then_some(bgra)
}

/// # Safety
/// `data` must be null or point to `len` bytes that stay valid and unchanged
/// for `'a`.
unsafe fn mask<'a>(data: *const u8, len: u32) -> &'a [u8] {
    if data.is_null() || len == 0 {
        return &[];
    }
    // SAFETY: guaranteed by the caller.
    unsafe { std::slice::from_raw_parts(data, len as usize) }
}

unsafe extern "C" fn pointer_new(context: *mut sys::rdpContext, pointer: *mut sys::rdpPointer) -> sys::BOOL {
    guard(TRUE, || {
        // SAFETY: FreeRDP passes a live context and an object allocated with
        // the registered size, whose masks hold the lengths it stores next
        // to them. The GDI, when present, outlives the call.
        unsafe {
            let Some(native) = pointer.cast::<NativePointer>().as_mut() else {
                return TRUE;
            };
            let base = &native.base;
            let masks = Masks {
                width: base.width,
                height: base.height,
                xor_bpp: base.xorBpp,
                xor: mask(base.xorMaskData, base.lengthXorMask),
                and: mask(base.andMaskData, base.lengthAndMask),
            };
            // The palette has no format until the server sent one.
            let palette = context
                .as_ref()
                .and_then(|c| c.gdi.as_ref())
                .map(|gdi| &gdi.palette)
                .filter(|palette| palette.format != 0);
            if let Some(bgra) = convert(&masks, palette) {
                native.image = Box::into_raw(Box::new(PointerImage {
                    width: masks.width,
                    height: masks.height,
                    hotspot: (base.xPos, base.yPos),
                    bgra,
                }));
            }
        }
        TRUE
    })
}

unsafe extern "C" fn pointer_free(_context: *mut sys::rdpContext, pointer: *mut sys::rdpPointer) {
    guard((), || {
        // SAFETY: the object was allocated with our layout (zeroed, so the
        // image is null unless `pointer_new` set it); the image is taken out
        // and freed once. FreeRDP frees the rest.
        unsafe {
            if let Some(native) = pointer.cast::<NativePointer>().as_mut() {
                let image = std::mem::replace(&mut native.image, ptr::null_mut());
                if !image.is_null() {
                    drop(Box::from_raw(image));
                }
            }
        }
    });
}

/// # Safety
/// `context` must be null or a context created by `RdpClient::new`.
unsafe fn report(context: *mut sys::rdpContext, cursor: CursorUpdate<'_>) -> sys::BOOL {
    guard(TRUE, || {
        // SAFETY: guaranteed by the caller; runs on the client thread.
        if let Some(state) = unsafe { state_of(context) } {
            state.callbacks.on_cursor(cursor);
        }
        TRUE
    })
}

unsafe extern "C" fn pointer_set(context: *mut sys::rdpContext, pointer: *mut sys::rdpPointer) -> sys::BOOL {
    // SAFETY: see `pointer_free`; the image lives until `Free`, which cannot
    // run during this call. The context is ours.
    unsafe {
        let image = pointer
            .cast::<NativePointer>()
            .as_ref()
            .and_then(|native| native.image.as_ref());
        report(context, image.map_or(CursorUpdate::Default, CursorUpdate::Image))
    }
}

unsafe extern "C" fn pointer_set_null(context: *mut sys::rdpContext) -> sys::BOOL {
    // SAFETY: FreeRDP passes our context.
    unsafe { report(context, CursorUpdate::Hidden) }
}

unsafe extern "C" fn pointer_set_default(context: *mut sys::rdpContext) -> sys::BOOL {
    // SAFETY: FreeRDP passes our context.
    unsafe { report(context, CursorUpdate::Default) }
}

/// The server never moves the local mouse.
unsafe extern "C" fn pointer_set_position(_context: *mut sys::rdpContext, _x: u32, _y: u32) -> sys::BOOL {
    TRUE
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use super::*;
    use crate::{CertificateInfo, ClientCallbacks, FrameUpdate, RdpClient};

    const CLEAR: [u8; 4] = [0, 0, 0, 0];
    const BLACK: [u8; 4] = [0, 0, 0, 255];
    const WHITE: [u8; 4] = [255, 255, 255, 255];

    fn pixels(width: u32, height: u32, bpp: u32, xor: &[u8], and: &[u8]) -> Option<Vec<[u8; 4]>> {
        let masks = Masks {
            width,
            height,
            xor_bpp: bpp,
            xor,
            and,
        };
        let bgra = convert(&masks, None)?;
        assert_eq!(bgra.len(), (width * height * 4) as usize);
        Some(bgra.as_chunks::<4>().0.to_vec())
    }

    #[test]
    fn monochrome_masks_are_top_down() {
        // Row 0: black, white, transparent; row 1: transparent. Each row is
        // padded to two bytes.
        let xor = [0b0100_0000, 0, 0, 0];
        let and = [0b0011_1111, 0, 0xff, 0];
        let out = pixels(3, 2, 1, &xor, &and).expect("converted");
        assert_eq!(out, [BLACK, WHITE, CLEAR, CLEAR, CLEAR, CLEAR]);
        // Inverted pixels stay visible.
        let out = pixels(1, 1, 1, &[0x80, 0], &[0x80, 0]).expect("converted");
        assert_eq!(out[0][3], 255);
        // Both masks are required, whole.
        assert_eq!(pixels(3, 2, 1, &xor[..3], &and), None);
        assert_eq!(pixels(3, 2, 1, &xor, &and[..3]), None);
        assert_eq!(pixels(3, 2, 1, &[], &and), None);
        assert_eq!(pixels(3, 2, 1, &xor, &[]), None);
    }

    #[test]
    fn colour_masks_are_bottom_up() {
        // 24 bpp: bottom row first, rows padded to an even length (4 bytes
        // for one pixel). The AND mask makes the bottom pixel transparent.
        let xor = [0, 0, 0, 0, 10, 20, 30, 0];
        let and = [0x80, 0, 0, 0];
        let out = pixels(1, 2, 24, &xor, &and).expect("converted");
        assert_eq!(out, [[10, 20, 30, 255], CLEAR]);
        assert_eq!(pixels(1, 2, 24, &xor[..7], &and), None);
        assert_eq!(pixels(1, 2, 24, &xor, &and[..3]), None);
        assert_eq!(pixels(1, 2, 24, &[], &and), None);
        // The AND mask is optional.
        assert!(pixels(1, 2, 24, &xor, &[]).is_some());
    }

    #[test]
    fn alpha_is_kept_straight() {
        let xor = [1, 2, 3, 4, 200, 100, 50, 128];
        let out = pixels(1, 2, 32, &xor, &[0, 0, 0, 0]).expect("converted");
        assert_eq!(out, [[200, 100, 50, 128], [1, 2, 3, 4]]);
        assert_eq!(pixels(1, 2, 32, &xor[..7], &[0, 0, 0, 0]), None);
    }

    #[test]
    fn unsupported_sizes_and_depths_are_rejected() {
        let max = MAX_POINTER_DIMENSION;
        let data = vec![0u8; (max as usize + 2) * 4];
        assert_eq!(pixels(0, 1, 32, &data, &[]), None);
        assert_eq!(pixels(1, 0, 32, &data, &[]), None);
        assert_eq!(pixels(max + 1, 1, 32, &data, &[]), None);
        assert_eq!(pixels(1, max + 1, 32, &data, &[]), None);
        assert!(pixels(max, 1, 32, &data, &[]).is_some());
        for bpp in [0, 4, 15, 33, u32::MAX] {
            assert_eq!(pixels(1, 1, bpp, &data, &data), None, "{bpp} bpp");
        }
        // 8 bpp needs the palette of the session.
        assert_eq!(pixels(1, 1, 8, &data, &data), None);
    }

    #[test]
    fn palette_colours_are_converted() {
        let mut palette = sys::gdiPalette {
            format: PIXEL_FORMAT_BGRA32,
            ..Default::default()
        };
        // The palette holds colours in `format`: 0xBBGGRRAA for BGRA32.
        palette.palette[5] = 0x0102_03ff;
        let masks = Masks {
            width: 1,
            height: 1,
            xor_bpp: 8,
            xor: &[5, 0],
            and: &[0, 0],
        };
        assert_eq!(convert(&masks, Some(&palette)), Some(vec![1, 2, 3, 255]));
    }

    #[derive(Clone, Debug, PartialEq)]
    enum Seen {
        Default,
        Hidden,
        Image(PointerImage),
    }

    struct Recorder(Rc<RefCell<Vec<Seen>>>);

    impl ClientCallbacks for Recorder {
        fn verify_certificate(&mut self, _info: CertificateInfo) -> bool {
            false
        }
        fn on_resize(&mut self, _width: u32, _height: u32) {}
        fn on_frame(&mut self, _update: FrameUpdate<'_>) {}
        fn on_cursor(&mut self, cursor: CursorUpdate<'_>) {
            self.0.borrow_mut().push(match cursor {
                CursorUpdate::Default => Seen::Default,
                CursorUpdate::Hidden => Seen::Hidden,
                CursorUpdate::Image(image) => Seen::Image(image.clone()),
            });
            assert!(cursor != CursorUpdate::Hidden, "panics must not cross FFI");
        }
    }

    #[test]
    fn callbacks_follow_the_cache_protocol() {
        let dir = std::env::temp_dir();
        let dir = dir.to_string_lossy();
        let seen = Rc::new(RefCell::new(Vec::new()));
        let client = RdpClient::new(&crate::tests::config(&dir), Box::new(Recorder(Rc::clone(&seen))))
            .expect("client");
        let context = client.rdp_context();
        let mut xor = [9u8, 8, 7, 255];
        // SAFETY: the context is alive; the objects below have the
        // registered size and are used as FreeRDP's cache does.
        unsafe {
            register(context);
            let prototype = &*(*(*context).graphics).Pointer_Prototype;
            assert_eq!(prototype.size, size_of::<NativePointer>());
            let (new, free) = (prototype.New.expect("New"), prototype.Free.expect("Free"));
            let set = prototype.Set.expect("Set");
            let mut pointer = NativePointer {
                base: *prototype,
                image: ptr::null_mut(),
            };
            pointer.base.width = 1;
            pointer.base.height = 1;
            pointer.base.xorBpp = 32;
            pointer.base.xorMaskData = xor.as_mut_ptr();
            pointer.base.lengthXorMask = 4;
            let raw = ptr::from_mut(&mut pointer).cast::<sys::rdpPointer>();
            assert_eq!(new(context, raw), TRUE);
            assert_eq!(set(context, raw), TRUE);
            free(context, raw);
            assert!((*raw.cast::<NativePointer>()).image.is_null());
            free(context, raw);

            // Malformed: accepted, shown as the default cursor.
            (*raw).lengthXorMask = 3;
            assert_eq!(new(context, raw), TRUE);
            assert_eq!(set(context, raw), TRUE);
            free(context, raw);

            // A panicking callback does not cross the boundary.
            assert_eq!(prototype.SetNull.expect("SetNull")(context), TRUE);
            assert_eq!(prototype.SetDefault.expect("SetDefault")(context), TRUE);
            assert_eq!(prototype.SetPosition.expect("SetPosition")(context, 5, 5), TRUE);
        }
        let image = PointerImage {
            width: 1,
            height: 1,
            hotspot: (0, 0),
            bgra: xor.to_vec(),
        };
        assert_eq!(
            *seen.borrow(),
            [Seen::Image(image), Seen::Default, Seen::Hidden, Seen::Default]
        );
    }
}
