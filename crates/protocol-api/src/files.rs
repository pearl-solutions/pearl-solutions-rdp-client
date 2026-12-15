//! Protocol-neutral remote file system contract (ADR 0021).
//!
//! SFTP and FTP both implement [`RemoteFs`], so both enforce the same rules:
//!
//! * Remote names are untrusted. A name is a single path component checked
//!   with [`is_safe_name`]: no path separator, no control character, not
//!   `.` or `..`, at most [`MAX_NAME_LEN`] bytes. Listings drop the other
//!   names, so a server cannot make us write outside the chosen local
//!   folder. Names typed by the user go through [`validate_new_name`].
//! * Remote paths are only built with [`join_remote`] and are at most
//!   [`MAX_REMOTE_PATH`] bytes long.
//! * Existing files are never overwritten: a download claims a free local
//!   name ([`PartFile`]), an upload to a name that exists fails.
//! * Only files and **empty** folders are deleted; there is no recursive
//!   delete.
//! * Folder transfers ([`download_entry`], [`upload_entry`]) follow no
//!   symbolic link and stop at [`MAX_TREE_DEPTH`] levels and
//!   [`MAX_TREE_ENTRIES`] entries ([`TreeLimits`]). The whole folder is
//!   scanned before anything is transferred, so a folder over the limits
//!   is refused before a single file is written.
//!
//! `Debug` output of these types never contains file names or paths
//! (docs/SECURITY.md, "Logs").

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use tokio_util::sync::CancellationToken;

use crate::BoxFuture;

/// Maximum number of directory entries returned by [`RemoteFs::list`].
pub const MAX_DIR_ENTRIES: usize = 10_000;
/// Maximum accepted remote path length, in bytes.
pub const MAX_REMOTE_PATH: usize = 4096;
/// Maximum length of a single file name, in bytes.
pub const MAX_NAME_LEN: usize = 255;
/// Maximum number of local files accepted by one multi-file upload.
pub const MAX_UPLOAD_BATCH: usize = 100;
/// Maximum folder depth of one folder transfer, below the folder itself.
pub const MAX_TREE_DEPTH: usize = 32;
/// Maximum number of entries (files, folders, links) of one folder
/// transfer.
pub const MAX_TREE_ENTRIES: usize = 10_000;
/// Maximum number of attempts to find a free local file name.
const MAX_NAME_ATTEMPTS: u32 = 1000;

/// Remote file system errors (displayable; they never contain a file name,
/// a path or file contents).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum FsError {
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
    /// A folder transfer goes deeper than its depth limit.
    #[error("the folder is nested too deeply (maximum {MAX_TREE_DEPTH} levels)")]
    TooDeep,
    /// A folder transfer has more entries than its limit.
    #[error("the folder has too many entries (maximum {MAX_TREE_ENTRIES} per transfer)")]
    TooManyEntries,
    /// The transfer was cancelled.
    #[error("the transfer was cancelled")]
    Cancelled,
    /// The path is a directory where a file was expected (or the reverse).
    #[error("unexpected file type")]
    WrongType,
    /// The session holding the file system is not connected.
    #[error("the session is not connected")]
    NotConnected,
    /// Local file system error.
    #[error("local file error: {0}")]
    Local(std::io::ErrorKind),
    /// Protocol or connection error (message sanitized by the engine).
    #[error("protocol error: {0}")]
    Protocol(String),
}

impl FsError {
    /// Local file system error, keeping only its kind (never the path).
    pub fn local(err: &std::io::Error) -> Self {
        FsError::Local(err.kind())
    }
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
    /// A name Windows refuses or changes: a device name (`CON`, `NUL`...),
    /// a trailing dot, or one of `< > " | ? *`.
    #[error("this name is not allowed on Windows")]
    NotPortable,
}

/// A remote directory entry.
#[derive(Clone, PartialEq, Eq)]
pub struct RemoteEntry {
    /// Name (validated, single path component).
    pub name: String,
    /// Directory.
    pub is_dir: bool,
    /// Symbolic link (never followed by folder transfers).
    pub is_symlink: bool,
    /// Size in bytes (0 when unknown).
    pub size: u64,
    /// Modification time (Unix seconds) when known.
    pub modified: Option<i64>,
}

