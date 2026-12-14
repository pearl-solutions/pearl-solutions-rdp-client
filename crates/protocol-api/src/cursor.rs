//! Mouse cursor chosen by the remote computer (ADR 0019).
//!
//! It is part of the shared [`FrameBuffer`](crate::FrameBuffer): the RDP
//! engine thread writes it and the UI shows it over the remote desktop.

use std::sync::Arc;

use crate::frame::BYTES_PER_PIXEL;

/// Largest accepted cursor side in pixels: the protocol maximum
/// (`LARGE_POINTER_FLAG_384x384`, MS-RDPBCGR 2.2.7.2.7).
pub const MAX_CURSOR_DIMENSION: u32 = 384;

/// Cursor to show over the remote desktop.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum RemoteCursor {
    /// The normal local arrow.
    #[default]
    Default,
    /// No cursor (the remote application hides it or draws its own).
    Hidden,
    /// An image sent by the server.
    Image(Arc<CursorImage>),
}

/// Error returned for an invalid cursor image.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CursorImageError;

impl std::fmt::Display for CursorImageError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("invalid cursor image")
    }
}

impl std::error::Error for CursorImageError {}

/// A validated cursor image: each side within `1..=`[`MAX_CURSOR_DIMENSION`],
/// tightly packed top-down BGRA rows with straight (not premultiplied) alpha,
/// and a hotspot inside the image.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CursorImage {
    width: u32,
    height: u32,
    hotspot: (u32, u32),
    pixels: Vec<u8>,
}

impl CursorImage {
    /// Validates an image. `pixels` must hold exactly `width * height * 4`
    /// bytes. The hotspot is moved inside the image when it is outside.
    pub fn new(
        width: u32,
        height: u32,
        hotspot: (u32, u32),
        pixels: Vec<u8>,
    ) -> Result<Self, CursorImageError> {
        let valid = 1..=MAX_CURSOR_DIMENSION;
        if !valid.contains(&width) || !valid.contains(&height) {
            return Err(CursorImageError);
        }
        if pixels.len() != width as usize * height as usize * BYTES_PER_PIXEL {
            return Err(CursorImageError);
        }
        Ok(Self {
            width,
            height,
            hotspot: (hotspot.0.min(width - 1), hotspot.1.min(height - 1)),
            pixels,
        })
    }

    /// Width in pixels.
    pub fn width(&self) -> u32 {
        self.width
    }

    /// Height in pixels.
    pub fn height(&self) -> u32 {
        self.height
    }

    /// Pixel that points, relative to the top-left corner.
    pub fn hotspot(&self) -> (u32, u32) {
        self.hotspot
    }

    /// Pixel data, `width * height * 4` bytes, straight-alpha BGRA.
    pub fn pixels(&self) -> &[u8] {
        &self.pixels
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pixels(width: u32, height: u32) -> Vec<u8> {
        vec![7; width as usize * height as usize * BYTES_PER_PIXEL]
    }

    #[test]
    fn valid_sizes_are_accepted() {
        for (w, h) in [(1, 1), (32, 32), (MAX_CURSOR_DIMENSION, MAX_CURSOR_DIMENSION)] {
            let image = CursorImage::new(w, h, (0, 0), pixels(w, h)).expect("valid");
            assert_eq!((image.width(), image.height()), (w, h));
            assert_eq!(image.pixels().len(), pixels(w, h).len());
        }
    }

    #[test]
    fn empty_and_oversized_images_are_rejected() {
        for (w, h) in [
            (0, 32),
            (32, 0),
            (0, 0),
            (MAX_CURSOR_DIMENSION + 1, 1),
            (1, MAX_CURSOR_DIMENSION + 1),
        ] {
            assert_eq!(
                CursorImage::new(w, h, (0, 0), pixels(w, h)),
                Err(CursorImageError)
            );
        }
        assert!(CursorImage::new(u32::MAX, u32::MAX, (0, 0), Vec::new()).is_err());
    }

    #[test]
    fn wrong_pixel_lengths_are_rejected() {
        for len in [0, 4 * 4 * 4 - 1, 4 * 4 * 4 + 1, 4 * 4 * 3] {
            assert!(CursorImage::new(4, 4, (0, 0), vec![0; len]).is_err());
        }
    }

    #[test]
    fn the_hotspot_stays_inside_the_image() {
        let hotspot = |x, y| {
            CursorImage::new(8, 4, (x, y), pixels(8, 4))
                .expect("valid")
                .hotspot()
        };
        assert_eq!(hotspot(3, 2), (3, 2));
        assert_eq!(hotspot(7, 3), (7, 3));
        assert_eq!(hotspot(8, 4), (7, 3));
        assert_eq!(hotspot(u32::MAX, 0), (7, 0));
    }
}
