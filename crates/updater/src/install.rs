//! Replacing the running copy with an extracted release (ADR 0018).
//!
//! Every replacement is a rename inside the installation's own volume: the
//! staging folder is created next to the installation. The running process
//! keeps its open files (Windows allows renaming a running exe or a loaded
//! DLL; macOS and Linux keep the old inode).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::{PRODUCT, UpdateError};

/// How the running copy is installed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Layout {
    /// Windows portable folder: the exe next to the FreeRDP DLLs.
    WindowsFolder {
        /// Folder of the exe.
        dir: PathBuf,
        /// The exe.
        exe: PathBuf,
    },
    /// macOS application bundle.
    MacBundle {
        /// The `.app` folder.
        bundle: PathBuf,
    },
    /// Linux binary (portable folder or copied to a `bin` folder).
    LinuxBinary {
        /// The binary.
        exe: PathBuf,
    },
}

/// Name of the staging folder created next to the installation.
const STAGING: &str = ".pearl-solutions-update";
/// Suffix of replaced Windows files, removed at the next start.
const OLD_SUFFIX: &str = ".old";

impl Layout {
    /// Layout of the running program, if it can update itself.
    pub fn current() -> Option<Self> {
        let exe = std::env::current_exe().ok()?;
        Self::detect(std::env::consts::OS, &exe)
    }

    /// Layout of `exe` on `os`. Development builds (`target/debug`,
    /// `target/release`) and unknown layouts cannot update themselves.
    pub fn detect(os: &str, exe: &Path) -> Option<Self> {
        let dir = exe.parent()?;
        let dir_name = dir.file_name().and_then(|n| n.to_str()).unwrap_or_default();
        let in_target = matches!(dir_name, "debug" | "release")
            && dir
                .parent()
                .and_then(|p| p.file_name())
                .is_some_and(|n| n == "target");
        if in_target {
            return None;
        }
        match os {
            "windows" => dir.join("freerdp3.dll").is_file().then(|| Layout::WindowsFolder {
                dir: dir.to_path_buf(),
                exe: exe.to_path_buf(),
            }),
            "macos" => {
                let contents = dir.parent().filter(|_| dir_name == "MacOS")?;
                let bundle = contents.parent().filter(|_| contents.ends_with("Contents"))?;
                bundle
                    .extension()
                    .is_some_and(|ext| ext == "app")
                    .then(|| Layout::MacBundle {
                        bundle: bundle.to_path_buf(),
                    })
            }
            "linux" => Some(Layout::LinuxBinary {
                exe: exe.to_path_buf(),
            }),
            _ => None,
        }
    }

    /// Whether macOS runs this copy from a random read-only mount (App
    /// Translocation of a quarantined app that was never moved with the
    /// Finder): it cannot be replaced in place.
    pub fn translocated(&self) -> bool {
        matches!(self, Layout::MacBundle { bundle }
            if bundle.components().any(|c| c.as_os_str() == "AppTranslocation"))
    }

    /// Staging folder (download and extraction), next to the installation.
    pub fn staging_dir(&self) -> Option<PathBuf> {
        let parent = match self {
            Layout::WindowsFolder { dir, .. } => Some(dir.as_path()),
            Layout::MacBundle { bundle } => bundle.parent(),
            Layout::LinuxBinary { exe } => exe.parent(),
        }?;
        Some(parent.join(STAGING))
    }