impl std::fmt::Debug for RemoteEntry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RemoteEntry")
            .field("is_dir", &self.is_dir)
            .field("is_symlink", &self.is_symlink)
            .field("size", &self.size)
            .field("modified", &self.modified)
            .finish_non_exhaustive()
    }
}

/// Directory listing result.
#[derive(Clone, PartialEq, Eq)]
pub struct Listing {
    /// Canonical path of the directory.
    pub path: String,
    /// Entries: directories first, then files, sorted by name.
    pub entries: Vec<RemoteEntry>,
    /// `true` when the listing was cut at [`MAX_DIR_ENTRIES`].
    pub truncated: bool,
}

impl std::fmt::Debug for Listing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Listing")
            .field("entries", &self.entries.len())
            .field("truncated", &self.truncated)
            .finish_non_exhaustive()
    }
}

/// Progress of a transfer (one file, or every file of a folder).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TransferProgress {
    /// Bytes transferred.
    pub done: u64,
    /// Total bytes, when known.
    pub total: Option<u64>,
}

/// Receives the progress of a transfer. Called often (every chunk): it
/// must be cheap and must not block.
pub type ProgressFn<'a> = &'a mut (dyn FnMut(TransferProgress) + Send);

/// A remote file system, shared by the views of one files session.
///
/// Every operation takes `&self`, so an `Arc<dyn RemoteFs>` can serve
/// several requests; an implementation serializes them if its protocol
/// needs it (FTP). Directories are given as paths (from [`Listing::path`]
/// and [`join_remote`]), entries as a single name checked by the
/// implementation with the rules of this module.
pub trait RemoteFs: Send + Sync {
    /// Canonical home directory.
    fn home(&self) -> BoxFuture<'_, Result<String, FsError>>;

    /// Lists a directory: at most [`MAX_DIR_ENTRIES`] entries, unsafe
    /// names dropped, directories first then by name.
    fn list<'a>(&'a self, path: &'a str) -> BoxFuture<'a, Result<Listing, FsError>>;

    /// Downloads the file `remote_dir/name` into the folder `local_dir`,
    /// under a free name ([`PartFile`]). Returns the local path. A
    /// directory is refused with [`FsError::WrongType`]. Cancellation, or
    /// dropping the future, removes the partial file; cancellation returns
    /// [`FsError::Cancelled`].
    fn download<'a>(
        &'a self,
        remote_dir: &'a str,
        name: &'a str,
        local_dir: &'a Path,
        cancel: &'a CancellationToken,
        progress: ProgressFn<'a>,
    ) -> BoxFuture<'a, Result<PathBuf, FsError>>;

    /// Uploads the local file `local` into `remote_dir`, keeping its name.
    /// An existing remote name fails with [`FsError::AlreadyExists`] and is
    /// never overwritten. Returns the remote path. Cancellation removes the
    /// partial remote file and returns [`FsError::Cancelled`].
    fn upload<'a>(
        &'a self,
        local: &'a Path,
        remote_dir: &'a str,
        cancel: &'a CancellationToken,
        progress: ProgressFn<'a>,
    ) -> BoxFuture<'a, Result<String, FsError>>;

    /// Creates the folder `dir/name` (`name` checked with
    /// [`is_safe_name`]: folder uploads keep local names as they are;
    /// callers check names typed by the user with [`validate_new_name`]);
    /// never replaces an existing entry. Returns the new path.
    fn create_dir<'a>(&'a self, dir: &'a str, name: &'a str) -> BoxFuture<'a, Result<String, FsError>>;

    /// Renames `dir/from` to `dir/to` in the same folder (`to` checked with
    /// [`validate_new_name`]); never replaces an existing entry. Returns
    /// the new path.
    fn rename<'a>(
        &'a self,
        dir: &'a str,
        from: &'a str,
        to: &'a str,
    ) -> BoxFuture<'a, Result<String, FsError>>;

    /// Deletes the file (or symbolic link) `dir/name`. Directories are
    /// refused with [`FsError::WrongType`].
    fn remove_file<'a>(&'a self, dir: &'a str, name: &'a str) -> BoxFuture<'a, Result<(), FsError>>;

    /// Deletes the empty folder `dir/name`; [`FsError::NotEmpty`]
    /// otherwise. There is no recursive delete.
    fn remove_empty_dir<'a>(&'a self, dir: &'a str, name: &'a str) -> BoxFuture<'a, Result<(), FsError>>;
}

