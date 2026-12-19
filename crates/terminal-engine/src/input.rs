//! Encoding of keyboard input and pastes into bytes for the remote PTY
//! (xterm conventions).

use crate::InputMode;

/// A key, independent of the UI toolkit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Key {
    /// Text produced by the key (already layout-translated).
    Text(String),
    /// Enter / Return.
    Enter,
    /// Tab.
    Tab,
    /// Backspace.
    Backspace,
    /// Escape.
    Escape,
    /// Arrow up.
    Up,
    /// Arrow down.
    Down,
    /// Arrow left.
    Left,
    /// Arrow right.
    Right,
    /// Home.
    Home,
    /// End.
    End,
    /// Page up.
    PageUp,
    /// Page down.
    PageDown,
    /// Insert.
    Insert,
    /// Delete (forward).
    Delete,
    /// Function key F1..=F12.
    F(u8),
}

/// Active modifiers.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Modifiers {
    /// Control.
    pub ctrl: bool,
    /// Alt / Option.
    pub alt: bool,
    /// Shift.
    pub shift: bool,
}

impl Modifiers {
    fn any(self) -> bool {
        self.ctrl || self.alt || self.shift
    }

    /// xterm modifier parameter (1 + shift + 2*alt + 4*ctrl).
    fn param(self) -> u8 {
        1 + u8::from(self.shift) + 2 * u8::from(self.alt) + 4 * u8::from(self.ctrl)
    }
}

fn ctrl_byte(c: char) -> Option<u8> {
    let c = c.to_ascii_lowercase();
    Some(match c {
        'a'..='z' => c as u8 - b'a' + 1,
        '@' | ' ' | '2' => 0,
        '[' | '3' => 0x1b,
        '\\' | '4' => 0x1c,
        ']' | '5' => 0x1d,
        '^' | '6' => 0x1e,
        '_' | '/' | '7' => 0x1f,
        '?' | '8' => 0x7f,
        _ => return None,
    })
}

fn csi_letter(letter: char, mods: Modifiers, app_cursor: bool) -> Vec<u8> {
    if mods.any() {
        format!("\x1b[1;{}{letter}", mods.param()).into_bytes()
    } else if app_cursor {
        format!("\x1bO{letter}").into_bytes()
    } else {
        format!("\x1b[{letter}").into_bytes()
    }
}

fn csi_tilde(code: u8, mods: Modifiers) -> Vec<u8> {
    if mods.any() {
        format!("\x1b[{code};{}~", mods.param()).into_bytes()
    } else {
        format!("\x1b[{code}~").into_bytes()
    }
}

fn with_alt(mut bytes: Vec<u8>, alt: bool) -> Vec<u8> {
    if alt {
        bytes.insert(0, 0x1b);
    }
    bytes
}

/// Encodes a key press. Returns `None` when the key produces no input.
pub fn encode_key(key: &Key, mods: Modifiers, mode: InputMode) -> Option<Vec<u8>> {
    let bytes = match key {
        Key::Text(text) => {
            if text.is_empty() {
                return None;
            }
            let mut chars = text.chars();
            match (chars.next(), chars.next()) {
                (Some(c), None) if mods.ctrl => with_alt(vec![ctrl_byte(c)?], mods.alt),
                _ => with_alt(text.as_bytes().to_vec(), mods.alt),
            }
        }
        Key::Enter => with_alt(vec![b'\r'], mods.alt),
        Key::Tab if mods.shift => b"\x1b[Z".to_vec(),
        Key::Tab => with_alt(vec![b'\t'], mods.alt),
        Key::Backspace if mods.ctrl => with_alt(vec![0x08], mods.alt),
        Key::Backspace => with_alt(vec![0x7f], mods.alt),
        Key::Escape => with_alt(vec![0x1b], mods.alt),
        Key::Up => csi_letter('A', mods, mode.app_cursor),
        Key::Down => csi_letter('B', mods, mode.app_cursor),
        Key::Right => csi_letter('C', mods, mode.app_cursor),
        Key::Left => csi_letter('D', mods, mode.app_cursor),
        Key::Home => csi_letter('H', mods, mode.app_cursor),
        Key::End => csi_letter('F', mods, mode.app_cursor),
        Key::Insert => csi_tilde(2, mods),
        Key::Delete => csi_tilde(3, mods),
        Key::PageUp => csi_tilde(5, mods),
        Key::PageDown => csi_tilde(6, mods),
        Key::F(n @ 1..=4) => {
            let letter = char::from(b'P' + (n - 1));
            if mods.any() {
                format!("\x1b[1;{}{letter}", mods.param()).into_bytes()
            } else {
                format!("\x1bO{letter}").into_bytes()
            }
        }
        Key::F(n @ 5..=12) => {
            const CODES: [u8; 8] = [15, 17, 18, 19, 20, 21, 23, 24];
            csi_tilde(CODES[usize::from(n - 5)], mods)
        }
        Key::F(_) => return None,
    };
    Some(bytes)
}

