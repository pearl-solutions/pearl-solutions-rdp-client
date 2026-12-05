//! Extraction of a downloaded release archive into a staging folder.
//!
//! Only plain files and folders with relative paths are accepted: absolute
//! paths, `..`, links and special entries fail the whole extraction. The
//! number of entries and the extracted size are capped.

use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};

use crate::UpdateError;

/// Most entries accepted in an archive.
pub const MAX_ENTRIES: usize = 10_000;
/// Most bytes accepted once extracted.
pub const MAX_EXTRACTED_BYTES: u64 = 1024 * 1024 * 1024;

/// Extracts `archive` (`.zip` or `.tar.gz`) into `dest`, which must not
/// exist yet.
pub fn extract(archive: &Path, dest: &Path) -> Result<(), UpdateError> {
    let name = archive
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or(UpdateError::Malformed("archive name"))?;
    fs::create_dir(dest)?;
    let mut budget = Budget::default();
    if name.ends_with(".zip") {
        extract_zip(archive, dest, &mut budget)
    } else if name.ends_with(".tar.gz") {
        extract_tar_gz(archive, dest, &mut budget)
    } else {
        Err(UpdateError::Malformed("archive format"))
    }
}

#[derive(Default)]
struct Budget {
    entries: usize,
    bytes: u64,
}

impl Budget {
    fn entry(&mut self) -> Result<(), UpdateError> {
        self.entries += 1;
        if self.entries > MAX_ENTRIES {
            return Err(UpdateError::TooLarge("archive content"));
        }
        Ok(())
    }

    /// Copies `reader` to a new file at `path` within the remaining budget.
    fn write_file(&mut self, reader: &mut dyn Read, path: &Path) -> Result<(), UpdateError> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut out = File::options().write(true).create_new(true).open(path)?;
        let remaining = MAX_EXTRACTED_BYTES - self.bytes;
        let copied = io::copy(&mut reader.take(remaining + 1), &mut out)?;
        if copied > remaining {
            return Err(UpdateError::TooLarge("archive content"));
        }
        self.bytes += copied;
        Ok(())
    }
}

/// `path` as a safe relative path: only normal components.
fn safe_relative(path: &Path) -> Option<PathBuf> {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => out.push(part),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    (!out.as_os_str().is_empty()).then_some(out)
}

fn unsafe_entry(name: impl Into<String>) -> UpdateError {
    let mut name: String = name.into();
    name.truncate(120);
    UpdateError::UnsafeArchive(name)
}

/// Keeps the owner's execute bit of a Unix mode (`rwxr-xr-x` or
/// `rw-r--r--`).
#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) -> Result<(), UpdateError> {
    use std::os::unix::fs::PermissionsExt;
    let mode = if mode & 0o100 != 0 { 0o755 } else { 0o644 };
    fs::set_permissions(path, fs::Permissions::from_mode(mode))?;
    Ok(())
}

#[cfg(not(unix))]
fn set_mode(_: &Path, _: u32) -> Result<(), UpdateError> {
    Ok(())
}

fn extract_zip(archive: &Path, dest: &Path, budget: &mut Budget) -> Result<(), UpdateError> {
    let mut zip =
        zip::ZipArchive::new(File::open(archive)?).map_err(|_| UpdateError::Malformed("zip archive"))?;
    if zip.len() > MAX_ENTRIES {
        return Err(UpdateError::TooLarge("archive content"));
    }
    for index in 0..zip.len() {
        budget.entry()?;
        let mut entry = zip
            .by_index(index)
            .map_err(|_| UpdateError::Malformed("zip archive"))?;
        let display = entry
            .name()
            .map(|name| name.into_owned())
            .unwrap_or_else(|_| "(invalid name)".to_owned());
        let relative = entry
            .enclosed_name()
            .and_then(|name| safe_relative(&name))
            .ok_or_else(|| unsafe_entry(display.as_str()))?;
        let path = dest.join(relative);
        if entry.is_symlink() {
            return Err(unsafe_entry(display.as_str()));
        } else if entry.is_dir() {
            fs::create_dir_all(&path)?;
        } else if entry.is_file() {
            let mode = entry.unix_mode();
            budget.write_file(&mut entry, &path)?;
            if let Some(mode) = mode {
                set_mode(&path, mode)?;
            }
        } else {
            return Err(unsafe_entry(display.as_str()));
        }
    }
    Ok(())
}

