//! Remembered window layout (`ui-prefs.json`): sidebar visibility,
//! collapsed connection groups, main window placement, terminal font and
//! interface language.
//!
//! The file only holds presentation preferences: no host, user name or
//! secret. It is read once at start-up and written off the UI thread. A
//! missing, unreadable, malformed or oversized file never prevents the
//! application from starting: defaults are used instead.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use domain::GroupId;
use serde::{Deserialize, Serialize};

/// File name of the layout preferences, in the application data directory.
pub const UI_PREFS_FILE: &str = "ui-prefs.json";

/// Maximum accepted size of the preferences file.
pub const MAX_UI_PREFS_BYTES: u64 = 64 * 1024;

/// Maximum number of collapsed groups kept (bounds memory on load).
pub const MAX_COLLAPSED_GROUPS: usize = 1024;

/// Default terminal font size, in pixels.
pub const DEFAULT_TERMINAL_FONT_SIZE: f32 = 14.0;
/// Smallest terminal font size.
pub const MIN_TERMINAL_FONT_SIZE: f32 = 8.0;
/// Largest terminal font size.
pub const MAX_TERMINAL_FONT_SIZE: f32 = 32.0;
/// Longest accepted terminal font family name, in bytes.
pub const MAX_FONT_FAMILY_LEN: usize = 128;
/// Longest accepted interface language code, in bytes.
pub const MAX_LANGUAGE_LEN: usize = 16;

/// Window display state.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WindowMode {
    /// Maximized; the rectangle is the restore size.
    Maximized,
    /// Full screen; the rectangle is the restore size.
    FullScreen,
    /// Regular window. Unknown values read as this (`serde(other)` must
    /// be on the last variant).
    #[default]
    #[serde(other)]
    Windowed,
}

/// Position and size of a window, in logical pixels of the desktop.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WindowPlacement {
    /// Left edge.
    pub x: f32,
    /// Top edge.
    pub y: f32,
    /// Width.
    pub width: f32,
    /// Height.
    pub height: f32,
    /// Display state.
    pub mode: WindowMode,
}

/// Remembered layout. Every field has a default, so older or partial files
/// still load; unknown fields are ignored.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UiPrefs {
    /// The connections sidebar is shown.
    pub sidebar_open: bool,
    /// Collapsed connection groups.
    pub collapsed_groups: Vec<GroupId>,
    /// The "Ungrouped" section is collapsed.
    pub ungrouped_collapsed: bool,
    /// Placement of the main window.
    pub window: Option<WindowPlacement>,
    /// Terminal font size in pixels, changed with the zoom shortcuts.
    pub terminal_font_size: f32,
    /// Terminal font family; `None` uses the platform's monospace font.
    pub terminal_font_family: Option<String>,
    /// Interface language code (`fr`); `None` follows the operating
    /// system. The UI decides which codes it supports.
    pub language: Option<String>,
}

impl Default for UiPrefs {
    fn default() -> Self {
        Self {
            sidebar_open: true,
            collapsed_groups: Vec::new(),
            ungrouped_collapsed: false,
            window: None,
            terminal_font_size: DEFAULT_TERMINAL_FONT_SIZE,
            terminal_font_family: None,
            language: None,
        }
    }
}

/// Keeps a terminal font size in the accepted range (NaN gives the
/// default).
pub fn clamp_terminal_font_size(size: f32) -> f32 {
    if size.is_nan() {
        DEFAULT_TERMINAL_FONT_SIZE
    } else {
        size.clamp(MIN_TERMINAL_FONT_SIZE, MAX_TERMINAL_FONT_SIZE)
    }
}