/// Maximum clipboard text size before paste encoding, in bytes.
pub const MAX_PASTE_BYTES: usize = 1024 * 1024;
/// Maximum size of one input command accepted by SSH, including paste markers.
pub const MAX_SSH_INPUT_BYTES: usize = 64 * 1024;

/// Encodes pasted text.
///
/// With bracketed paste, escape characters are removed from the pasted text
/// so it cannot terminate the bracket and inject commands. Without bracketed
/// paste, newlines are sent as carriage returns like other terminals do.
pub fn encode_paste(text: &str, mode: InputMode) -> Vec<u8> {
    let normalized = text.replace("\r\n", "\r").replace('\n', "\r");
    if mode.bracketed_paste {
        let cleaned: String = normalized.chars().filter(|&c| c != '\x1b').collect();
        let mut bytes = Vec::with_capacity(cleaned.len() + 12);
        bytes.extend_from_slice(b"\x1b[200~");
        bytes.extend_from_slice(cleaned.as_bytes());
        bytes.extend_from_slice(b"\x1b[201~");
        bytes
    } else {
        normalized.into_bytes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NONE: Modifiers = Modifiers {
        ctrl: false,
        alt: false,
        shift: false,
    };
    const CTRL: Modifiers = Modifiers {
        ctrl: true,
        alt: false,
        shift: false,
    };

    fn enc(key: Key, mods: Modifiers) -> Vec<u8> {
        encode_key(&key, mods, InputMode::default()).expect("encodable")
    }

    #[test]
    fn text_and_control_characters() {
        assert_eq!(enc(Key::Text("a".into()), NONE), b"a");
        assert_eq!(enc(Key::Text("é".into()), NONE), "é".as_bytes());
        assert_eq!(enc(Key::Text("c".into()), CTRL), [3]);
        assert_eq!(enc(Key::Text("C".into()), CTRL), [3]);
        assert_eq!(enc(Key::Text("[".into()), CTRL), [0x1b]);
        assert_eq!(enc(Key::Text(" ".into()), CTRL), [0]);
        assert_eq!(
            enc(Key::Text("x".into()), Modifiers { alt: true, ..NONE }),
            b"\x1bx"
        );
        assert_eq!(
            encode_key(&Key::Text("é".into()), CTRL, InputMode::default()),
            None
        );
        assert_eq!(
            encode_key(&Key::Text(String::new()), NONE, InputMode::default()),
            None
        );
    }

    #[test]
    fn special_keys() {
        assert_eq!(enc(Key::Enter, NONE), b"\r");
        assert_eq!(enc(Key::Backspace, NONE), [0x7f]);
        assert_eq!(enc(Key::Tab, Modifiers { shift: true, ..NONE }), b"\x1b[Z");
        assert_eq!(enc(Key::Delete, NONE), b"\x1b[3~");
        assert_eq!(enc(Key::PageUp, CTRL), b"\x1b[5;5~");
        assert_eq!(enc(Key::F(1), NONE), b"\x1bOP");
        assert_eq!(enc(Key::F(5), NONE), b"\x1b[15~");
        assert_eq!(enc(Key::F(12), NONE), b"\x1b[24~");
        assert_eq!(encode_key(&Key::F(13), NONE, InputMode::default()), None);
    }

    #[test]
    fn arrows_follow_cursor_mode() {
        assert_eq!(enc(Key::Up, NONE), b"\x1b[A");
        let app = InputMode {
            app_cursor: true,
            ..InputMode::default()
        };
        assert_eq!(encode_key(&Key::Up, NONE, app), Some(b"\x1bOA".to_vec()));
        assert_eq!(enc(Key::Left, CTRL), b"\x1b[1;5D");
    }

    #[test]
    fn bracketed_paste_strips_escapes() {
        let mode = InputMode {
            bracketed_paste: true,
            ..InputMode::default()
        };
        let bytes = encode_paste("ls\x1b[201~; rm -rf /\n", mode);
        assert_eq!(bytes, b"\x1b[200~ls[201~; rm -rf /\r\x1b[201~");
    }

    #[test]
    fn plain_paste_normalizes_newlines() {
        assert_eq!(encode_paste("a\r\nb\nc", InputMode::default()), b"a\rb\rc");
    }
}