fn extract_tar_gz(archive: &Path, dest: &Path, budget: &mut Budget) -> Result<(), UpdateError> {
    let decoder = flate2::read::GzDecoder::new(File::open(archive)?);
    let mut tar = tar::Archive::new(decoder);
    let entries = tar.entries().map_err(|_| UpdateError::Malformed("tar archive"))?;
    for entry in entries {
        budget.entry()?;
        let mut entry = entry.map_err(|_| UpdateError::Malformed("tar archive"))?;
        let raw = entry
            .path()
            .map_err(|_| UpdateError::Malformed("tar archive"))?
            .into_owned();
        let relative = safe_relative(&raw).ok_or_else(|| unsafe_entry(raw.to_string_lossy()))?;
        let path = dest.join(relative);
        match entry.header().entry_type() {
            tar::EntryType::Directory => fs::create_dir_all(&path)?,
            tar::EntryType::Regular | tar::EntryType::Continuous => {
                let mode = entry.header().mode().ok();
                budget.write_file(&mut entry, &path)?;
                if let Some(mode) = mode {
                    set_mode(&path, mode)?;
                }
            }
            _ => return Err(unsafe_entry(raw.to_string_lossy())),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use zip::write::SimpleFileOptions;

    use super::*;

    fn zip_with(dir: &Path, build: impl FnOnce(&mut zip::ZipWriter<File>)) -> PathBuf {
        let path = dir.join("test.zip");
        let mut writer = zip::ZipWriter::new(File::create(&path).expect("create"));
        build(&mut writer);
        writer.finish().expect("finish");
        path
    }

    fn tar_gz_with(dir: &Path, entries: &[(&[u8], tar::EntryType, &[u8])]) -> PathBuf {
        let path = dir.join("test.tar.gz");
        let encoder =
            flate2::write::GzEncoder::new(File::create(&path).expect("create"), flate2::Compression::fast());
        let mut builder = tar::Builder::new(encoder);
        for (name, kind, data) in entries {
            let mut header = tar::Header::new_gnu();
            // Raw name: the builder itself refuses `..`, a hostile archive
            // does not.
            header.as_gnu_mut().expect("gnu").name[..name.len()].copy_from_slice(name);
            header.set_entry_type(*kind);
            header.set_size(data.len() as u64);
            header.set_mode(0o755);
            header.set_cksum();
            builder.append(&header, *data).expect("append");
        }
        builder.into_inner().expect("tar").finish().expect("gz");
        path
    }

    #[test]
    fn zip_files_and_folders_are_extracted() {
        let dir = tempfile::tempdir().expect("dir");
        let archive = zip_with(dir.path(), |zip| {
            let options = SimpleFileOptions::default().unix_permissions(0o755);
            zip.add_directory("app/licenses/", options).expect("dir");
            zip.start_file("app/app.exe", options).expect("file");
            zip.write_all(b"binary").expect("write");
            zip.start_file("app/licenses/a.txt", options).expect("file");
            zip.write_all(b"licence").expect("write");
        });
        let dest = dir.path().join("out");
        extract(&archive, &dest).expect("extract");
        assert_eq!(fs::read(dest.join("app/app.exe")).expect("read"), b"binary");
        assert_eq!(
            fs::read(dest.join("app/licenses/a.txt")).expect("read"),
            b"licence"
        );
    }

    #[test]
    fn zip_slip_and_links_are_refused() {
        let dir = tempfile::tempdir().expect("dir");
        let archive = zip_with(dir.path(), |zip| {
            zip.start_file("../evil.txt", SimpleFileOptions::default())
                .expect("file");
            zip.write_all(b"x").expect("write");
        });
        let dest = dir.path().join("out");
        assert!(matches!(
            extract(&archive, &dest),
            Err(UpdateError::UnsafeArchive(_))
        ));
        assert!(!dir.path().join("evil.txt").exists());

        let dir = tempfile::tempdir().expect("dir");
        let archive = zip_with(dir.path(), |zip| {
            zip.add_symlink("app/link", "/etc/passwd", SimpleFileOptions::default())
                .expect("link");
        });
        assert!(matches!(
            extract(&archive, &dir.path().join("out")),
            Err(UpdateError::UnsafeArchive(_))
        ));
    }

    #[test]
    fn tar_gz_files_are_extracted_with_their_mode() {
        let dir = tempfile::tempdir().expect("dir");
        let archive = tar_gz_with(
            dir.path(),
            &[
                (b"app/", tar::EntryType::Directory, b""),
                (b"app/bin", tar::EntryType::Regular, b"elf"),
            ],
        );
        let dest = dir.path().join("out");
        extract(&archive, &dest).expect("extract");
        assert_eq!(fs::read(dest.join("app/bin")).expect("read"), b"elf");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(dest.join("app/bin"))
                .expect("meta")
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o755);
        }
    }

    #[test]
    fn hostile_tar_entries_are_refused() {
        for (name, kind) in [
            (&b"../evil"[..], tar::EntryType::Regular),
            (&b"/abs/evil"[..], tar::EntryType::Regular),
            (&b"app/link"[..], tar::EntryType::Symlink),
            (&b"app/dev"[..], tar::EntryType::Char),
        ] {
            let dir = tempfile::tempdir().expect("dir");
            let archive = tar_gz_with(dir.path(), &[(name, kind, b"x")]);
            assert!(
                matches!(
                    extract(&archive, &dir.path().join("out")),
                    Err(UpdateError::UnsafeArchive(_))
                ),
                "{}",
                String::from_utf8_lossy(name)
            );
        }
    }

    #[test]
    fn malformed_archives_are_refused() {
        let dir = tempfile::tempdir().expect("dir");
        for name in ["bad.zip", "bad.tar.gz"] {
            let path = dir.path().join(name);
            fs::write(&path, b"not an archive").expect("write");
            let dest = dir.path().join(format!("out-{name}"));
            assert!(extract(&path, &dest).is_err(), "{name}");
        }
        let other = dir.path().join("x.rar");
        fs::write(&other, b"x").expect("write");
        assert!(matches!(
            extract(&other, &dir.path().join("out-rar")),
            Err(UpdateError::Malformed(_))
        ));
    }

    #[test]
    fn safe_relative_paths() {
        assert_eq!(safe_relative(Path::new("a/./b")), Some(PathBuf::from("a/b")));
        assert_eq!(safe_relative(Path::new("a/../b")), None);
        assert_eq!(safe_relative(Path::new("/a")), None);
        assert_eq!(safe_relative(Path::new(".")), None);
        assert_eq!(safe_relative(Path::new("")), None);
    }
}
