//! SFTP browsing and transfers over an SSH channel (`russh-sftp`).
//!
//! The engine only needs a byte stream (an SSH channel running the `sftp`
//! subsystem), so it does not depend on the SSH engine.
//!
//! Safety rules:
//! * Remote names are untrusted: names containing path separators,
//!   control characters, `.` or `..` are hidden from listings and refused
//!   for downloads, so a server cannot make us write outside the chosen
//!   local directory.
//! * Downloads are written to a temporary `.part` file and renamed when
//!   complete; existing local files are never overwritten (a numbered name
//!   is chosen instead).
//! * Uploads never overwrite an existing remote file.
//! * File management (create folder, rename, delete) works on single
//!   path components inside one directory: names entered by the user are
//!   validated with [`validate_new_name`], existing names with
//!   [`is_safe_name`], and paths are always built with [`join_remote`].
//!   Renames and folder creation never replace an existing entry, and only
//!   empty directories can be deleted (no recursive delete).
//! * Transfers stream in bounded chunks ([`CHUNK_SIZE`]); memory use does
//!   not depend on the file size. Directory listings are capped at
//!   [`MAX_DIR_ENTRIES`] and multi-file uploads at [`MAX_UPLOAD_BATCH`].

use std::path::{Path, PathBuf};

use protocol_api::ByteStream;
use russh_sftp::client::SftpSession;
use russh_sftp::client::error::Error as SftpClientError;
use russh_sftp::protocol::{FileType, OpenFlags, StatusCode};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_util::sync::CancellationToken;

/// Transfer chunk size.
pub const CHUNK_SIZE: usize = 32 * 1024;
/// Maximum number of directory entries returned by [`SftpClient::list`].
pub const MAX_DIR_ENTRIES: usize = 10_000;
/// Maximum accepted remote path length.
pub const MAX_REMOTE_PATH: usize = 4096;
/// Maximum length of a single file name, in bytes.
pub const MAX_NAME_LEN: usize = 255;
/// Maximum number of local files accepted by [`SftpClient::upload_many`].
pub const MAX_UPLOAD_BATCH: usize = 100;
/// Maximum number of attempts to find a free local file name.
const MAX_NAME_ATTEMPTS: u32 = 1000;

/// SFTP errors (displayable, without file contents).
#[derive(Debug, thiserror::Error)]
pub enum SftpError {
    /// The remote path does not exist.
    #[error("no such file or directory")]
    NotFound,
    /// Permission denied by the server.
    #[error("permission denied")]
    PermissionDenied,
    /// The destination already exists.
    #[error("the destination already exists")]
    AlreadyExists,
    /// A remote or local name was refused for safety reasons.
    #[error("unsafe or invalid file name")]
    UnsafeName,
    /// A name entered by the user is not valid.
    #[error("{0}")]
    InvalidName(NameError),
    /// The directory is not empty (recursive delete is not supported).
    #[error("the folder is not empty (only empty folders can be deleted)")]
    NotEmpty,
    /// Too many files in one multi-file upload.
    #[error("too many files at once (maximum {MAX_UPLOAD_BATCH})")]
    TooManyFiles,
    /// The transfer was cancelled.
    #[error("the transfer was cancelled")]
    Cancelled,
    /// The path is a directory where a file was expected (or the reverse).
    #[error("unexpected file type")]
    WrongType,
    /// Local file system error.
    #[error("local file error: {0}")]
    Local(std::io::ErrorKind),
    /// Protocol or connection error.
    #[error("SFTP error: {0}")]
    Protocol(String),
}

fn map_err(err: SftpClientError) -> SftpError {
    match err {
        SftpClientError::Status(status) => match status.status_code {
            StatusCode::NoSuchFile => SftpError::NotFound,
            StatusCode::PermissionDenied => SftpError::PermissionDenied,
            code => SftpError::Protocol(code.to_string()),
        },
        other => SftpError::Protocol(sanitize_message(&other.to_string())),
    }
}

fn sanitize_message(message: &str) -> String {
    message.chars().filter(|c| !c.is_control()).take(200).collect()
}

fn local_err(err: &std::io::Error) -> SftpError {
    SftpError::Local(err.kind())
}

/// A remote directory entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteEntry {
    /// Name (validated, single path component).
    pub name: String,
    /// Directory.
    pub is_dir: bool,
    /// Symbolic link.
    pub is_symlink: bool,
    /// Size in bytes (0 when unknown).
    pub size: u64,
    /// Modification time (Unix seconds) when known.
    pub modified: Option<u32>,
}

