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
//! * Transfers stream in bounded chunks ([`CHUNK_SIZE`]); memory use does
//!   not depend on the file size. Directory listings are capped at
//!   [`MAX_DIR_ENTRIES`].

use std::path::{Path, PathBuf};

use protocol_api::ByteStream;
use russh_sftp::client::SftpSession;
use russh_sftp::client::error::Error as SftpClientError;
use russh_sftp::protocol::{OpenFlags, StatusCode};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_util::sync::CancellationToken;

/// Transfer chunk size.
pub const CHUNK_SIZE: usize = 32 * 1024;
/// Maximum number of directory entries returned by [`SftpClient::list`].
pub const MAX_DIR_ENTRIES: usize = 10_000;
/// Maximum accepted remote path length.
pub const MAX_REMOTE_PATH: usize = 4096;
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

/// Returns `true` when `name` is a single, safe path component.
pub fn is_safe_name(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && name.len() <= 255
        && !name.contains(['/', '\\', ':'])
        && !name.chars().any(char::is_control)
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
        // EXCLUDE makes the server fail if the file already exists.
        let mut remote_file = self
            .session
            .open_with_flags(
                remote.as_str(),
                OpenFlags::CREATE | OpenFlags::EXCLUDE | OpenFlags::WRITE,
            )
            .await
            .map_err(|err| match map_err(err) {
                SftpError::Protocol(_) => SftpError::AlreadyExists,
                other => other,
            })?;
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