    /// Replaces the installation with the release extracted in `extracted`.
    /// On an error, the installation is left as it was.
    pub fn apply(&self, extracted: &Path) -> Result<(), UpdateError> {
        match self {
            Layout::WindowsFolder { dir, .. } => {
                let exe_name = format!("{PRODUCT}.exe");
                let payload = find(extracted, 2, &|p| p.is_dir() && p.join(&exe_name).is_file())
                    .ok_or(UpdateError::Malformed("archive content"))?;
                replace_files(&payload, dir)
            }
            Layout::MacBundle { bundle } => {
                let binary = Path::new("Contents").join("MacOS").join(PRODUCT);
                let payload = find(extracted, 2, &|p| {
                    p.extension().is_some_and(|e| e == "app") && p.join(&binary).is_file()
                })
                .ok_or(UpdateError::Malformed("archive content"))?;
                let staging = self.staging_dir().ok_or(UpdateError::Unsupported)?;
                let previous = staging.join("previous.app");
                if previous.exists() {
                    fs::remove_dir_all(&previous)?;
                }
                fs::rename(bundle, &previous)?;
                if let Err(err) = fs::rename(&payload, bundle) {
                    let _ = fs::rename(&previous, bundle);
                    return Err(err.into());
                }
                Ok(())
            }
            Layout::LinuxBinary { exe } => {
                let payload = find(extracted, 2, &|p| {
                    p.is_file() && p.file_name().is_some_and(|n| n == PRODUCT)
                })
                .ok_or(UpdateError::Malformed("archive content"))?;
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    fs::set_permissions(&payload, fs::Permissions::from_mode(0o755))?;
                }
                fs::rename(&payload, exe)?;
                Ok(())
            }
        }
    }

    /// Removes what a previous update left (`*.old` files, staging
    /// folder). Best effort: errors are logged.
    pub fn cleanup(&self) {
        if let Layout::WindowsFolder { dir, .. } = self {
            for folder in [dir.clone(), dir.join("licenses")] {
                let Ok(entries) = fs::read_dir(&folder) else {
                    continue;
                };
                for entry in entries.flatten() {
                    let path = entry.path();
                    if path.is_file()
                        && path.to_string_lossy().ends_with(OLD_SUFFIX)
                        && let Err(err) = fs::remove_file(&path)
                    {
                        tracing::debug!(%err, "cannot remove a replaced file yet");
                    }
                }
            }
        }
        if let Some(staging) = self.staging_dir()
            && staging.exists()
            && let Err(err) = fs::remove_dir_all(&staging)
        {
            tracing::debug!(%err, "cannot remove the update staging folder");
        }
    }

    /// Starts the installed version (after this process has shut down).
    pub fn restart(&self) -> std::io::Result<()> {
        match self {
            Layout::WindowsFolder { exe, .. } | Layout::LinuxBinary { exe } => {
                Command::new(exe).spawn().map(drop)
            }
            Layout::MacBundle { bundle } => Command::new("open").arg("-n").arg(bundle).spawn().map(drop),
        }
    }
}

/// First path under `root` (breadth first, at most `depth` levels) that
/// matches `pred`.
fn find(root: &Path, depth: usize, pred: &dyn Fn(&Path) -> bool) -> Option<PathBuf> {
    let mut level = vec![root.to_path_buf()];
    for _ in 0..depth {
        let mut next = Vec::new();
        for dir in &level {
            let mut entries: Vec<PathBuf> = fs::read_dir(dir).ok()?.flatten().map(|e| e.path()).collect();
            entries.sort();
            for path in entries {
                if pred(&path) {
                    return Some(path);
                }
                if path.is_dir() && !path.is_symlink() {
                    next.push(path);
                }
            }
        }
        level = next;
    }
    None
}

/// Files under `root`, relative to it.
fn relative_files(root: &Path) -> Result<Vec<PathBuf>, UpdateError> {
    let mut files = Vec::new();
    let mut pending = vec![PathBuf::new()];
    while let Some(relative) = pending.pop() {
        for entry in fs::read_dir(root.join(&relative))? {
            let entry = entry?;
            let kind = entry.file_type()?;
            let path = relative.join(entry.file_name());
            if kind.is_dir() {
                pending.push(path);
            } else if kind.is_file() {
                files.push(path);
            } else {
                return Err(UpdateError::UnsafeArchive(path.to_string_lossy().into_owned()));
            }
        }
    }
    files.sort();
    Ok(files)
}

fn old_path(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(OLD_SUFFIX);
    PathBuf::from(name)
}