/// Directory listing result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listing {
    /// Canonical path of the directory.
    pub path: String,
    /// Entries: directories first, then files, sorted by name.
    pub entries: Vec<RemoteEntry>,
    /// `true` when the listing was cut at [`MAX_DIR_ENTRIES`].
    pub truncated: bool,
}

/// Progress of a transfer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Progress {
    /// Bytes transferred.
    pub done: u64,
    /// Total bytes, when known.
    pub total: Option<u64>,
}

/// Outcome of one file of [`SftpClient::upload_many`].
#[derive(Debug)]
pub struct UploadOutcome {
    /// The local path as given by the caller.
    pub local: PathBuf,
    /// The remote path on success. A local directory gives
    /// [`SftpError::WrongType`] and an existing remote name
    /// [`SftpError::AlreadyExists`].
    pub result: Result<String, SftpError>,
}

/// Why a file name is not valid.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum NameError {
    /// Empty (or only spaces).
    #[error("the name is empty")]
    Empty,
    /// `.` or `..`.
    #[error("\".\" and \"..\" are not valid names")]
    Reserved,
    /// Longer than [`MAX_NAME_LEN`] bytes.
    #[error("the name is too long (maximum {MAX_NAME_LEN} bytes)")]
    TooLong,
    /// Contains `/`, `\`, `:` or a control character (including NUL).
    #[error("names cannot contain /, \\, : or control characters")]
    ForbiddenCharacter,
    /// Starts or ends with white space.
    #[error("names cannot start or end with spaces")]
    SurroundingWhitespace,
}

/// Checks that `name` is a single path component that can be safely used
/// both remotely and as a local file name.
fn check_component(name: &str) -> Result<(), NameError> {
    if name.is_empty() {
        return Err(NameError::Empty);
    }
    if name == "." || name == ".." {
        return Err(NameError::Reserved);
    }
    if name.len() > MAX_NAME_LEN {
        return Err(NameError::TooLong);
    }
    if name.contains(['/', '\\', ':']) || name.chars().any(char::is_control) {
        return Err(NameError::ForbiddenCharacter);
    }
    Ok(())
}

/// Returns `true` when `name` is a single, safe path component.
pub fn is_safe_name(name: &str) -> bool {
    check_component(name).is_ok()
}

/// Validates a name chosen by the user for a new entry (folder creation,
/// rename target). Stricter than [`is_safe_name`]: leading or trailing
/// white space is refused, so the name shown is the name created.
pub fn validate_new_name(name: &str) -> Result<(), NameError> {
    if name.trim().is_empty() {
        return Err(NameError::Empty);
    }
    if name.trim() != name {
        return Err(NameError::SurroundingWhitespace);
    }
    check_component(name)
}

/// Trims user input and validates it with [`validate_new_name`].
pub fn normalize_new_name(input: &str) -> Result<String, NameError> {
    let name = input.trim();
    validate_new_name(name)?;
    Ok(name.to_owned())
}

/// Validates a remote directory path received from the caller.
fn check_remote_dir(dir: &str) -> Result<(), SftpError> {
    if dir.is_empty() || dir.len() > MAX_REMOTE_PATH || dir.chars().any(char::is_control) {
        return Err(SftpError::UnsafeName);
    }
    Ok(())
}

/// Path of the existing entry `name` in `dir` (both validated).
fn entry_path(dir: &str, name: &str) -> Result<String, SftpError> {
    check_remote_dir(dir)?;
    join_remote(dir, name)
}

/// Path of a new entry `name` in `dir` (both validated, `name` strictly).
fn new_entry_path(dir: &str, name: &str) -> Result<String, SftpError> {
    validate_new_name(name).map_err(SftpError::InvalidName)?;
    entry_path(dir, name)
}

/// Joins a remote directory and a safe name.
pub fn join_remote(dir: &str, name: &str) -> Result<String, SftpError> {
    if !is_safe_name(name) {
        return Err(SftpError::UnsafeName);
    }
    let path = if dir.ends_with('/') {
        format!("{dir}{name}")
    } else {
        format!("{dir}/{name}")
    };
    if path.len() > MAX_REMOTE_PATH {
        return Err(SftpError::UnsafeName);
    }
    Ok(path)
}