/// The live file system of a files session ([`crate::SessionSurface::Files`]).
///
/// The engine fills it once connected and clears it when the connection
/// ends, so views never keep a dead connection: they ask the slot for
/// each operation.
#[derive(Default)]
pub struct FileSlot {
    fs: Mutex<Option<Arc<dyn RemoteFs>>>,
}

impl FileSlot {
    /// Creates an empty slot.
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// The file system, while the session is connected.
    pub fn get(&self) -> Option<Arc<dyn RemoteFs>> {
        self.fs.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Publishes the file system of a new connection.
    pub fn set(&self, fs: Arc<dyn RemoteFs>) {
        *self.fs.lock().unwrap_or_else(PoisonError::into_inner) = Some(fs);
    }

    /// Forgets the file system (the connection ended).
    pub fn clear(&self) {
        *self.fs.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }

    /// Whether a file system is published.
    pub fn is_connected(&self) -> bool {
        self.fs.lock().unwrap_or_else(PoisonError::into_inner).is_some()
    }
}

impl std::fmt::Debug for FileSlot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FileSlot")
            .field("connected", &self.is_connected())
            .finish()
    }
}

// ----- name and path rules ---------------------------------------------------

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

/// Validates a remote directory path received from the caller: not empty,
/// at most [`MAX_REMOTE_PATH`] bytes, no control character.
pub fn check_remote_dir(dir: &str) -> Result<(), FsError> {
    if dir.is_empty() || dir.len() > MAX_REMOTE_PATH || dir.chars().any(char::is_control) {
        return Err(FsError::UnsafeName);
    }
    Ok(())
}

/// Path of the existing entry `name` in `dir` (both validated).
pub fn entry_path(dir: &str, name: &str) -> Result<String, FsError> {
    check_remote_dir(dir)?;
    join_remote(dir, name)
}

/// Path of a new entry `name` in `dir` (both validated, `name` with
/// [`validate_new_name`]).
pub fn new_entry_path(dir: &str, name: &str) -> Result<String, FsError> {
    validate_new_name(name).map_err(FsError::InvalidName)?;
    entry_path(dir, name)
}

/// Joins a remote directory and a safe name.
pub fn join_remote(dir: &str, name: &str) -> Result<String, FsError> {
    if !is_safe_name(name) {
        return Err(FsError::UnsafeName);
    }
    let path = if dir.ends_with('/') {
        format!("{dir}{name}")
    } else {
        format!("{dir}/{name}")
    };
    if path.len() > MAX_REMOTE_PATH {
        return Err(FsError::UnsafeName);
    }
    Ok(path)
}

/// Opens the source of an upload of `local` into `remote_dir`: its name
/// must be UTF-8 and safe, and it must be a regular file. Returns the name,
/// the remote path, the open file and its size.
pub async fn open_upload_source<'a>(
    local: &'a Path,
    remote_dir: &str,
) -> Result<(&'a str, String, tokio::fs::File, u64), FsError> {
    check_remote_dir(remote_dir)?;
    let name = local
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or(FsError::UnsafeName)?;
    let remote = join_remote(remote_dir, name)?;
    let metadata = tokio::fs::metadata(local).await.map_err(|e| FsError::local(&e))?;
    if !metadata.is_file() {
        return Err(FsError::WrongType);
    }
    let file = tokio::fs::File::open(local)
        .await
        .map_err(|e| FsError::local(&e))?;
    Ok((name, remote, file, metadata.len()))
}

/// Parent of a remote path (`/` for the root).
pub fn remote_parent(path: &str) -> String {
    let trimmed = path.trim_end_matches('/');
    match trimmed.rfind('/') {
        Some(0) | None => "/".to_owned(),
        Some(index) => trimmed[..index].to_owned(),
    }
}

/// Creates an empty file in the local folder `dir` for the file `name`
/// under a name that is free: `name`, then `stem (1).ext`, `stem (2).ext`,
/// ... (the stem is shortened to stay within [`MAX_NAME_LEN`] bytes). The
/// name is claimed with `create_new`, so a local file is never overwritten,
/// even by two downloads of the same name at the same time. Returns the
/// path.
///
/// Makes quick file system calls: call it from a Tokio worker or a
/// blocking task, never from the UI thread.
pub fn create_free_local_file(dir: &Path, name: &str) -> Result<PathBuf, FsError> {
    if !is_safe_name(name) {
        return Err(FsError::UnsafeName);
    }
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i..]),
        _ => (name, ""),
    };
    claim_free_path(
        dir,
        name,
        |n| {
            let suffix = format!(" ({n}){ext}");
            format!(
                "{}{suffix}",
                truncate(stem, MAX_NAME_LEN.saturating_sub(suffix.len()))
            )
        },
        |path| {
            std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(path)
                .map(drop)
        },
    )
}

