//! Data left by the former product name (Remote Manager), ADR 0016.
//!
//! The configuration and data directories were renamed with the product.
//! At start-up, a former directory is moved to the new location when the
//! new one does not exist yet, so profiles, trusted hosts, saved
//! workspaces, preferences and logs are kept. Nothing is ever deleted: if
//! the move fails, the former directory keeps being used.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// Outcome of [`adopt_legacy_dir`], logged once logging is set up.
#[derive(Debug, PartialEq, Eq)]
pub enum Adoption {
    /// The new directory exists (or nothing to migrate): use it.
    Current,
    /// The former directory was moved to the new location.
    Moved,
    /// The former directory could not be moved; it is used in place.
    KeptLegacy(io::ErrorKind),
}

/// Returns the directory to use instead of `current`, moving `legacy` there
/// first when only `legacy` exists. Paths are never logged here (they
/// contain the user name); the caller logs the outcome.
pub fn adopt_legacy_dir(legacy: &Path, current: &Path) -> (PathBuf, Adoption) {
    if legacy == current || current.exists() || !legacy.is_dir() {
        return (current.to_path_buf(), Adoption::Current);
    }
    let moved = current
        .parent()
        .map_or(Ok(()), fs::create_dir_all)
        .and_then(|()| fs::rename(legacy, current));
    match moved {
        Ok(()) => (current.to_path_buf(), Adoption::Moved),
        // Another instance started at the same time may have moved it
        // first: then the new directory is the one to use.
        Err(_) if current.is_dir() && !legacy.exists() => (current.to_path_buf(), Adoption::Current),
        Err(err) => (legacy.to_path_buf(), Adoption::KeptLegacy(err.kind())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_former_directory_is_moved_with_its_content() {
        let root = tempfile::tempdir().expect("tempdir");
        let legacy = root.path().join("RemoteManager").join("data");
        let current = root.path().join("RemoteClient").join("data");
        fs::create_dir_all(&legacy).expect("mkdir");
        fs::write(legacy.join("profiles.sqlite3"), b"db").expect("write");
        let (dir, outcome) = adopt_legacy_dir(&legacy, &current);
        assert_eq!((dir.as_path(), outcome), (current.as_path(), Adoption::Moved));
        assert_eq!(fs::read(current.join("profiles.sqlite3")).expect("read"), b"db");
        assert!(!legacy.exists());
        // A second start finds the new directory.
        assert_eq!(
            adopt_legacy_dir(&legacy, &current),
            (current.clone(), Adoption::Current)
        );
    }

    #[test]
    fn an_existing_new_directory_is_never_replaced() {
        let root = tempfile::tempdir().expect("tempdir");
        let legacy = root.path().join("old");
        let current = root.path().join("new");
        fs::create_dir_all(&legacy).expect("mkdir");
        fs::create_dir_all(&current).expect("mkdir");
        fs::write(legacy.join("a"), b"old").expect("write");
        fs::write(current.join("a"), b"new").expect("write");
        assert_eq!(
            adopt_legacy_dir(&legacy, &current),
            (current.clone(), Adoption::Current)
        );
        assert_eq!(fs::read(current.join("a")).expect("read"), b"new");
        // The former directory is left untouched.
        assert_eq!(fs::read(legacy.join("a")).expect("read"), b"old");
    }

    #[test]
    fn nothing_to_migrate_uses_the_new_directory() {
        let root = tempfile::tempdir().expect("tempdir");
        let current = root.path().join("new");
        let (dir, outcome) = adopt_legacy_dir(&root.path().join("missing"), &current);
        assert_eq!((dir, outcome), (current.clone(), Adoption::Current));
        // Same path for both (macOS config and data): nothing to do.
        assert_eq!(
            adopt_legacy_dir(&current, &current),
            (current.clone(), Adoption::Current)
        );
        // A file where the former directory was expected is not moved.
        let file = root.path().join("file");
        fs::write(&file, b"x").expect("write");
        assert_eq!(adopt_legacy_dir(&file, &current).1, Adoption::Current);
        assert!(file.exists());
    }

    #[test]
    fn a_directory_moved_by_another_instance_is_used() {
        let root = tempfile::tempdir().expect("tempdir");
        let legacy = root.path().join("old");
        let current = root.path().join("new");
        // State left by an instance that moved the directory between this
        // instance's checks and its own move.
        fs::create_dir_all(&current).expect("mkdir");
        assert_eq!(
            adopt_legacy_dir(&legacy, &current),
            (current.clone(), Adoption::Current)
        );
        assert!(!legacy.exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_failed_move_keeps_using_the_former_directory() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().expect("tempdir");
        let legacy = root.path().join("old");
        fs::create_dir_all(&legacy).expect("mkdir");
        let locked = root.path().join("locked");
        fs::create_dir_all(&locked).expect("mkdir");
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o500)).expect("chmod");
        let current = locked.join("new");
        let (dir, outcome) = adopt_legacy_dir(&legacy, &current);
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o700)).expect("chmod back");
        // Running as root ignores permissions: the move then succeeds.
        if outcome == Adoption::Moved {
            return;
        }
        assert_eq!(dir, legacy);
        assert!(matches!(outcome, Adoption::KeptLegacy(_)));
        assert!(legacy.exists());
    }
}