/// Parent of a remote path (`/` for the root).
pub fn remote_parent(path: &str) -> String {
    let trimmed = path.trim_end_matches('/');
    match trimmed.rfind('/') {
        Some(0) | None => "/".to_owned(),
        Some(index) => trimmed[..index].to_owned(),
    }
}

/// Picks a local path in `dir` for `name` that does not exist yet.
fn free_local_path(dir: &Path, name: &str) -> Result<PathBuf, SftpError> {
    if !is_safe_name(name) {
        return Err(SftpError::UnsafeName);
    }
    let candidate = dir.join(name);
    if !candidate.exists() {
        return Ok(candidate);
    }
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i..]),
        _ => (name, ""),
    };
    for n in 1..=MAX_NAME_ATTEMPTS {
        let candidate = dir.join(format!("{stem} ({n}){ext}"));
        if !candidate.exists() {
            return Ok(candidate);
        }
    }
    Err(SftpError::AlreadyExists)
}

/// An SFTP session.
pub struct SftpClient {
    session: SftpSession,
}

impl std::fmt::Debug for SftpClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SftpClient")
    }
}

impl SftpClient {
    /// Initializes SFTP over an SSH channel running the `sftp` subsystem.
    pub async fn connect(stream: Box<dyn ByteStream>) -> Result<Self, SftpError> {
        let session = SftpSession::new(stream).await.map_err(map_err)?;
        Ok(Self { session })
    }

    /// Canonical home directory.
    pub async fn home(&self) -> Result<String, SftpError> {
        self.session.canonicalize(".").await.map_err(map_err)
    }

    /// Lists a directory.
    pub async fn list(&self, path: &str) -> Result<Listing, SftpError> {
        if path.is_empty() || path.len() > MAX_REMOTE_PATH || path.chars().any(char::is_control) {
            return Err(SftpError::UnsafeName);
        }
        let canonical = self.session.canonicalize(path).await.map_err(map_err)?;
        let dir = self.session.read_dir(canonical.as_str()).await.map_err(map_err)?;
        let mut entries = Vec::new();
        let mut truncated = false;
        for entry in dir {
            let name = entry.file_name();
            if !is_safe_name(&name) {
                continue;
            }
            if entries.len() >= MAX_DIR_ENTRIES {
                truncated = true;
                break;
            }
            let file_type = entry.file_type();
            let metadata = entry.metadata();
            entries.push(RemoteEntry {
                name,
                is_dir: file_type.is_dir(),
                is_symlink: file_type.is_symlink(),
                size: metadata.size.unwrap_or(0),
                modified: metadata.mtime,
            });
        }
        entries.sort_by(|a, b| b.is_dir.cmp(&a.is_dir).then_with(|| a.name.cmp(&b.name)));
        Ok(Listing {
            path: canonical,
            entries,
            truncated,
        })
    }

