//! Local folder listing for the file explorer's local pane (ADR 0021).
//!
//! The pane can navigate and create a folder; it never renames or deletes
//! local files. Listings are read on a blocking thread and bounded to
//! [`MAX_LOCAL_ENTRIES`] entries. Names that are not UTF-8 or that break
//! the remote name rules ([`is_safe_name`]: control characters, `/`, `\`,
//! `:`...) are left out and counted: they could not be uploaded anyway and
//! are not shown as they are.

use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use protocol_api::files::{FsError, NameError, is_safe_name, validate_new_name};

/// Maximum number of entries read from one local folder.
pub const MAX_LOCAL_ENTRIES: usize = 10_000;

/// An entry of a local folder.
#[derive(Clone, PartialEq, Eq)]
pub struct LocalEntry {
    /// Name (UTF-8, checked with [`is_safe_name`]).
    pub name: String,
    /// Size in bytes (0 for folders).
    pub size: u64,
    /// Last modification, in seconds since the Unix epoch, when known.
    pub modified: Option<i64>,
    /// A folder, or a symbolic link to a folder.
    pub is_dir: bool,
    /// A symbolic link (`is_dir`, `size` and `modified` describe its
    /// target when it can be read).
    pub is_symlink: bool,
}

impl std::fmt::Debug for LocalEntry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocalEntry")
            .field("size", &self.size)
            .field("is_dir", &self.is_dir)
            .field("is_symlink", &self.is_symlink)
            .finish_non_exhaustive()
    }
}

/// A local folder's content.
#[derive(Clone, PartialEq, Eq)]
pub struct LocalListing {
    /// The folder.
    pub path: PathBuf,
    /// Entries, in directory order (the explorer pane sorts them).
    pub entries: Vec<LocalEntry>,
    /// Entries left out because of their name.
    pub hidden: usize,
    /// The folder has more than [`MAX_LOCAL_ENTRIES`] entries; only the
    /// first ones read were kept.
    pub truncated: bool,
}

impl std::fmt::Debug for LocalListing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocalListing")
            .field("entries", &self.entries.len())
            .field("hidden", &self.hidden)
            .field("truncated", &self.truncated)
            .finish_non_exhaustive()
    }
}

/// Lists the folder `dir` (absolute), reading at most `max` entries.
/// Blocking: call it on a blocking thread.
pub(crate) fn list_dir(dir: &Path, max: usize) -> Result<LocalListing, FsError> {
    if !dir.is_absolute() {
        return Err(FsError::Local(std::io::ErrorKind::InvalidInput));
    }
    let mut entries = Vec::new();
    let mut hidden = 0usize;
    let mut truncated = false;
    for (read, item) in std::fs::read_dir(dir)
        .map_err(|e| FsError::local(&e))?
        .enumerate()
    {
        if read == max {
            truncated = true;
            break;
        }
        let Ok(item) = item else {
            hidden += 1;
            continue;
        };
        let Some(name) = item
            .file_name()
            .to_str()
            .filter(|name| is_safe_name(name))
            .map(str::to_owned)
        else {
            hidden += 1;
            continue;
        };
        // `DirEntry::file_type` does not follow symbolic links.
        let is_symlink = item.file_type().is_ok_and(|t| t.is_symlink());
        let metadata = if is_symlink {
            // The target; the link itself when it is dangling.
            std::fs::metadata(item.path()).or_else(|_| item.metadata())
        } else {
            item.metadata()
        };
        let (is_dir, size, modified) = match metadata {
            Ok(m) => (
                m.is_dir(),
                if m.is_dir() { 0 } else { m.len() },
                m.modified()
                    .ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .and_then(|d| i64::try_from(d.as_secs()).ok()),
            ),
            Err(_) => (false, 0, None),
        };
        entries.push(LocalEntry {
            name,
            size,
            modified,
            is_dir,
            is_symlink,
        });
    }
    Ok(LocalListing {
        path: dir.to_path_buf(),
        entries,
        hidden,
        truncated,
    })
}

/// Creates the folder `dir/name` (`name` checked with
/// [`validate_new_name`], and on Windows with [`windows_name_error`]);
/// never replaces an existing entry. Blocking.
pub(crate) fn create_dir(dir: &Path, name: &str) -> Result<PathBuf, FsError> {
    validate_new_name(name).map_err(FsError::InvalidName)?;
    if cfg!(windows)
        && let Some(err) = windows_name_error(name)
    {
        return Err(FsError::InvalidName(err));
    }
    if !dir.is_absolute() {
        return Err(FsError::Local(std::io::ErrorKind::InvalidInput));
    }
    let path = dir.join(name);
    match std::fs::create_dir(&path) {
        Ok(()) => Ok(path),
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => Err(FsError::AlreadyExists),
        Err(err) => Err(FsError::local(&err)),
    }
}