/// Like [`create_free_local_file`] for a folder: creates `name`, then
/// `name (1)`, ...
pub fn create_free_local_dir(dir: &Path, name: &str) -> Result<PathBuf, FsError> {
    if !is_safe_name(name) {
        return Err(FsError::UnsafeName);
    }
    claim_free_path(
        dir,
        name,
        |n| {
            let suffix = format!(" ({n})");
            format!(
                "{}{suffix}",
                truncate(name, MAX_NAME_LEN.saturating_sub(suffix.len()))
            )
        },
        |path| std::fs::create_dir(path),
    )
}

/// The longest prefix of `text` of at most `max` bytes.
fn truncate(text: &str, max: usize) -> &str {
    let mut end = max.min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// Creates `dir/name`, or the first free numbered name, with `create`,
/// which must fail with `AlreadyExists` when the path is taken (a dangling
/// symbolic link included).
fn claim_free_path(
    dir: &Path,
    name: &str,
    numbered: impl Fn(u32) -> String,
    create: impl Fn(&Path) -> std::io::Result<()>,
) -> Result<PathBuf, FsError> {
    for n in 0..=MAX_NAME_ATTEMPTS {
        let candidate = dir.join(if n == 0 { name.to_owned() } else { numbered(n) });
        match create(&candidate) {
            Ok(()) => return Ok(candidate),
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(err) => return Err(FsError::local(&err)),
        }
    }
    Err(FsError::AlreadyExists)
}

/// A download being written. [`PartFile::create`] claims the final name
/// at once (an empty file, [`create_free_local_file`]) and opens a hidden
/// temporary file next to it; [`PartFile::commit`] renames the temporary
/// file over the claimed name. Dropped without a commit (failure,
/// cancellation, or the transfer future dropped), it removes both files.
pub struct PartFile {
    target: PathBuf,
    part: Option<PathBuf>,
}

impl PartFile {
    /// Claims a free name for `name` in `dir` and creates the temporary
    /// file, returned open for writing. Blocking, like
    /// [`create_free_local_file`].
    pub fn create(dir: &Path, name: &str) -> Result<(Self, std::fs::File), FsError> {
        let mut this = Self {
            target: create_free_local_file(dir, name)?,
            part: None,
        };
        // A short name of its own: never longer than the limit, and a
        // leftover of a crash does not block later downloads.
        for n in 0..MAX_NAME_ATTEMPTS {
            let part = dir.join(format!(".pearl-download-{n}.part"));
            match std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&part)
            {
                Ok(file) => {
                    this.part = Some(part);
                    return Ok((this, file));
                }
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(err) => return Err(FsError::local(&err)),
            }
        }
        Err(FsError::AlreadyExists)
    }

    /// Moves the complete temporary file to the claimed name (it only
    /// replaces the empty file claimed by [`PartFile::create`]). Returns
    /// the final path. The file must be closed first.
    pub fn commit(mut self) -> Result<PathBuf, FsError> {
        let part = self
            .part
            .take()
            .ok_or(FsError::Local(std::io::ErrorKind::NotFound))?;
        if let Err(err) = std::fs::rename(&part, &self.target) {
            self.part = Some(part);
            return Err(FsError::local(&err));
        }
        Ok(std::mem::take(&mut self.target))
    }
}

impl Drop for PartFile {
    fn drop(&mut self) {
        if let Some(part) = self.part.take() {
            let _ = std::fs::remove_file(part);
        }
        if !self.target.as_os_str().is_empty() {
            let _ = std::fs::remove_file(&self.target);
        }
    }
}

impl std::fmt::Debug for PartFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PartFile")
    }
}

// ----- folder transfers ------------------------------------------------------

/// Limits of one folder transfer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TreeLimits {
    /// Folder levels allowed below the transferred folder.
    pub max_depth: usize,
    /// Entries (files, folders and links) allowed in the whole transfer.
    pub max_entries: usize,
}

