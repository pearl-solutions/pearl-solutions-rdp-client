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
//! * Downloads claim a free local name first (a numbered name when it is
//!   taken), are written to a temporary `.part` file and renamed over the
//!   claimed name when complete ([`PartFile`]); existing local files are
//!   never overwritten. A failed, cancelled or dropped download leaves no
//!   file behind.
//! * Uploads never overwrite an existing remote file. They are sent under a
//!   temporary name (`.pearl-upload-….part`) and renamed when complete: a
//!   connection lost on the way never leaves a truncated file under the
//!   real name. Servers that refuse such a name, or refuse to rename or
//!   delete it, get the file directly under its real name.
//! * File management (create folder, rename, delete) works on single
//!   path components inside one directory: names entered by the user are
//!   validated with [`validate_new_name`], existing names with
//!   [`is_safe_name`], and paths are always built with [`join_remote`].
//!   Renames and folder creation never replace an existing entry, and only
//!   empty directories can be deleted (no recursive delete).
//! * Transfers stream in bounded chunks ([`CHUNK_SIZE`]); memory use does
//!   not depend on the file size. Directory listings are capped at
//!   [`MAX_DIR_ENTRIES`] and multi-file uploads at [`MAX_UPLOAD_BATCH`].
//! * [`SftpClient`] implements the neutral [`RemoteFs`] contract of
//!   `protocol_api::files` (ADR 0021), whose rules it shares with FTP.
//!   Folder transfers ([`download_entry`], [`upload_entry`]) follow no
//!   symbolic link and are bounded by [`TreeLimits`].

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use protocol_api::files::{
    PartFile, ProgressFn, check_remote_dir, entry_path, new_entry_path, open_upload_source,
};
use protocol_api::{BoxFuture, ByteStream};
use russh_sftp::client::SftpSession;
use russh_sftp::client::error::Error as SftpClientError;
use russh_sftp::protocol::{FileType, OpenFlags, StatusCode};
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

// The neutral types and rules live in `protocol_api::files` (ADR 0021) so
// that SFTP and FTP enforce the same rules; they are re-exported here under
// their historical names.
pub use protocol_api::files::{
    FsError as SftpError, Listing, MAX_DIR_ENTRIES, MAX_NAME_LEN, MAX_REMOTE_PATH, MAX_TREE_DEPTH,
    MAX_TREE_ENTRIES, MAX_UPLOAD_BATCH, NameError, RemoteEntry, RemoteFs, TransferProgress as Progress,
    TreeLimits, TreeOutcome, download_entry, is_safe_name, join_remote, normalize_new_name, remote_parent,
    upload_entry, validate_new_name,
};

/// Transfer chunk size.
pub const CHUNK_SIZE: usize = 32 * 1024;

fn map_err(err: SftpClientError) -> SftpError {
    match err {
        SftpClientError::Status(status) => match status.status_code {
            StatusCode::NoSuchFile => SftpError::NotFound,
            StatusCode::PermissionDenied => SftpError::PermissionDenied,
            code => SftpError::Protocol(format!("SFTP {code}")),
        },
        other => SftpError::Protocol(sanitize_message(&other.to_string())),
    }
}

fn sanitize_message(message: &str) -> String {
    message.chars().filter(|c| !c.is_control()).take(200).collect()
}

/// A new temporary name in `dir` for an upload.
fn temporary_name(dir: &str) -> Result<String, SftpError> {
    let name = format!(".pearl-upload-{}.part", uuid::Uuid::new_v4().simple());
    join_remote(dir, &name)
}

fn local_err(err: &std::io::Error) -> SftpError {
    SftpError::local(err)
}

/// Outcome of one file of [`SftpClient::upload_many`].
pub struct UploadOutcome {
    /// The local path as given by the caller.
    pub local: PathBuf,
    /// The remote path on success. A local directory gives
    /// [`SftpError::WrongType`] and an existing remote name
    /// [`SftpError::AlreadyExists`].
    pub result: Result<String, SftpError>,
}

impl std::fmt::Debug for UploadOutcome {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UploadOutcome")
            .field("ok", &self.result.is_ok())
            .finish_non_exhaustive()
    }
}

