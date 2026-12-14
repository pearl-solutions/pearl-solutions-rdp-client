//! Mapping of toolkit-independent key names to RDP scancodes (set 1, US
//! physical layout). Printable text without Ctrl/Alt is better sent as
//! Unicode events, which do not depend on the server keyboard layout.

/// A scancode with its extended (E0) flag.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Scancode {
    /// Scancode.
    pub code: u8,
    /// Extended key.
    pub extended: bool,
}

const fn sc(code: u8) -> Option<Scancode> {
    Some(Scancode {
        code,
        extended: false,
    })
}

const fn ext(code: u8) -> Option<Scancode> {
    Some(Scancode { code, extended: true })
}

/// Returns the scancode of a key name (lowercase, as produced by common UI
/// toolkits: `a`, `1`, `enter`, `left`, `f5`, `shift`, ...).
pub fn scancode_for_key(name: &str) -> Option<Scancode> {
    let name = name.to_ascii_lowercase();
    if let Some(c) = single_char(&name) {
        return char_scancode(c);
    }
    match name.as_str() {
        "escape" | "esc" => sc(0x01),
        "backspace" => sc(0x0E),
        "tab" => sc(0x0F),
        "enter" | "return" => sc(0x1C),
        "space" => sc(0x39),
        "control" | "ctrl" | "lctrl" => sc(0x1D),
        "rctrl" => ext(0x1D),
        "shift" | "lshift" => sc(0x2A),
        "rshift" => sc(0x36),
        "alt" | "lalt" => sc(0x38),
        "ralt" | "altgr" => ext(0x38),
        "capslock" => sc(0x3A),
        "numlock" => sc(0x45),
        "scrolllock" => sc(0x46),
        "printscreen" | "print" => ext(0x37),
        "platform" | "super" | "win" | "lwin" | "cmd" => ext(0x5B),
        "rwin" => ext(0x5C),
        "menu" | "contextmenu" => ext(0x5D),
        "home" => ext(0x47),
        "up" => ext(0x48),
        "pageup" => ext(0x49),
        "left" => ext(0x4B),
        "right" => ext(0x4D),
        "end" => ext(0x4F),
        "down" => ext(0x50),
        "pagedown" => ext(0x51),
        "insert" => ext(0x52),
        "delete" => ext(0x53),
        "f1" => sc(0x3B),
        "f2" => sc(0x3C),
        "f3" => sc(0x3D),
        "f4" => sc(0x3E),
        "f5" => sc(0x3F),
        "f6" => sc(0x40),
        "f7" => sc(0x41),
        "f8" => sc(0x42),
        "f9" => sc(0x43),
        "f10" => sc(0x44),
        "f11" => sc(0x57),
        "f12" => sc(0x58),
        _ => None,
    }
}

fn single_char(name: &str) -> Option<char> {
    let mut chars = name.chars();
    match (chars.next(), chars.next()) {
        (Some(c), None) => Some(c),
        _ => None,
    }
}

fn char_scancode(c: char) -> Option<Scancode> {
    const ROW_Q: &[u8] = b"qwertyuiop";
    const ROW_A: &[u8] = b"asdfghjkl";
    const ROW_Z: &[u8] = b"zxcvbnm";
    let b = u8::try_from(c).ok()?;
    if let Some(i) = ROW_Q.iter().position(|&x| x == b) {
        return sc(0x10 + i as u8);
    }
    if let Some(i) = ROW_A.iter().position(|&x| x == b) {
        return sc(0x1E + i as u8);
    }
    if let Some(i) = ROW_Z.iter().position(|&x| x == b) {
        return sc(0x2C + i as u8);
    }
    match b {
        b'1'..=b'9' => sc(0x02 + (b - b'1')),
        b'0' => sc(0x0B),
        b'-' => sc(0x0C),
        b'=' => sc(0x0D),
        b'[' => sc(0x1A),
        b']' => sc(0x1B),
        b';' => sc(0x27),
        b'\'' => sc(0x28),
        b'`' => sc(0x29),
        b'\\' => sc(0x2B),
        b',' => sc(0x33),
        b'.' => sc(0x34),
        b'/' => sc(0x35),
        b' ' => sc(0x39),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn letters_and_digits() {
        assert_eq!(scancode_for_key("a"), sc(0x1E));
        assert_eq!(scancode_for_key("Q"), sc(0x10));
        assert_eq!(scancode_for_key("m"), sc(0x32));
        assert_eq!(scancode_for_key("1"), sc(0x02));
        assert_eq!(scancode_for_key("0"), sc(0x0B));
    }

    #[test]
    fn navigation_keys_are_extended() {
        for key in [
            "left", "right", "up", "down", "home", "end", "pageup", "pagedown", "insert", "delete",
        ] {
            assert!(scancode_for_key(key).is_some_and(|s| s.extended), "{key}");
        }
        assert_eq!(scancode_for_key("enter"), sc(0x1C));
        assert_eq!(scancode_for_key("f12"), sc(0x58));
    }

    #[test]
    fn print_screen_is_not_the_keypad_multiply_key() {
        // Both share 0x37; only the extended flag tells them apart.
        assert_eq!(scancode_for_key("printscreen"), ext(0x37));
        assert_eq!(scancode_for_key("print"), ext(0x37));
    }

    #[test]
    fn unknown_keys() {
        assert_eq!(scancode_for_key("é"), None);
        assert_eq!(scancode_for_key("hyper"), None);
        assert_eq!(scancode_for_key(""), None);
    }
}