/// Moves every file of `payload` into `dir`, renaming the file it replaces
/// to `*.old`. Undoes everything on the first error.
fn replace_files(payload: &Path, dir: &Path) -> Result<(), UpdateError> {
    let files = relative_files(payload)?;
    // (target, renamed previous file)
    let mut done: Vec<(PathBuf, Option<PathBuf>)> = Vec::new();
    let result = (|| -> Result<(), UpdateError> {
        for relative in &files {
            let target = dir.join(relative);
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent)?;
            }
            let previous = if target.exists() {
                // Only files are ever replaced (never a folder or a link).
                if !target.is_file() || target.is_symlink() {
                    return Err(UpdateError::Io(format!(
                        "{} is in the way of the new version",
                        target.display()
                    )));
                }
                let old = old_path(&target);
                if old.exists() {
                    fs::remove_file(&old)?;
                }
                fs::rename(&target, &old)?;
                Some(old)
            } else {
                None
            };
            if let Err(err) = fs::rename(payload.join(relative), &target) {
                if let Some(old) = &previous {
                    let _ = fs::rename(old, &target);
                }
                return Err(err.into());
            }
            done.push((target, previous));
        }
        Ok(())
    })();
    if result.is_err() {
        for (target, previous) in done.into_iter().rev() {
            let _ = fs::remove_file(&target);
            if let Some(old) = previous {
                let _ = fs::rename(old, &target);
            }
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(path: &Path, data: &str) {
        fs::create_dir_all(path.parent().expect("parent")).expect("dirs");
        fs::write(path, data).expect("write");
    }

    fn read(path: &Path) -> String {
        fs::read_to_string(path).expect("read")
    }

    #[test]
    fn layouts_are_detected() {
        let root = tempfile::tempdir().expect("dir");
        let r = root.path();

        let win = r.join("portable");
        write(&win.join("freerdp3.dll"), "dll");
        let exe = win.join("pearl-solutions-remote-client.exe");
        assert_eq!(
            Layout::detect("windows", &exe),
            Some(Layout::WindowsFolder {
                dir: win.clone(),
                exe: exe.clone()
            })
        );
        // Without the DLLs next to it (cargo build): no update.
        assert_eq!(Layout::detect("windows", &r.join("other").join("x.exe")), None);

        let bundle = r.join("Pearl Solutions Remote Client.app");
        let mac_exe = bundle.join("Contents/MacOS").join(PRODUCT);
        assert_eq!(
            Layout::detect("macos", &mac_exe),
            Some(Layout::MacBundle {
                bundle: bundle.clone()
            })
        );
        assert_eq!(Layout::detect("macos", &r.join("bin").join(PRODUCT)), None);
        assert!(!Layout::detect("macos", &mac_exe).expect("bundle").translocated());
        let moved = Path::new("/private/var/folders/x/T/AppTranslocation/0A1B/d")
            .join("Pearl Solutions Remote Client.app/Contents/MacOS")
            .join(PRODUCT);
        assert!(Layout::detect("macos", &moved).expect("bundle").translocated());

        let linux = r.join("bin").join(PRODUCT);
        assert_eq!(
            Layout::detect("linux", &linux),
            Some(Layout::LinuxBinary { exe: linux.clone() })
        );
        for dev in ["target/debug", "target/release"] {
            assert_eq!(Layout::detect("linux", &r.join(dev).join(PRODUCT)), None, "{dev}");
        }
        assert_eq!(Layout::detect("freebsd", &linux), None);
    }

    #[test]
    fn windows_files_are_replaced_and_old_ones_cleaned() {
        let root = tempfile::tempdir().expect("dir");
        let dir = root.path().join("app");
        let exe = dir.join("pearl-solutions-remote-client.exe");
        write(&exe, "old exe");
        write(&dir.join("freerdp3.dll"), "old dll");
        write(&dir.join("user-notes.txt"), "kept");
        let layout = Layout::WindowsFolder {
            dir: dir.clone(),
            exe: exe.clone(),
        };
        let extracted = root.path().join("new");
        let payload = extracted.join("pearl-solutions-remote-client-1.2.0-windows-x86_64");
        write(&payload.join("pearl-solutions-remote-client.exe"), "new exe");
        write(&payload.join("freerdp3.dll"), "new dll");
        write(&payload.join("licenses/freerdp.txt"), "licence");

        layout.apply(&extracted).expect("apply");
        assert_eq!(read(&exe), "new exe");
        assert_eq!(read(&dir.join("freerdp3.dll")), "new dll");
        assert_eq!(read(&dir.join("licenses/freerdp.txt")), "licence");
        assert_eq!(read(&dir.join("user-notes.txt")), "kept");
        assert_eq!(read(&old_path(&exe)), "old exe");

        layout.cleanup();
        assert!(!old_path(&exe).exists());
        assert!(!old_path(&dir.join("freerdp3.dll")).exists());
        assert_eq!(read(&exe), "new exe");
    }

    #[test]
    fn a_failed_windows_replacement_is_undone() {
        let root = tempfile::tempdir().expect("dir");
        let dir = root.path().join("app");
        let exe = dir.join("pearl-solutions-remote-client.exe");
        write(&exe, "old exe");
        write(&dir.join("freerdp3.dll"), "old dll");
        // A folder where the new version has a file: the rename fails.
        fs::create_dir_all(dir.join("zz-blocker/inner")).expect("dir");
        let layout = Layout::WindowsFolder {
            dir: dir.clone(),
            exe: exe.clone(),
        };
        let extracted = root.path().join("new");
        let payload = extracted.join("pkg");
        write(&payload.join("pearl-solutions-remote-client.exe"), "new exe");
        write(&payload.join("freerdp3.dll"), "new dll");
        write(&payload.join("zz-blocker"), "file");

        assert!(layout.apply(&extracted).is_err());
        assert_eq!(read(&exe), "old exe");
        assert_eq!(read(&dir.join("freerdp3.dll")), "old dll");
        assert!(!old_path(&exe).exists());
    }

    #[test]
    fn mac_bundle_is_swapped() {
        let root = tempfile::tempdir().expect("dir");
        let bundle = root.path().join("Pearl Solutions Remote Client.app");
        write(&bundle.join("Contents/MacOS").join(PRODUCT), "old");
        let layout = Layout::MacBundle {
            bundle: bundle.clone(),
        };
        let staging = layout.staging_dir().expect("staging");
        let extracted = staging.join("new");
        write(
            &extracted
                .join("Pearl Solutions Remote Client.app/Contents/MacOS")
                .join(PRODUCT),
            "new",
        );
        layout.apply(&extracted).expect("apply");
        assert_eq!(read(&bundle.join("Contents/MacOS").join(PRODUCT)), "new");
        layout.cleanup();
        assert!(!staging.exists());
        assert_eq!(read(&bundle.join("Contents/MacOS").join(PRODUCT)), "new");
    }

    #[test]
    fn linux_binary_is_replaced() {
        let root = tempfile::tempdir().expect("dir");
        let exe = root.path().join("bin").join(PRODUCT);
        write(&exe, "old");
        let layout = Layout::LinuxBinary { exe: exe.clone() };
        let extracted = layout.staging_dir().expect("staging").join("new");
        write(&extracted.join("pkg").join(PRODUCT), "new");
        layout.apply(&extracted).expect("apply");
        assert_eq!(read(&exe), "new");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&exe).expect("meta").permissions().mode() & 0o777,
                0o755
            );
        }
    }

    #[test]
    fn archives_without_the_application_are_refused() {
        let root = tempfile::tempdir().expect("dir");
        let exe = root.path().join("bin").join(PRODUCT);
        write(&exe, "old");
        let extracted = root.path().join("new");
        write(&extracted.join("pkg/README.txt"), "nothing useful");
        for layout in [
            Layout::LinuxBinary { exe: exe.clone() },
            Layout::WindowsFolder {
                dir: root.path().join("bin"),
                exe: exe.clone(),
            },
        ] {
            assert!(matches!(layout.apply(&extracted), Err(UpdateError::Malformed(_))));
        }
        assert_eq!(read(&exe), "old");
    }
}
