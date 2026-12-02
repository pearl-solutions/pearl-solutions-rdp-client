//! Pearl Solutions branding: product names and the logo shown in the UI.
//!
//! The logo is embedded in the binary (no file to ship). It is generated
//! from the brand kit by `scripts/brand-assets.py` into `assets/brand/`.

use std::sync::{Arc, LazyLock};

use gpui::{Image, ImageFormat, Img, ObjectFit, img, prelude::*, px};

/// Product name (window titles, dialogs).
pub const PRODUCT: &str = "Pearl Solutions Remote Client";
/// Product name without the company, shown next to [`COMPANY`].
pub const PRODUCT_SHORT: &str = "Remote Client";
/// Publisher.
pub const COMPANY: &str = "Pearl Solutions";
/// Application identifier: Wayland/X11 app id, matching the Linux desktop
/// file `pearl-solutions-remote-client.desktop` and the executable name.
pub const APP_ID: &str = "pearl-solutions-remote-client";

/// Width / height of the logo artwork (256 x 235).
const LOGO_RATIO: f32 = 256.0 / 235.0;

static LOGO: LazyLock<Arc<Image>> = LazyLock::new(|| {
    Arc::new(Image::from_bytes(
        ImageFormat::Png,
        include_bytes!("../../../assets/brand/logo-mark.png").to_vec(),
    ))
});

/// The Pearl shell logo, `height` pixels high.
pub fn logo(height: f32) -> Img {
    img(Arc::clone(&LOGO))
        .h(px(height))
        .w(px(height * LOGO_RATIO))
        .flex_none()
        .object_fit(ObjectFit::Contain)
}

#[cfg(test)]
mod tests {
    #[test]
    fn embedded_logo_is_a_png_with_the_expected_ratio() {
        let bytes = include_bytes!("../../../assets/brand/logo-mark.png");
        assert_eq!(&bytes[..8], &[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]);
        // IHDR: big-endian width and height at offsets 16 and 20.
        let width = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
        let height = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
        let ratio = width as f32 / height as f32;
        assert!((ratio - super::LOGO_RATIO).abs() < 0.01, "{width}x{height}");
    }
}
