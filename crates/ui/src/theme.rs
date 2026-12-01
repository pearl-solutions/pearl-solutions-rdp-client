//! Colours and fonts.

use domain::SessionStatus;
use gpui::{Hsla, Rgba, rgb};

/// Window background.
pub fn background() -> Rgba {
    rgb(0x1e1f22)
}

/// Sidebar and bars background.
pub fn panel() -> Rgba {
    rgb(0x2b2d30)
}

/// Raised surface (dialogs, hovered rows).
pub fn surface() -> Rgba {
    rgb(0x393b40)
}

/// Borders.
pub fn border() -> Rgba {
    rgb(0x43454a)
}

/// Main text.
pub fn text() -> Rgba {
    rgb(0xdfe1e5)
}

/// Secondary text.
pub fn muted() -> Rgba {
    rgb(0x9da0a8)
}

/// Accent (primary buttons, active tab).
pub fn accent() -> Rgba {
    rgb(0x3574f0)
}

/// Danger (destructive actions, changed keys).
pub fn danger() -> Rgba {
    rgb(0xdb5c5c)
}

/// Warning.
pub fn warning() -> Rgba {
    rgb(0xe0a84e)
}

/// Success.
pub fn success() -> Rgba {
    rgb(0x5fb865)
}

/// Text field background.
pub fn input() -> Rgba {
    rgb(0x1a1b1e)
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