impl Default for TreeLimits {
    fn default() -> Self {
        Self {
            max_depth: MAX_TREE_DEPTH,
            max_entries: MAX_TREE_ENTRIES,
        }
    }
}

/// What a transfer did. A failure of one file does not stop the others.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TreeOutcome {
    /// Files transferred.
    pub files: usize,
    /// Folders created.
    pub folders: usize,
    /// Bytes transferred.
    pub bytes: u64,
    /// Symbolic links left out (never followed).
    pub skipped_links: usize,
    /// Entries left out because of their name or type (unsafe or non
    /// UTF-8 names, devices, sockets...).
    pub skipped_other: usize,
    /// Number of files and folders that failed.
    pub failed: usize,
}

impl TreeOutcome {
    /// Whether everything was transferred.
    pub fn is_complete(&self) -> bool {
        self.failed == 0 && self.skipped_links == 0 && self.skipped_other == 0
    }
}

/// A folder of a scanned tree; index 0 is the transferred folder.
struct TreeDir<P> {
    /// Source path.
    source: P,
    parent: Option<usize>,
    name: String,
    depth: usize,
}

/// A file of a scanned tree.
struct TreeFile<P> {
    dir: usize,
    name: String,
    /// Source path (local uploads only).
    source: P,
    size: u64,
}

/// Counts one scanned entry against the limits.
fn count_entry(entries: &mut usize, limits: TreeLimits) -> Result<(), FsError> {
    *entries += 1;
    if *entries > limits.max_entries {
        return Err(FsError::TooManyEntries);
    }
    Ok(())
}

/// Progress of the whole transfer, from the progress of its current file
/// (`base` bytes were done before it). Remembers the file's progress in
/// `file_done`.
fn file_progress<'p>(
    progress: &'p mut (dyn FnMut(TransferProgress) + Send),
    base: u64,
    total: u64,
    file_done: &'p AtomicU64,
) -> impl FnMut(TransferProgress) + Send + 'p {
    move |p: TransferProgress| {
        file_done.store(p.done, Ordering::Relaxed);
        let done = base.saturating_add(p.done);
        progress(TransferProgress {
            done,
            total: Some(total.max(done)),
        });
    }
}