/// An SFTP session.
pub struct SftpClient {
    session: SftpSession,
    /// Directories where the server lets us rename and delete temporary
    /// files. `None` once it refused: uploads then use the real name.
    temporary_names: Mutex<Option<HashSet<String>>>,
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
        Ok(Self {
            session,
            temporary_names: Mutex::new(Some(HashSet::new())),
        })
    }

    /// Canonical home directory.
    pub async fn home(&self) -> Result<String, SftpError> {
        self.session.canonicalize(".").await.map_err(map_err)
    }

    /// Lists a directory.
    pub async fn list(&self, path: &str) -> Result<Listing, SftpError> {
        check_remote_dir(path)?;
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
                modified: metadata.mtime.map(i64::from),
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
        let mut remote_file = self.session.open(remote.as_str()).await.map_err(map_err)?;
        // Removes the claimed name and the partial file unless committed,
        // even when this future is dropped mid-transfer.
        let (part, local_file) = PartFile::create(local_dir, name)?;
        let mut local_file = tokio::fs::File::from_std(local_file);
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
        result?;
        part.commit()
    }

    /// Uploads a local file into `remote_dir`, keeping its name. Refuses to
    /// overwrite an existing remote file. Returns the remote path.
    ///
    /// The data goes to a temporary name first, renamed once complete, or
    /// straight to the real name when the server does not allow that.
    pub async fn upload(
        &self,
        local: &Path,
        remote_dir: &str,
        cancel: &CancellationToken,
        mut progress: impl FnMut(Progress) + Send,
    ) -> Result<String, SftpError> {
        let (_, remote, mut local_file, size) = open_upload_source(local, remote_dir).await?;
        if self.exists(&remote).await? {
            return Err(SftpError::AlreadyExists);
        }
        if self.allows_temporary_names(remote_dir).await? {
            let part = temporary_name(remote_dir)?;
            self.send_file(&mut local_file, size, &part, cancel, &mut progress)
                .await?;
            if self.finish_upload(&part, &remote).await? {
                return Ok(remote);
            }
            local_file.rewind().await.map_err(|e| local_err(&e))?;
        }
        self.send_file(&mut local_file, size, &remote, cancel, &mut progress)
            .await?;
        Ok(remote)
    }

    /// Whether uploads into `dir` can go through a temporary name. Tried
    /// once per directory with an empty file: finding out after the transfer
    /// would leave a full copy that this account cannot delete.
    async fn allows_temporary_names(&self, dir: &str) -> Result<bool, SftpError> {
        let mut allowed = self.temporary_names.lock().await;
        let Some(dirs) = allowed.as_mut() else {
            return Ok(false);
        };
        if dirs.contains(dir) {
            return Ok(true);
        }
        let (created, renamed) = (temporary_name(dir)?, temporary_name(dir)?);
        let flags = OpenFlags::CREATE | OpenFlags::EXCLUDE | OpenFlags::WRITE;
        // Only an answer of the server is a refusal, a timeout is not.
        let mut file = match self.session.open_with_flags(created.as_str(), flags).await {
            Ok(file) => file,
            // Maybe only this name: the next file tries again.
            Err(SftpClientError::Status(_)) => return Ok(false),
            Err(err) => return Err(map_err(err)),
        };
        let _ = file.shutdown().await;
        let can_rename = match self.session.rename(created.as_str(), renamed.as_str()).await {
            Ok(()) => true,
            Err(SftpClientError::Status(_)) => false,
            Err(err) => return Err(map_err(err)),
        };
        let left = if can_rename { renamed } else { created };
        match self.session.remove_file(left).await {
            Ok(()) if can_rename => {
                dirs.insert(dir.to_owned());
                return Ok(true);
            }
            Ok(()) | Err(SftpClientError::Status(_)) => {}
            Err(err) => return Err(map_err(err)),
        }
        *allowed = None;
        Ok(false)
    }

    /// Gives the complete upload `part` its real name. `false` when the
    /// server refuses to.
    async fn finish_upload(&self, part: &str, remote: &str) -> Result<bool, SftpError> {
        // One at a time: two uploads of one name would both find it free.
        let _guard = self.temporary_names.lock().await;
        // Checked again: some servers replace the target of a rename.
        let result = match self.exists(remote).await {
            Ok(true) => Err(SftpError::AlreadyExists),
            Ok(false) => match self.session.rename(part, remote).await {
                Ok(()) => return Ok(true),
                Err(err) => {
                    let refused = matches!(err, SftpClientError::Status(_));
                    match self.explain_failure(map_err(err), remote).await {
                        // Renamed after all, but the answer came too late.
                        SftpError::AlreadyExists if matches!(self.exists(part).await, Ok(false)) => {
                            return Ok(true);
                        }
                        SftpError::AlreadyExists => Err(SftpError::AlreadyExists),
                        _ if refused => Ok(false),
                        err => Err(err),
                    }
                }
            },
            Err(err) => Err(err),
        };
        let _ = self.session.remove_file(part).await;
        result
    }

    /// Sends `local_file` to the new remote file `path`, removed again when
    /// the transfer fails. The caller checked that `path` is free, so that a
    /// server ignoring EXCLUDE cannot make us write into (and, on failure,
    /// delete) an existing file.
    async fn send_file(
        &self,
        local_file: &mut tokio::fs::File,
        size: u64,
        path: &str,
        cancel: &CancellationToken,
        progress: &mut (impl FnMut(Progress) + Send),
    ) -> Result<(), SftpError> {
        let total = Some(size);
        // EXCLUDE makes the server fail if the file already exists.
        let opened = self
            .session
            .open_with_flags(path, OpenFlags::CREATE | OpenFlags::EXCLUDE | OpenFlags::WRITE)
            .await;
        let mut remote_file = match opened {
            Ok(file) => file,
            Err(err) => return Err(self.explain_failure(map_err(err), path).await),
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
        if result.is_err() {
            let _ = remote_file.shutdown().await;
            let _ = self.session.remove_file(path).await;
        }
        result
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
    ///
    /// `name` is checked with [`is_safe_name`] (folder uploads keep local
    /// names as they are); names typed by the user are checked by the
    /// caller with [`validate_new_name`].
    pub async fn create_dir(&self, dir: &str, name: &str) -> Result<String, SftpError> {
        let path = entry_path(dir, name)?;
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

/// The neutral file system of a files session. Each method is the
/// inherent method of the same name; folders go through
/// [`download_entry`] and [`upload_entry`].
impl RemoteFs for SftpClient {
    fn home(&self) -> BoxFuture<'_, Result<String, SftpError>> {
        Box::pin(SftpClient::home(self))
    }

    fn list<'a>(&'a self, path: &'a str) -> BoxFuture<'a, Result<Listing, SftpError>> {
        Box::pin(SftpClient::list(self, path))
    }

    fn download<'a>(
        &'a self,
        remote_dir: &'a str,
        name: &'a str,
        local_dir: &'a Path,
        cancel: &'a CancellationToken,
        progress: ProgressFn<'a>,
    ) -> BoxFuture<'a, Result<PathBuf, SftpError>> {
        Box::pin(SftpClient::download(
            self, remote_dir, name, local_dir, cancel, progress,
        ))
    }

    fn upload<'a>(
        &'a self,
        local: &'a Path,
        remote_dir: &'a str,
        cancel: &'a CancellationToken,
        progress: ProgressFn<'a>,
    ) -> BoxFuture<'a, Result<String, SftpError>> {
        Box::pin(SftpClient::upload(self, local, remote_dir, cancel, progress))
    }

    fn create_dir<'a>(&'a self, dir: &'a str, name: &'a str) -> BoxFuture<'a, Result<String, SftpError>> {
        Box::pin(SftpClient::create_dir(self, dir, name))
    }

    fn rename<'a>(
        &'a self,
        dir: &'a str,
        from: &'a str,
        to: &'a str,
    ) -> BoxFuture<'a, Result<String, SftpError>> {
        Box::pin(SftpClient::rename(self, dir, from, to))
    }

    fn remove_file<'a>(&'a self, dir: &'a str, name: &'a str) -> BoxFuture<'a, Result<(), SftpError>> {
        Box::pin(SftpClient::remove_file(self, dir, name))
    }

    fn remove_empty_dir<'a>(&'a self, dir: &'a str, name: &'a str) -> BoxFuture<'a, Result<(), SftpError>> {
        Box::pin(SftpClient::remove_empty_dir(self, dir, name))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn neutral_rules_are_re_exported() {
        // The rules themselves are tested in `protocol_api::files`.
        assert!(is_safe_name("file.txt"));
        assert!(!is_safe_name("../x"));
        assert_eq!(join_remote("/", "f").expect("join"), "/f");
        assert_eq!(remote_parent("/a/b"), "/a");
        assert!(matches!(entry_path("", "f"), Err(SftpError::UnsafeName)));
        assert_eq!(CHUNK_SIZE, 32 * 1024);
    }

    #[test]
    fn upload_outcome_debug_hides_the_path() {
        let outcome = UploadOutcome {
            local: PathBuf::from("/home/secret-user/a.txt"),
            result: Ok("/srv/secret".into()),
        };
        assert!(!format!("{outcome:?}").contains("secret"));
    }
}
