//! Default colour palette (xterm-compatible) and colour resolution.

use alacritty_terminal::term::color::Colors;
use alacritty_terminal::vte::ansi::{Color, NamedColor};

/// An sRGB colour.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Rgb {
    /// Red.
    pub r: u8,
    /// Green.
    pub g: u8,
    /// Blue.
    pub b: u8,
}

impl Rgb {
    const fn new(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b }
    }

    /// Returns the colour packed as `0xRRGGBB`.
    pub const fn to_u32(self) -> u32 {
        ((self.r as u32) << 16) | ((self.g as u32) << 8) | self.b as u32
    }

    /// Two-thirds brightness, used for the DIM attribute.
    pub fn dimmed(self) -> Self {
        let dim = |c: u8| u8::try_from(u16::from(c) * 2 / 3).unwrap_or(c);
        Self::new(dim(self.r), dim(self.g), dim(self.b))
    }
}

impl From<alacritty_terminal::vte::ansi::Rgb> for Rgb {
    fn from(value: alacritty_terminal::vte::ansi::Rgb) -> Self {
        Self::new(value.r, value.g, value.b)
    }
}

/// The 16 ANSI colours.
pub const ANSI: [Rgb; 16] = [
    Rgb::new(0x1d, 0x1f, 0x21),
    Rgb::new(0xcc, 0x66, 0x66),
    Rgb::new(0xb5, 0xbd, 0x68),
    Rgb::new(0xf0, 0xc6, 0x74),
    Rgb::new(0x81, 0xa2, 0xbe),
    Rgb::new(0xb2, 0x94, 0xbb),
    Rgb::new(0x8a, 0xbe, 0xb7),
    Rgb::new(0xc5, 0xc8, 0xc6),
    Rgb::new(0x66, 0x66, 0x66),
    Rgb::new(0xd5, 0x4e, 0x53),
    Rgb::new(0xb9, 0xca, 0x4a),
    Rgb::new(0xe7, 0xc5, 0x47),
    Rgb::new(0x7a, 0xa6, 0xda),
    Rgb::new(0xc3, 0x97, 0xd8),
    Rgb::new(0x70, 0xc0, 0xb1),
    Rgb::new(0xea, 0xea, 0xea),
];

/// Default foreground.
pub const FOREGROUND: Rgb = Rgb::new(0xd8, 0xd8, 0xd8);
/// Default background.
pub const BACKGROUND: Rgb = Rgb::new(0x0f, 0x10, 0x13);
/// Default cursor colour.
pub const CURSOR: Rgb = Rgb::new(0xd8, 0xd8, 0xd8);

/// Colour of a 256-colour palette index.
pub fn indexed(index: u8) -> Rgb {
    match index {
        0..=15 => ANSI[usize::from(index)],
        16..=231 => {
            let i = index - 16;
            let level = |v: u8| if v == 0 { 0 } else { 55 + v * 40 };
            Rgb::new(level(i / 36), level((i / 6) % 6), level(i % 6))
        }
        232..=255 => {
            let v = 8 + (index - 232) * 10;
            Rgb::new(v, v, v)
        }
    }
}

fn named(color: NamedColor) -> Rgb {
    let index = color as usize;
    if index < 16 {
        return ANSI[index];
    }
    match color {
        NamedColor::Foreground | NamedColor::BrightForeground => FOREGROUND,
        NamedColor::Background => BACKGROUND,
        NamedColor::Cursor => CURSOR,
        NamedColor::DimForeground => FOREGROUND.dimmed(),
        NamedColor::DimBlack => ANSI[0].dimmed(),
        NamedColor::DimRed => ANSI[1].dimmed(),
        NamedColor::DimGreen => ANSI[2].dimmed(),
        NamedColor::DimYellow => ANSI[3].dimmed(),
        NamedColor::DimBlue => ANSI[4].dimmed(),
        NamedColor::DimMagenta => ANSI[5].dimmed(),
        NamedColor::DimCyan => ANSI[6].dimmed(),
        NamedColor::DimWhite => ANSI[7].dimmed(),
        _ => FOREGROUND,
    }
}

/// Resolves a cell colour, honouring palette overrides set by the remote
/// program (OSC 4/10/11).
pub fn resolve(color: Color, overrides: &Colors) -> Rgb {
    match color {
        Color::Spec(rgb) => rgb.into(),
        Color::Indexed(index) => overrides[usize::from(index)]
            .map(Rgb::from)
            .unwrap_or_else(|| indexed(index)),
        Color::Named(name) => overrides[name].map(Rgb::from).unwrap_or_else(|| named(name)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cube_and_grayscale() {
        assert_eq!(indexed(16), Rgb::new(0, 0, 0));
        assert_eq!(indexed(231), Rgb::new(255, 255, 255));
        assert_eq!(indexed(232), Rgb::new(8, 8, 8));
        assert_eq!(indexed(255), Rgb::new(238, 238, 238));
        assert_eq!(indexed(1), ANSI[1]);
    }

    #[test]
    fn packing() {
        assert_eq!(Rgb::new(0x12, 0x34, 0x56).to_u32(), 0x123456);
    }
}