/// Downloads a listed entry of `remote_dir` into the local folder
/// `local_dir`. A folder (not a symbolic link) is downloaded with its
/// content into a new local folder with a free name; anything else is
/// downloaded as one file with [`RemoteFs::download`].
///
/// Folders: the tree is listed first, within `limits`
/// ([`FsError::TooDeep`], [`FsError::TooManyEntries`], nothing written);
/// symbolic links are left out; then folders are created and files
/// downloaded one after the other, each under a free local name. One
/// failure does not stop the others; cancellation stops the transfer
/// ([`FsError::Cancelled`]) and keeps the files already complete.
pub async fn download_entry<F: RemoteFs + ?Sized>(
    fs: &F,
    remote_dir: &str,
    entry: &RemoteEntry,
    local_dir: &Path,
    limits: TreeLimits,
    cancel: &CancellationToken,
    progress: ProgressFn<'_>,
) -> Result<TreeOutcome, FsError> {
    if !is_safe_name(&entry.name) {
        return Err(FsError::UnsafeName);
    }
    if !entry.is_dir || entry.is_symlink {
        let file_done = AtomicU64::new(0);
        let mut per_file = file_progress(progress, 0, entry.size, &file_done);
        fs.download(remote_dir, &entry.name, local_dir, cancel, &mut per_file)
            .await?;
        return Ok(TreeOutcome {
            files: 1,
            bytes: file_done.load(Ordering::Relaxed),
            ..TreeOutcome::default()
        });
    }

    // 1. Scan.
    let mut outcome = TreeOutcome::default();
    let mut dirs = vec![TreeDir {
        source: entry_path(remote_dir, &entry.name)?,
        parent: None,
        name: entry.name.clone(),
        depth: 0,
    }];
    let mut files: Vec<TreeFile<()>> = Vec::new();
    let mut entries = 0usize;
    let mut next = 0usize;
    while next < dirs.len() {
        if cancel.is_cancelled() {
            return Err(FsError::Cancelled);
        }
        let listing = match fs.list(&dirs[next].source).await {
            Ok(listing) => listing,
            Err(err) if next == 0 => return Err(err),
            Err(_) => {
                outcome.failed += 1;
                next += 1;
                continue;
            }
        };
        if listing.truncated {
            return Err(FsError::TooManyEntries);
        }
        for child in listing.entries {
            count_entry(&mut entries, limits)?;
            if !is_safe_name(&child.name) {
                outcome.skipped_other += 1;
            } else if child.is_symlink {
                outcome.skipped_links += 1;
            } else if child.is_dir {
                let depth = dirs[next].depth + 1;
                if depth > limits.max_depth {
                    return Err(FsError::TooDeep);
                }
                match join_remote(&dirs[next].source, &child.name) {
                    Ok(source) => dirs.push(TreeDir {
                        source,
                        parent: Some(next),
                        name: child.name,
                        depth,
                    }),
                    Err(_) => outcome.failed += 1,
                }
            } else {
                files.push(TreeFile {
                    dir: next,
                    name: child.name,
                    source: (),
                    size: child.size,
                });
            }
        }
        next += 1;
    }

    // 2. Folders, parents first (the scan is breadth-first).
    let total = files.iter().fold(0u64, |sum, f| sum.saturating_add(f.size));
    progress(TransferProgress {
        done: 0,
        total: Some(total),
    });
    let mut local_dirs: Vec<Option<PathBuf>> = Vec::with_capacity(dirs.len());
    for (index, dir) in dirs.iter().enumerate() {
        if cancel.is_cancelled() {
            return Err(FsError::Cancelled);
        }
        let parent = match dir.parent {
            None => Some(local_dir),
            Some(parent) => local_dirs.get(parent).and_then(Option::as_deref),
        };
        let Some(parent) = parent else {
            // Its parent failed (already counted).
            local_dirs.push(None);
            continue;
        };
        match create_free_local_dir(parent, &dir.name) {
            Ok(path) => {
                outcome.folders += 1;
                local_dirs.push(Some(path));
            }
            Err(err) if index == 0 => return Err(err),
            Err(_) => {
                outcome.failed += 1;
                local_dirs.push(None);
            }
        }
    }

    // 3. Files.
    let mut done = 0u64;
    for file in &files {
        if cancel.is_cancelled() {
            return Err(FsError::Cancelled);
        }
        let Some(Some(local)) = local_dirs.get(file.dir) else {
            outcome.failed += 1;
            continue;
        };
        let remote = &dirs[file.dir].source;
        let file_done = AtomicU64::new(0);
        let result = {
            let mut per_file = file_progress(&mut *progress, done, total, &file_done);
            fs.download(remote, &file.name, local, cancel, &mut per_file)
                .await
        };
        done = done.saturating_add(file_done.load(Ordering::Relaxed));
        match result {
            Ok(_) => outcome.files += 1,
            Err(FsError::Cancelled) => return Err(FsError::Cancelled),
            Err(_) => outcome.failed += 1,
        }
    }
    outcome.bytes = done;
    Ok(outcome)
}

