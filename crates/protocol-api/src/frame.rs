//! Shared RDP frame buffer.
//!
//! Ownership: the RDP engine thread is the only writer; the UI thread reads
//! under the same mutex and copies the pixels it needs into a texture. The
//! buffer is allocated once per connection (and on desktop resize), never
//! per frame.

use std::sync::{Arc, Mutex};

/// Shared frame buffer handle.
pub type SharedFrame = Arc<Mutex<FrameBuffer>>;

/// Bytes per pixel (32-bit BGRA, as produced by FreeRDP's GDI with
/// `PIXEL_FORMAT_BGRA32`).
pub const BYTES_PER_PIXEL: usize = 4;

/// Maximum accepted dimension, matching profile validation.
pub const MAX_FRAME_DIMENSION: u32 = 8192;

/// A 32-bit BGRA frame buffer with tightly packed rows.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct FrameBuffer {
    width: u32,
    height: u32,
    data: Vec<u8>,
    generation: u64,
}

/// Error returned for invalid frame geometry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameGeometryError;

impl std::fmt::Display for FrameGeometryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("invalid frame geometry")
    }
}

impl std::error::Error for FrameGeometryError {}

impl FrameBuffer {
    /// Width in pixels.
    pub fn width(&self) -> u32 {
        self.width
    }

    /// Height in pixels.
    pub fn height(&self) -> u32 {
        self.height
    }

    /// Pixel data, `width * height * 4` bytes, BGRA.
    pub fn data(&self) -> &[u8] {
        &self.data
    }

    /// Incremented on every change; lets readers skip unchanged frames.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Whether the buffer holds an image.
    pub fn is_empty(&self) -> bool {
        self.data.is_empty()
    }

    /// Resizes the buffer (clears it to black).
    pub fn resize(&mut self, width: u32, height: u32) -> Result<(), FrameGeometryError> {
        if width == 0 || height == 0 || width > MAX_FRAME_DIMENSION || height > MAX_FRAME_DIMENSION {
            return Err(FrameGeometryError);
        }
        let len = (width as usize) * (height as usize) * BYTES_PER_PIXEL;
        self.width = width;
        self.height = height;
        self.data.clear();
        self.data.resize(len, 0);
        self.generation = self.generation.wrapping_add(1);
        Ok(())
    }

    /// Copies a rectangle from a source image with the same pixel format.
    ///
    /// `src` covers the whole source surface (`src_stride` bytes per row,
    /// same width/height as this buffer). The rectangle is clipped to the
    /// buffer. Returns an error when `src` is too small for the rectangle.
    pub fn copy_rect(
        &mut self,
        src: &[u8],
        src_stride: usize,
        x: u32,
        y: u32,
        w: u32,
        h: u32,
    ) -> Result<(), FrameGeometryError> {
        if self.data.is_empty() {
            return Err(FrameGeometryError);
        }
        let x0 = x.min(self.width) as usize;
        let y0 = y.min(self.height) as usize;
        let x1 = x.saturating_add(w).min(self.width) as usize;
        let y1 = y.saturating_add(h).min(self.height) as usize;
        if x1 <= x0 || y1 <= y0 {
            return Ok(());
        }
        let row_bytes = (x1 - x0) * BYTES_PER_PIXEL;
        let dst_stride = self.width as usize * BYTES_PER_PIXEL;
        if src_stride < self.width as usize * BYTES_PER_PIXEL {
            return Err(FrameGeometryError);
        }
        let needed = (y1 - 1)
            .checked_mul(src_stride)
            .and_then(|v| v.checked_add(x1 * BYTES_PER_PIXEL))
            .ok_or(FrameGeometryError)?;
        if src.len() < needed {
            return Err(FrameGeometryError);
        }
        for row in y0..y1 {
            let s = row * src_stride + x0 * BYTES_PER_PIXEL;
            let d = row * dst_stride + x0 * BYTES_PER_PIXEL;
            self.data[d..d + row_bytes].copy_from_slice(&src[s..s + row_bytes]);
        }
        self.generation = self.generation.wrapping_add(1);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resize_validates_geometry() {
        let mut frame = FrameBuffer::default();
        assert!(frame.resize(0, 10).is_err());
        assert!(frame.resize(10, MAX_FRAME_DIMENSION + 1).is_err());
        frame.resize(4, 2).expect("valid");
        assert_eq!(frame.data().len(), 4 * 2 * 4);
    }

    #[test]
    fn copy_rect_copies_and_clips() {
        let mut frame = FrameBuffer::default();
        frame.resize(4, 3).expect("valid");
        let stride = 4 * BYTES_PER_PIXEL + 8; // padded source rows
        let src: Vec<u8> = (0..stride * 3).map(|i| (i % 251) as u8).collect();
        let before = frame.generation();
        frame
            .copy_rect(&src, stride, 1, 1, 100, 100)
            .expect("clipped copy");
        assert!(frame.generation() > before);
        // Row 0 untouched.
        assert!(frame.data()[..16].iter().all(|&b| b == 0));
        // Row 1, pixels 1..4 copied.
        assert_eq!(&frame.data()[16 + 4..32], &src[stride + 4..stride + 16]);
        assert_eq!(&frame.data()[32 + 4..48], &src[2 * stride + 4..2 * stride + 16]);
    }

    #[test]
    fn copy_rect_rejects_short_source() {
        let mut frame = FrameBuffer::default();
        frame.resize(4, 4).expect("valid");
        let src = vec![0u8; 10];
        assert!(frame.copy_rect(&src, 16, 0, 0, 4, 4).is_err());
        assert!(frame.copy_rect(&src, 2, 0, 0, 1, 1).is_err());
    }

    #[test]
    fn empty_rect_is_a_no_op() {
        let mut frame = FrameBuffer::default();
        frame.resize(4, 4).expect("valid");
        let generation = frame.generation();
        frame.copy_rect(&[], 16, 10, 10, 5, 5).expect("no-op");
        assert_eq!(frame.generation(), generation);
    }
}