/// Errors while saving the preferences.
#[derive(Debug, thiserror::Error)]
pub enum UiPrefsError {
    /// The file could not be written.
    #[error("cannot write the layout preferences: {0}")]
    Io(#[from] std::io::Error),
    /// The preferences could not be encoded.
    #[error("cannot encode the layout preferences: {0}")]
    Encode(#[from] serde_json::Error),
    /// The background write task did not complete.
    #[error("the layout preferences write task failed")]
    Task,
}

impl UiPrefs {
    /// Path of the preferences file in `data_dir`.
    pub fn path_in(data_dir: &Path) -> PathBuf {
        data_dir.join(UI_PREFS_FILE)
    }

    /// Parses a preferences document. Malformed documents are rejected;
    /// the caller decides on the fallback.
    pub fn parse(text: &str) -> Result<Self, serde_json::Error> {
        let mut prefs: Self = serde_json::from_str(text)?;
        prefs.collapsed_groups.truncate(MAX_COLLAPSED_GROUPS);
        prefs.terminal_font_size = clamp_terminal_font_size(prefs.terminal_font_size);
        prefs.terminal_font_family = prefs
            .terminal_font_family
            .take()
            .map(|f| f.trim().to_owned())
            .filter(|f| !f.is_empty() && f.len() <= MAX_FONT_FAMILY_LEN && !f.chars().any(char::is_control));
        prefs.language = prefs.language.take().filter(|code| is_language_code(code));
        Ok(prefs)
    }

    /// Loads the preferences from `path`. Blocking: call it before the UI
    /// starts or off the UI thread.
    ///
    /// A missing file gives the defaults. An unreadable, oversized or
    /// malformed file gives the defaults and a warning that never contains
    /// the file content.
    pub fn load(path: &Path) -> Self {
        match read_bounded(path) {
            Ok(Some(text)) => match Self::parse(&text) {
                Ok(prefs) => prefs,
                Err(err) => {
                    // Only the error category and position: serde messages
                    // can quote the offending content.
                    tracing::warn!(
                        category = ?err.classify(),
                        line = err.line(),
                        column = err.column(),
                        "invalid layout preferences file; using defaults"
                    );
                    Self::default()
                }
            },
            Ok(None) => Self::default(),
            Err(ReadError::TooLarge) => {
                tracing::warn!(
                    max_bytes = MAX_UI_PREFS_BYTES,
                    "layout preferences file is too large; using defaults"
                );
                Self::default()
            }
            Err(ReadError::Io(kind)) => {
                tracing::warn!(?kind, "cannot read the layout preferences file; using defaults");
                Self::default()
            }
        }
    }

    /// Writes the preferences to `path` atomically: a temporary file in the
    /// same directory is written, flushed, then renamed over the target.
    /// Blocking: run it on a blocking thread.
    pub fn save_blocking(&self, path: &Path) -> Result<(), UiPrefsError> {
        let bytes = serde_json::to_vec_pretty(self)?;
        let tmp = temp_path(path);
        let result = (|| -> std::io::Result<()> {
            let mut file = std::fs::File::create(&tmp)?;
            file.write_all(&bytes)?;
            file.sync_all()?;
            drop(file);
            std::fs::rename(&tmp, path)
        })();
        if result.is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
        result.map_err(UiPrefsError::from)
    }

    /// Writes the preferences on Tokio's blocking pool (see
    /// [`UiPrefs::save_blocking`]).
    pub async fn save(self, path: PathBuf) -> Result<(), UiPrefsError> {
        tokio::task::spawn_blocking(move || self.save_blocking(&path))
            .await
            .map_err(|_| UiPrefsError::Task)?
    }
}

/// A language tag such as `fr` or `pt-BR`: ASCII letters, digits and
/// hyphens, starting with a letter, at most [`MAX_LANGUAGE_LEN`] bytes.
fn is_language_code(code: &str) -> bool {
    code.len() <= MAX_LANGUAGE_LEN
        && code.starts_with(|c: char| c.is_ascii_alphabetic())
        && code.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

enum ReadError {
    TooLarge,
    Io(std::io::ErrorKind),
}

/// Reads at most [`MAX_UI_PREFS_BYTES`]; `Ok(None)` when the file does not
/// exist.
fn read_bounded(path: &Path) -> Result<Option<String>, ReadError> {
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(ReadError::Io(err.kind())),
    };
    // The length may change between a metadata check and the read, so the
    // read itself is bounded.
    let mut bytes = Vec::new();
    file.take(MAX_UI_PREFS_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|err| ReadError::Io(err.kind()))?;
    if bytes.len() as u64 > MAX_UI_PREFS_BYTES {
        return Err(ReadError::TooLarge);
    }
    String::from_utf8(bytes)
        .map(Some)
        .map_err(|_| ReadError::Io(std::io::ErrorKind::InvalidData))
}

fn temp_path(path: &Path) -> PathBuf {
    let mut name = path
        .file_name()
        .map(|n| n.to_os_string())
        .unwrap_or_else(|| UI_PREFS_FILE.into());
    name.push(".tmp");
    path.with_file_name(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> UiPrefs {
        UiPrefs {
            sidebar_open: false,
            collapsed_groups: vec![GroupId::new(), GroupId::new()],
            ungrouped_collapsed: true,
            window: Some(WindowPlacement {
                x: 40.0,
                y: 60.5,
                width: 1440.0,
                height: 900.0,
                mode: WindowMode::Maximized,
            }),
            terminal_font_size: 18.0,
            terminal_font_family: Some("Fira Code".to_owned()),
            language: Some("fr".to_owned()),
        }
    }

    #[test]
    fn round_trip_through_a_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = UiPrefs::path_in(dir.path());
        let prefs = sample();
        prefs.save_blocking(&path).expect("save");
        assert_eq!(UiPrefs::load(&path), prefs);
        // No temporary file is left behind.
        assert!(!temp_path(&path).exists());

        // Saving again replaces the file.
        let mut changed = prefs.clone();
        changed.sidebar_open = true;
        changed.window = None;
        changed.save_blocking(&path).expect("save again");
        assert_eq!(UiPrefs::load(&path), changed);
    }

    #[tokio::test]
    async fn async_save_writes_the_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = UiPrefs::path_in(dir.path());
        let prefs = sample();
        prefs.clone().save(path.clone()).await.expect("save");
        assert_eq!(UiPrefs::load(&path), prefs);
    }

    #[test]
    fn missing_file_gives_defaults() {
        let dir = tempfile::tempdir().expect("tempdir");
        let prefs = UiPrefs::load(&dir.path().join("absent.json"));
        assert_eq!(prefs, UiPrefs::default());
        assert!(prefs.sidebar_open);
    }

    #[test]
    fn malformed_file_gives_defaults() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = UiPrefs::path_in(dir.path());
        for text in [
            "{ not json",
            "[]",
            r#"{"sidebar_open": "yes"}"#,
            r#"{"collapsed_groups": ["not-a-uuid"]}"#,
        ] {
            std::fs::write(&path, text).expect("write");
            assert_eq!(UiPrefs::load(&path), UiPrefs::default(), "input: {text}");
        }
        // Invalid UTF-8.
        std::fs::write(&path, [0xff, 0xfe, 0x00]).expect("write");
        assert_eq!(UiPrefs::load(&path), UiPrefs::default());
    }