/// Uploads the local file or folder `local` into `remote_dir`. A folder
/// (not a symbolic link) is uploaded with its content; anything else is
/// uploaded as one file with [`RemoteFs::upload`].
///
/// Folders: the local tree is scanned first, within `limits`
/// ([`FsError::TooDeep`], [`FsError::TooManyEntries`], nothing sent);
/// symbolic links, non UTF-8 or unsafe names and special files are left
/// out. The remote folder must not exist ([`FsError::AlreadyExists`]);
/// then folders are created and files uploaded one after the other. An
/// existing remote name fails for that file only; cancellation stops the
/// transfer ([`FsError::Cancelled`]).
pub async fn upload_entry<F: RemoteFs + ?Sized>(
    fs: &F,
    local: &Path,
    remote_dir: &str,
    limits: TreeLimits,
    cancel: &CancellationToken,
    progress: ProgressFn<'_>,
) -> Result<TreeOutcome, FsError> {
    check_remote_dir(remote_dir)?;
    let metadata = tokio::fs::symlink_metadata(local)
        .await
        .map_err(|e| FsError::local(&e))?;
    if !metadata.is_dir() {
        let file_done = AtomicU64::new(0);
        let mut per_file = file_progress(progress, 0, metadata.len(), &file_done);
        fs.upload(local, remote_dir, cancel, &mut per_file).await?;
        return Ok(TreeOutcome {
            files: 1,
            bytes: file_done.load(Ordering::Relaxed),
            ..TreeOutcome::default()
        });
    }
    let name = local
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|n| is_safe_name(n))
        .ok_or(FsError::UnsafeName)?
        .to_owned();

    // 1. Scan (local, bounded while reading: a huge folder is not read
    //    to the end).
    let mut outcome = TreeOutcome::default();
    let mut dirs = vec![TreeDir {
        source: local.to_path_buf(),
        parent: None,
        name,
        depth: 0,
    }];
    let mut files: Vec<TreeFile<PathBuf>> = Vec::new();
    let mut entries = 0usize;
    let mut next = 0usize;
    while next < dirs.len() {
        if cancel.is_cancelled() {
            return Err(FsError::Cancelled);
        }
        let mut reader = match tokio::fs::read_dir(&dirs[next].source).await {
            Ok(reader) => reader,
            Err(err) if next == 0 => return Err(FsError::local(&err)),
            Err(_) => {
                outcome.failed += 1;
                next += 1;
                continue;
            }
        };
        loop {
            let item = match reader.next_entry().await {
                Ok(Some(item)) => item,
                Ok(None) => break,
                Err(_) => {
                    outcome.failed += 1;
                    break;
                }
            };
            count_entry(&mut entries, limits)?;
            let Some(child) = item
                .file_name()
                .to_str()
                .filter(|n| is_safe_name(n))
                .map(str::to_owned)
            else {
                outcome.skipped_other += 1;
                continue;
            };
            // `DirEntry::file_type` does not follow symbolic links.
            let Ok(file_type) = item.file_type().await else {
                outcome.skipped_other += 1;
                continue;
            };
            if file_type.is_symlink() {
                outcome.skipped_links += 1;
            } else if file_type.is_dir() {
                let depth = dirs[next].depth + 1;
                if depth > limits.max_depth {
                    return Err(FsError::TooDeep);
                }
                dirs.push(TreeDir {
                    source: item.path(),
                    parent: Some(next),
                    name: child,
                    depth,
                });
            } else if file_type.is_file() {
                let size = item.metadata().await.map(|m| m.len()).unwrap_or(0);
                files.push(TreeFile {
                    dir: next,
                    name: child,
                    source: item.path(),
                    size,
                });
            } else {
                outcome.skipped_other += 1;
            }
        }
        next += 1;
    }

    // 2. Folders, parents first. The transferred folder must be new.
    let total = files.iter().fold(0u64, |sum, f| sum.saturating_add(f.size));
    progress(TransferProgress {
        done: 0,
        total: Some(total),
    });
    let mut remote_dirs: Vec<Option<String>> = Vec::with_capacity(dirs.len());
    for (index, dir) in dirs.iter().enumerate() {
        if cancel.is_cancelled() {
            return Err(FsError::Cancelled);
        }
        let parent = match dir.parent {
            None => Some(remote_dir),
            Some(parent) => remote_dirs.get(parent).and_then(Option::as_deref),
        };
        let Some(parent) = parent else {
            remote_dirs.push(None);
            continue;
        };
        match fs.create_dir(parent, &dir.name).await {
            Ok(path) => {
                outcome.folders += 1;
                remote_dirs.push(Some(path));
            }
            Err(err) if index == 0 => return Err(err),
            Err(_) => {
                outcome.failed += 1;
                remote_dirs.push(None);
            }
        }
    }

    // 3. Files.
    let mut done = 0u64;
    for file in &files {
        if cancel.is_cancelled() {
            return Err(FsError::Cancelled);
        }
        let Some(Some(remote)) = remote_dirs.get(file.dir) else {
            outcome.failed += 1;
            continue;
        };
        let file_done = AtomicU64::new(0);
        let result = {
            let mut per_file = file_progress(&mut *progress, done, total, &file_done);
            fs.upload(&file.source, remote, cancel, &mut per_file).await
        };
        done = done.saturating_add(file_done.load(Ordering::Relaxed));
        match result {
            Ok(_) => outcome.files += 1,
            Err(FsError::Cancelled) => return Err(FsError::Cancelled),
            Err(_) => outcome.failed += 1,
        }
    }
    outcome.bytes = done;
    Ok(outcome)
}

#[cfg(test)]
mod tests;