    /// Downloads `remote_dir/name` into `local_dir`. Returns the local path.
    pub async fn download(
        &self,
        remote_dir: &str,
        name: &str,
        local_dir: &Path,
        cancel: &CancellationToken,
        mut progress: impl FnMut(Progress) + Send,
    ) -> Result<PathBuf, SftpError> {
        let remote = join_remote(remote_dir, name)?;
        let metadata = self.session.metadata(remote.as_str()).await.map_err(map_err)?;
        if metadata.is_dir() {
            return Err(SftpError::WrongType);
        }
        let total = metadata.size;
        let target = free_local_path(local_dir, name)?;
        let part = target.with_file_name(format!(
            ".{}.part",
            target.file_name().and_then(|n| n.to_str()).unwrap_or("download")
        ));
        let mut remote_file = self.session.open(remote.as_str()).await.map_err(map_err)?;
        let mut local_file = tokio::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&part)
            .await
            .map_err(|e| local_err(&e))?;
        let result = async {
            let mut buf = vec![0u8; CHUNK_SIZE];
            let mut done = 0u64;
            loop {
                if cancel.is_cancelled() {
                    return Err(SftpError::Cancelled);
                }
                let n = remote_file
                    .read(&mut buf)
                    .await
                    .map_err(|e| SftpError::Protocol(sanitize_message(&e.to_string())))?;
                if n == 0 {
                    break;
                }
                local_file.write_all(&buf[..n]).await.map_err(|e| local_err(&e))?;
                done += n as u64;
                progress(Progress { done, total });
            }
            local_file.flush().await.map_err(|e| local_err(&e))?;
            local_file.sync_all().await.map_err(|e| local_err(&e))?;
            Ok(())
        }
        .await;
        drop(local_file);
        let _ = remote_file.shutdown().await;
        match result {
            Ok(()) => {
                if tokio::fs::try_exists(&target).await.unwrap_or(true) {
                    let _ = tokio::fs::remove_file(&part).await;
                    return Err(SftpError::AlreadyExists);
                }
                tokio::fs::rename(&part, &target)
                    .await
                    .map_err(|e| local_err(&e))?;
                Ok(target)
            }
            Err(err) => {
                let _ = tokio::fs::remove_file(&part).await;
                Err(err)
            }
        }
    }

    /// Uploads a local file into `remote_dir`, keeping its name. Refuses to
    /// overwrite an existing remote file. Returns the remote path.
    pub async fn upload(
        &self,
        local: &Path,
        remote_dir: &str,
        cancel: &CancellationToken,
        mut progress: impl FnMut(Progress) + Send,
    ) -> Result<String, SftpError> {
        let name = local
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or(SftpError::UnsafeName)?;
        let remote = join_remote(remote_dir, name)?;
        let metadata = tokio::fs::metadata(local).await.map_err(|e| local_err(&e))?;
        if !metadata.is_file() {
            return Err(SftpError::WrongType);
        }
        let total = Some(metadata.len());
        let mut local_file = tokio::fs::File::open(local).await.map_err(|e| local_err(&e))?;
        // Checked first so that a server ignoring EXCLUDE cannot make us
        // write into (and, on failure, delete) an existing file.
        if self.exists(&remote).await? {
            return Err(SftpError::AlreadyExists);
        }
        // EXCLUDE makes the server fail if the file already exists.
        let opened = self
            .session
            .open_with_flags(
                remote.as_str(),
                OpenFlags::CREATE | OpenFlags::EXCLUDE | OpenFlags::WRITE,
            )
            .await;
        let mut remote_file = match opened {
            Ok(file) => file,
            Err(err) => return Err(self.explain_failure(map_err(err), &remote).await),
        };
        let result = async {
            let mut buf = vec![0u8; CHUNK_SIZE];
            let mut done = 0u64;
            loop {
                if cancel.is_cancelled() {
                    return Err(SftpError::Cancelled);
                }
                let n = local_file.read(&mut buf).await.map_err(|e| local_err(&e))?;
                if n == 0 {
                    break;
                }
                remote_file
                    .write_all(&buf[..n])
                    .await
                    .map_err(|e| SftpError::Protocol(sanitize_message(&e.to_string())))?;
                done += n as u64;
                progress(Progress { done, total });
            }
            remote_file
                .shutdown()
                .await
                .map_err(|e| SftpError::Protocol(sanitize_message(&e.to_string())))?;
            Ok(())
        }
        .await;
        match result {
            Ok(()) => Ok(remote),
            Err(err) => {
                let _ = remote_file.shutdown().await;
                let _ = self.session.remove_file(remote.as_str()).await;
                Err(err)
            }
        }
    }

    /// Uploads several local files into `remote_dir`, one after the other.
    ///
    /// Each file is handled like [`SftpClient::upload`]: directories are
    /// skipped ([`SftpError::WrongType`]) and existing remote names are
    /// never overwritten ([`SftpError::AlreadyExists`]). One failure does
    /// not stop the others; after cancellation the remaining files are
    /// reported as [`SftpError::Cancelled`]. `progress` receives the index
    /// of the file in `locals`.
    pub async fn upload_many(
        &self,
        locals: &[PathBuf],
        remote_dir: &str,
        cancel: &CancellationToken,
        mut progress: impl FnMut(usize, Progress) + Send,
    ) -> Result<Vec<UploadOutcome>, SftpError> {
        if locals.len() > MAX_UPLOAD_BATCH {
            return Err(SftpError::TooManyFiles);
        }
        check_remote_dir(remote_dir)?;
        let mut outcomes = Vec::with_capacity(locals.len());
        for (index, local) in locals.iter().enumerate() {
            let result = if cancel.is_cancelled() {
                Err(SftpError::Cancelled)
            } else {
                self.upload(local, remote_dir, cancel, |p| progress(index, p))
                    .await
            };
            outcomes.push(UploadOutcome {
                local: local.clone(),
                result,
            });
        }
        Ok(outcomes)
    }

    /// Whether `path` exists (without following a final symbolic link).
    async fn exists(&self, path: &str) -> Result<bool, SftpError> {
        match self.session.symlink_metadata(path).await.map_err(map_err) {
            Ok(_) => Ok(true),
            Err(SftpError::NotFound) => Ok(false),
            Err(err) => Err(err),
        }
    }

    /// SFTP v3 servers report most failures with the generic `Failure`
    /// status. When the target now exists, report it as such.
    async fn explain_failure(&self, err: SftpError, target: &str) -> SftpError {
        match err {
            SftpError::Protocol(_) if self.exists(target).await.unwrap_or(false) => SftpError::AlreadyExists,
            other => other,
        }
    }

    /// File type of `path` (without following a final symbolic link).
    async fn entry_type(&self, path: &str) -> Result<FileType, SftpError> {
        Ok(self
            .session
            .symlink_metadata(path)
            .await
            .map_err(map_err)?
            .file_type())
    }

    /// Whether the directory `path` has entries other than `.` and `..`.
    ///
    /// `russh-sftp` reads the whole directory before returning, like
    /// [`SftpClient::list`]; the names are dropped right after the check.
    async fn has_entries(&self, path: &str) -> Result<bool, SftpError> {
        let dir = self.session.read_dir(path).await.map_err(map_err)?;
        Ok(dir.into_iter().any(|entry| {
            let name = entry.file_name();
            name != "." && name != ".."
        }))
    }

    /// Creates the directory `dir/name`. Never replaces an existing entry.
    /// Returns the new path.
    pub async fn create_dir(&self, dir: &str, name: &str) -> Result<String, SftpError> {
        let path = new_entry_path(dir, name)?;
        if self.exists(&path).await? {
            return Err(SftpError::AlreadyExists);
        }
        match self.session.create_dir(path.as_str()).await {
            Ok(()) => Ok(path),
            Err(err) => Err(self.explain_failure(map_err(err), &path).await),
        }
    }

    /// Renames `dir/from` to `dir/to` (same directory). Never replaces an
    /// existing entry; renaming to the same name does nothing. Returns the
    /// new path.
    ///
    /// On servers with case-insensitive file systems, a rename that only
    /// changes letter case is refused as [`SftpError::AlreadyExists`].
    pub async fn rename(&self, dir: &str, from: &str, to: &str) -> Result<String, SftpError> {
        let target = new_entry_path(dir, to)?;
        let source = entry_path(dir, from)?;
        if source == target {
            return Ok(target);
        }
        // Fails with `NotFound` when the source disappeared.
        self.entry_type(&source).await?;
        if self.exists(&target).await? {
            return Err(SftpError::AlreadyExists);
        }
        match self.session.rename(source.as_str(), target.as_str()).await {
            Ok(()) => Ok(target),
            Err(err) => Err(self.explain_failure(map_err(err), &target).await),
        }
    }

    /// Deletes the file (or symbolic link) `dir/name`. Directories are
    /// refused with [`SftpError::WrongType`].
    pub async fn remove_file(&self, dir: &str, name: &str) -> Result<(), SftpError> {
        let path = entry_path(dir, name)?;
        if self.entry_type(&path).await? == FileType::Dir {
            return Err(SftpError::WrongType);
        }
        self.session.remove_file(path.as_str()).await.map_err(map_err)
    }

    /// Deletes the empty directory `dir/name`. Non-empty directories are
    /// refused with [`SftpError::NotEmpty`]; there is no recursive delete.
    /// Anything other than a directory (including a symbolic link to one)
    /// is refused with [`SftpError::WrongType`].
    pub async fn remove_empty_dir(&self, dir: &str, name: &str) -> Result<(), SftpError> {
        let path = entry_path(dir, name)?;
        if self.entry_type(&path).await? != FileType::Dir {
            return Err(SftpError::WrongType);
        }
        if self.has_entries(&path).await? {
            return Err(SftpError::NotEmpty);
        }
        // `rmdir` never deletes a non-empty directory on the server either.
        match self.session.remove_dir(path.as_str()).await.map_err(map_err) {
            Ok(()) => Ok(()),
            Err(SftpError::Protocol(msg)) => match self.has_entries(&path).await {
                Ok(true) => Err(SftpError::NotEmpty),
                _ => Err(SftpError::Protocol(msg)),
            },
            Err(err) => Err(err),
        }
    }

    /// Closes the SFTP session.
    pub async fn close(self) {
        let _ = self.session.close().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn safe_names() {
        for ok in ["file.txt", "a b", ".hidden", "été", "x..y"] {
            assert!(is_safe_name(ok), "{ok}");
        }
        let long = "a".repeat(256);
        for bad in [
            "",
            ".",
            "..",
            "a/b",
            "a\\b",
            "c:",
            "a\nb",
            "\u{1b}[31m",
            long.as_str(),
        ] {
            assert!(!is_safe_name(bad), "{bad:?}");
        }
    }

    #[test]
    fn new_names_are_validated_and_trimmed() {
        for ok in ["file.txt", "a b", ".hidden", "été", "x..y", "dir"] {
            assert_eq!(validate_new_name(ok), Ok(()), "{ok}");
            assert_eq!(normalize_new_name(ok).as_deref(), Ok(ok));
        }
        assert_eq!(normalize_new_name("  report.txt \t").as_deref(), Ok("report.txt"));
        assert_eq!(validate_new_name(" x"), Err(NameError::SurroundingWhitespace));
        assert_eq!(validate_new_name("x "), Err(NameError::SurroundingWhitespace));
        let max = "a".repeat(MAX_NAME_LEN);
        assert_eq!(validate_new_name(&max), Ok(()));
        let long = "a".repeat(MAX_NAME_LEN + 1);
        // Multi-byte characters count in bytes.
        let long_multibyte = "é".repeat(MAX_NAME_LEN / 2 + 1);
        for (bad, expected) in [
            ("", NameError::Empty),
            ("  ", NameError::Empty),
            (".", NameError::Reserved),
            (" .. ", NameError::Reserved),
            ("a/b", NameError::ForbiddenCharacter),
            ("/", NameError::ForbiddenCharacter),
            ("a\\b", NameError::ForbiddenCharacter),
            ("c:", NameError::ForbiddenCharacter),
            ("a\0b", NameError::ForbiddenCharacter),
            ("a\u{7f}b", NameError::ForbiddenCharacter),
            ("\u{1b}[31m", NameError::ForbiddenCharacter),
            (long.as_str(), NameError::TooLong),
            (long_multibyte.as_str(), NameError::TooLong),
        ] {
            assert_eq!(normalize_new_name(bad), Err(expected), "{bad:?}");
        }
    }

    #[test]
    fn entry_paths_validate_the_directory() {
        assert_eq!(entry_path("/home/u", "f").expect("path"), "/home/u/f");
        assert!(matches!(entry_path("", "f"), Err(SftpError::UnsafeName)));
        assert!(matches!(entry_path("/a\nb", "f"), Err(SftpError::UnsafeName)));
        let deep = format!("/{}", "d".repeat(MAX_REMOTE_PATH));
        assert!(matches!(entry_path(&deep, "f"), Err(SftpError::UnsafeName)));
        assert!(matches!(
            new_entry_path("/home/u", " f"),
            Err(SftpError::InvalidName(NameError::SurroundingWhitespace))
        ));
    }

    #[test]
    fn join_and_parent() {
        assert_eq!(join_remote("/home/u", "f").expect("join"), "/home/u/f");
        assert_eq!(join_remote("/", "f").expect("join"), "/f");
        assert!(join_remote("/tmp", "../etc/passwd").is_err());
        assert_eq!(remote_parent("/home/u/dir"), "/home/u");
        assert_eq!(remote_parent("/home"), "/");
        assert_eq!(remote_parent("/"), "/");
        assert_eq!(remote_parent("/home/u/"), "/home");
    }

    #[test]
    fn local_names_never_overwrite() {
        let dir = tempfile::tempdir().expect("tempdir");
        assert_eq!(
            free_local_path(dir.path(), "a.txt").expect("free"),
            dir.path().join("a.txt")
        );
        std::fs::write(dir.path().join("a.txt"), b"x").expect("write");
        assert_eq!(
            free_local_path(dir.path(), "a.txt").expect("free"),
            dir.path().join("a (1).txt")
        );
        std::fs::write(dir.path().join("noext"), b"x").expect("write");
        assert_eq!(
            free_local_path(dir.path(), "noext").expect("free"),
            dir.path().join("noext (1)")
        );
        assert!(matches!(
            free_local_path(dir.path(), "../x"),
            Err(SftpError::UnsafeName)
        ));
    }
}