    #[test]
    fn oversized_file_gives_defaults() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = UiPrefs::path_in(dir.path());
        // Valid JSON, padded with whitespace past the limit.
        let mut text = String::from(r#"{"sidebar_open": false}"#);
        text.push_str(&" ".repeat(MAX_UI_PREFS_BYTES as usize));
        std::fs::write(&path, text).expect("write");
        assert_eq!(UiPrefs::load(&path), UiPrefs::default());
    }

    #[test]
    fn unknown_fields_and_values_are_ignored() {
        let id = GroupId::new();
        let text = format!(
            r#"{{
                "sidebar_open": false,
                "collapsed_groups": ["{id}"],
                "future_option": {{"nested": [1, 2, 3]}},
                "window": {{"x": 1, "y": 2, "width": 800, "height": 600, "mode": "tiled", "monitor": 3}}
            }}"#
        );
        let prefs = UiPrefs::parse(&text).expect("parse");
        assert!(!prefs.sidebar_open);
        assert_eq!(prefs.collapsed_groups, vec![id]);
        assert!(!prefs.ungrouped_collapsed);
        let window = prefs.window.expect("window");
        assert_eq!((window.width, window.height), (800.0, 600.0));
        assert_eq!(window.mode, WindowMode::Windowed);
    }

    #[test]
    fn partial_file_keeps_defaults_for_missing_fields() {
        let prefs = UiPrefs::parse(r#"{"ungrouped_collapsed": true}"#).expect("parse");
        assert!(prefs.sidebar_open);
        assert!(prefs.ungrouped_collapsed);
        assert!(prefs.window.is_none());
    }

    #[test]
    fn terminal_font_values_are_checked() {
        let prefs = UiPrefs::parse(r#"{"terminal_font_size": 400, "terminal_font_family": " Fira Code "}"#)
            .expect("parse");
        assert_eq!(prefs.terminal_font_size, MAX_TERMINAL_FONT_SIZE);
        assert_eq!(prefs.terminal_font_family.as_deref(), Some("Fira Code"));
        let prefs = UiPrefs::parse(r#"{"terminal_font_size": 1, "terminal_font_family": "a\u0007b"}"#)
            .expect("parse");
        assert_eq!(prefs.terminal_font_size, MIN_TERMINAL_FONT_SIZE);
        assert_eq!(prefs.terminal_font_family, None);
        let long = "x".repeat(MAX_FONT_FAMILY_LEN + 1);
        let prefs = UiPrefs::parse(&format!(r#"{{"terminal_font_family": "{long}"}}"#)).expect("parse");
        assert_eq!(prefs.terminal_font_family, None);
        assert_eq!(
            UiPrefs::parse("{}").expect("parse").terminal_font_size,
            DEFAULT_TERMINAL_FONT_SIZE
        );
        assert_eq!(clamp_terminal_font_size(f32::NAN), DEFAULT_TERMINAL_FONT_SIZE);
    }

    #[test]
    fn language_is_checked() {
        for code in ["fr", "de", "pt-BR", "es-419"] {
            let prefs = UiPrefs::parse(&format!(r#"{{"language": "{code}"}}"#)).expect("parse");
            assert_eq!(prefs.language.as_deref(), Some(code));
        }
        // Older files have no language: follow the system.
        assert_eq!(UiPrefs::parse("{}").expect("parse").language, None);
        assert_eq!(
            UiPrefs::parse(r#"{"language": null}"#).expect("parse").language,
            None
        );
        let long = "a".repeat(MAX_LANGUAGE_LEN + 1);
        for code in ["", " fr", "fr_FR", "../fr", "1fr", "fr\\u0000", long.as_str()] {
            let prefs = UiPrefs::parse(&format!(r#"{{"language": "{code}", "sidebar_open": false}}"#))
                .expect("parse");
            assert_eq!(prefs.language, None, "input: {code:?}");
            // The other preferences are kept.
            assert!(!prefs.sidebar_open);
        }
        // A value of the wrong type makes the file invalid, like any field.
        let dir = tempfile::tempdir().expect("tempdir");
        let path = UiPrefs::path_in(dir.path());
        std::fs::write(&path, r#"{"language": 42}"#).expect("write");
        assert_eq!(UiPrefs::load(&path), UiPrefs::default());
    }

    #[test]
    fn collapsed_groups_are_bounded() {
        let ids: Vec<String> = (0..MAX_COLLAPSED_GROUPS + 10)
            .map(|_| format!("\"{}\"", GroupId::new()))
            .collect();
        let text = format!(r#"{{"collapsed_groups": [{}]}}"#, ids.join(","));
        assert!((text.len() as u64) < MAX_UI_PREFS_BYTES);
        let prefs = UiPrefs::parse(&text).expect("parse");
        assert_eq!(prefs.collapsed_groups.len(), MAX_COLLAPSED_GROUPS);
    }
}