/// Why Windows would refuse `name` or create another name: a trailing dot
/// (removed by Win32), a device name (`CON`, `NUL`, `COM1`..., with any
/// extension) or one of `< > " | ? *`. Checked on Windows only, so that the
/// name shown is the name created.
fn windows_name_error(name: &str) -> Option<NameError> {
    const DEVICES: [&str; 4] = ["CON", "PRN", "AUX", "NUL"];
    let stem = name.split('.').next().unwrap_or(name).trim_end();
    let numbered = |prefix: &str| {
        stem.len() == 4
            && stem.get(..3).is_some_and(|p| p.eq_ignore_ascii_case(prefix))
            && matches!(stem.as_bytes()[3], b'1'..=b'9')
    };
    let device = DEVICES.iter().any(|d| stem.eq_ignore_ascii_case(d)) || numbered("COM") || numbered("LPT");
    (name.ends_with('.') || device || name.contains(['<', '>', '"', '|', '?', '*']))
        .then_some(NameError::NotPortable)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_folders_first_and_describes_links() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("b.txt"), b"12345").expect("write");
        std::fs::create_dir(dir.path().join("z-folder")).expect("mkdir");
        std::fs::write(dir.path().join("a.txt"), b"").expect("write");
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(dir.path().join("z-folder"), dir.path().join("link-dir"))
                .expect("link");
            std::os::unix::fs::symlink(dir.path().join("missing"), dir.path().join("dangling"))
                .expect("link");
        }

        let listing = list_dir(dir.path(), MAX_LOCAL_ENTRIES).expect("list");
        assert!(!listing.truncated);
        assert_eq!(listing.hidden, 0);
        let mut names: Vec<_> = listing.entries.iter().map(|e| e.name.as_str()).collect();
        names.sort_unstable();
        #[cfg(unix)]
        assert_eq!(names, ["a.txt", "b.txt", "dangling", "link-dir", "z-folder"]);
        let b = listing.entries.iter().find(|e| e.name == "b.txt").expect("b");
        assert_eq!((b.size, b.is_dir, b.is_symlink), (5, false, false));
        assert!(b.modified.is_some());
        #[cfg(unix)]
        {
            let link = listing
                .entries
                .iter()
                .find(|e| e.name == "link-dir")
                .expect("link");
            assert!(link.is_dir && link.is_symlink);
            let dangling = listing.entries.iter().find(|e| e.name == "dangling").expect("d");
            assert!(dangling.is_symlink && !dangling.is_dir);
        }
    }

    #[test]
    fn listing_is_bounded() {
        let dir = tempfile::tempdir().expect("tempdir");
        for i in 0..8 {
            std::fs::write(dir.path().join(format!("f{i}")), b"x").expect("write");
        }
        let listing = list_dir(dir.path(), 5).expect("list");
        assert!(listing.truncated);
        assert_eq!(listing.entries.len(), 5);
        let all = list_dir(dir.path(), 8).expect("list");
        assert!(!all.truncated);
        assert_eq!(all.entries.len(), 8);
    }

    #[test]
    fn hostile_names_are_left_out() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("fine.txt"), b"x").expect("write");
        let mut expected_hidden = 0;
        // Some file systems refuse some of these names: count only the
        // ones that could be created.
        for hostile in ["line\nbreak", "esc\u{1b}[31m", "back\\slash", "co:lon", "tab\t"] {
            if std::fs::write(dir.path().join(hostile), b"x").is_ok() {
                expected_hidden += 1;
            }
        }
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            let invalid = std::ffi::OsStr::from_bytes(b"bad\xff\xfe");
            if std::fs::write(dir.path().join(invalid), b"x").is_ok() {
                expected_hidden += 1;
            }
        }
        let listing = list_dir(dir.path(), MAX_LOCAL_ENTRIES).expect("list");
        assert_eq!(listing.hidden, expected_hidden);
        let names: Vec<_> = listing.entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["fine.txt"]);
        assert!(!format!("{listing:?}").contains("fine"));
    }

    #[test]
    fn relative_or_missing_folders_are_refused() {
        assert_eq!(
            list_dir(Path::new("relative"), MAX_LOCAL_ENTRIES),
            Err(FsError::Local(std::io::ErrorKind::InvalidInput))
        );
        let dir = tempfile::tempdir().expect("tempdir");
        assert_eq!(
            list_dir(&dir.path().join("missing"), MAX_LOCAL_ENTRIES),
            Err(FsError::Local(std::io::ErrorKind::NotFound))
        );
    }

    #[test]
    fn windows_names_are_checked() {
        for bad in [
            "report.", "CON", "nul.txt", "Com1", "lpt9.log", "a<b", "a?", "x*", "q\"y", "p|q", "aux .txt",
        ] {
            assert_eq!(windows_name_error(bad), Some(NameError::NotPortable), "{bad:?}");
        }
        for ok in [
            "report", "console", "COM0", "COM10", "LPT", "a.b", ".hidden", "nul-file", "abé",
        ] {
            assert_eq!(windows_name_error(ok), None, "{ok:?}");
        }
    }

    #[test]
    fn create_dir_checks_names_and_never_replaces() {
        let dir = tempfile::tempdir().expect("tempdir");
        let created = create_dir(dir.path(), "new").expect("mkdir");
        assert!(created.is_dir());
        assert_eq!(create_dir(dir.path(), "new"), Err(FsError::AlreadyExists));
        std::fs::write(dir.path().join("file"), b"keep").expect("write");
        assert_eq!(create_dir(dir.path(), "file"), Err(FsError::AlreadyExists));
        assert_eq!(std::fs::read(dir.path().join("file")).expect("read"), b"keep");
        for bad in ["", "..", "a/b", "../escape", " padded", "nul\0", "co:lon"] {
            assert!(
                matches!(create_dir(dir.path(), bad), Err(FsError::InvalidName(_))),
                "{bad:?}"
            );
        }
        assert!(!dir.path().parent().expect("parent").join("escape").exists());
        assert_eq!(
            create_dir(Path::new("relative"), "x"),
            Err(FsError::Local(std::io::ErrorKind::InvalidInput))
        );
    }
}
