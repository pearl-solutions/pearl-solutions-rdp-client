//! Colours and fonts.
//!
//! Pearl Solutions palette (brand kit "pearl" colourway): near-black
//! surfaces, white text, pearl-white primary buttons and a mint accent for
//! selection. Status colours stay functional. Views take
//! every colour from here so the theme stays consistent.

use domain::SessionStatus;
use gpui::{Hsla, Rgba, rgb};

/// Window background (content area, active tab).
pub fn background() -> Rgba {
    rgb(0x0a0a0b)
}

/// Sidebar and bars background.
pub fn panel() -> Rgba {
    rgb(0x111113)
}

/// Raised surface (dialogs, secondary buttons).
pub fn surface() -> Rgba {
    rgb(0x1b1c1e)
}

/// Hovered rows and secondary buttons.
pub fn surface_hover() -> Rgba {
    rgb(0x27292b)
}

/// Borders.
pub fn border() -> Rgba {
    rgb(0x27292c)
}

/// Main text.
pub fn text() -> Rgba {
    rgb(0xf1f3f4)
}

/// Secondary text.
pub fn muted() -> Rgba {
    rgb(0x8d9396)
}

/// Local profile markers. Keep them distinct from the session status dot.
pub fn profile_color(color: domain::ProfileColor) -> Hsla {
    use domain::ProfileColor::*;
    hsla_from_u32(match color {
        Red => 0xff9189,
        Orange => 0xf1ba75,
        Green => 0x82d999,
        Blue => 0x89bfff,
        Purple => 0xcaa7ff,
    })
}

/// Accent: pearl mint (focus rings, active tab, selected options).
pub fn accent() -> Rgba {
    rgb(0xa8ece1)
}

/// Text drawn on the accent and on primary buttons.
pub fn on_accent() -> Rgba {
    rgb(0x0a0a0b)
}

/// Background of selected options and drop targets.
pub fn accent_soft() -> Rgba {
    rgb(0x15302c)
}

/// Text selection highlight in text fields.
pub fn selection() -> Rgba {
    gpui::rgba(0xa8ece150)
}

/// Primary buttons: plain pearl white.
pub fn primary() -> Rgba {
    rgb(0xe9eeed)
}

/// Hovered primary button.
pub fn primary_hover() -> Rgba {
    rgb(0xffffff)
}

/// Danger (destructive actions, changed keys).
pub fn danger() -> Rgba {
    rgb(0xe5534b)
}

/// Background of error notices and failure banners.
pub fn danger_soft() -> Rgba {
    rgb(0x2e1618)
}

/// Warning.
pub fn warning() -> Rgba {
    rgb(0xe0a84e)
}

/// Success.
pub fn success() -> Rgba {
    rgb(0x4fbf6a)
}

/// Text field background.
pub fn input() -> Rgba {
    rgb(0x0b0c0e)
}

/// Dimmed backdrop behind modal dialogs.
pub fn backdrop() -> Rgba {
    gpui::rgba(0x000000b3)
}

/// Colour of a session status indicator.
pub fn status_color(status: &SessionStatus) -> Rgba {
    match status {
        SessionStatus::Connected => success(),
        SessionStatus::Failed(_) => danger(),
        SessionStatus::Disconnected | SessionStatus::Closed => muted(),
        _ => warning(),
    }
}

/// Converts a packed `0xRRGGBB` colour.
pub fn hsla_from_u32(value: u32) -> Hsla {
    rgb(value).into()
}

/// Monospace font family for terminals.
pub fn mono_font_family() -> &'static str {
    if cfg!(target_os = "windows") {
        "Consolas"
    } else if cfg!(target_os = "macos") {
        "Menlo"
    } else {
        "DejaVu Sans Mono"
    }
}
