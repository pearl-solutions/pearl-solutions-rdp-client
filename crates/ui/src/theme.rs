//! Colours and fonts.
//!
//! A dark palette with three surface levels (background, panel, surface)
//! and soft tints for selected, error and warning states. Hard-coded
//! colours in views should come from here so the theme stays consistent.

use domain::SessionStatus;
use gpui::{Hsla, Rgba, rgb};

/// Window background (content area, active tab).
pub fn background() -> Rgba {
    rgb(0x0f1013)
}

/// Sidebar and bars background.
pub fn panel() -> Rgba {
    rgb(0x16171b)
}

/// Raised surface (dialogs, secondary buttons).
pub fn surface() -> Rgba {
    rgb(0x1f2126)
}

/// Hovered rows and secondary buttons.
pub fn surface_hover() -> Rgba {
    rgb(0x2a2d33)
}

/// Borders.
pub fn border() -> Rgba {
    rgb(0x2a2c32)
}

/// Main text.
pub fn text() -> Rgba {
    rgb(0xe4e6eb)
}

/// Secondary text.
pub fn muted() -> Rgba {
    rgb(0x8a8f99)
}

/// Accent (primary buttons, active tab).
pub fn accent() -> Rgba {
    rgb(0x4a7dff)
}

/// Hovered accent.
pub fn accent_hover() -> Rgba {
    rgb(0x6390ff)
}

/// Background of selected options.
pub fn accent_soft() -> Rgba {
    rgb(0x1a2847)
}

/// Text selection highlight in text fields.
pub fn selection() -> Rgba {
    gpui::rgba(0x4a7dff55)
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
