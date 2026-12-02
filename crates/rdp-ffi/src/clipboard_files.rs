//! File copy-paste over the RDP clipboard (MS-RDPECLIP "stream file
//! clipboard"), opt-in per profile (ADR 0013).
//!
//! This module holds the parts that do not call FreeRDP, so they can be
//! tested without a server:
//!
//! * the `FileGroupDescriptorW` wire format (a count followed by fixed-size
//!   `FILEDESCRIPTORW` records, MS-RDPECLIP 2.2.5.2.3);
//! * validation of the names a server sends: every name is checked as
//!   untrusted input and the whole list is refused when one entry is unsafe
//!   (absolute or parent paths, device names, characters that are not valid
//!   in a file name, duplicates);
//! * the list of local files offered to the server ([`collect_local_files`]);
//! * [`Download`], which writes the server's files under a destination
//!   folder, never overwriting anything.
//!
//! The protocol side (requests and responses) lives in
//! [`crate::clipboard`].

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Size of one `FILEDESCRIPTORW` record.
pub const FILE_DESCRIPTOR_SIZE: usize = 592;
/// Largest number of entries (files and folders) exchanged in one copy.
pub const MAX_CLIPBOARD_FILES: usize = 4096;
/// Largest name, in UTF-16 code units (`MAX_PATH` minus the terminator).
pub const MAX_NAME_UNITS: usize = 259;
/// Deepest folder nesting copied from this computer.
pub const MAX_LOCAL_DEPTH: usize = 32;
/// Largest chunk requested from the server or sent to it.
pub const MAX_CHUNK_BYTES: u32 = 4 * 1024 * 1024;
/// Chunk size used when downloading from the server.
pub const DOWNLOAD_CHUNK_BYTES: u32 = 512 * 1024;

/// `FD_ATTRIBUTES`: `fileAttributes` is valid.
const FD_ATTRIBUTES: u32 = 0x0000_0004;
/// `FD_WRITESTIME`: `lastWriteTime` is valid.
const FD_WRITESTIME: u32 = 0x0000_0020;
/// `FD_FILESIZE`: the size fields are valid.
const FD_FILESIZE: u32 = 0x0000_0040;
/// `FD_SHOWPROGRESSUI`: the server shows its copy progress.
const FD_SHOWPROGRESSUI: u32 = 0x0000_4000;
/// `FILE_ATTRIBUTE_DIRECTORY`.
const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x0000_0010;
/// `FILE_ATTRIBUTE_NORMAL`.
const FILE_ATTRIBUTE_NORMAL: u32 = 0x0000_0080;
/// Seconds between 1601-01-01 (FILETIME epoch) and 1970-01-01.
const FILETIME_UNIX_OFFSET_SECS: u64 = 11_644_473_600;
/// Name of the format announced for files (MS-RDPECLIP 1.3.1.2).
pub const FILE_GROUP_DESCRIPTOR_W: &str = "FileGroupDescriptorW";

// Offsets inside a `FILEDESCRIPTORW` record.
const OFF_FLAGS: usize = 0;
const OFF_ATTRIBUTES: usize = 36;
const OFF_WRITE_TIME: usize = 56;
const OFF_SIZE_HIGH: usize = 64;
const OFF_SIZE_LOW: usize = 68;
const OFF_NAME: usize = 72;
const NAME_UNITS: usize = 260;

/// A file or folder of this computer offered to the server.
#[derive(Clone, PartialEq, Eq)]
pub struct LocalFile {
    /// Path on this computer.
    pub path: PathBuf,
    /// Name relative to the copied selection, with `\` separators.
    pub name: String,
    /// A folder.
    pub is_dir: bool,
    /// Size in bytes (0 for folders).
    pub size: u64,
    /// Last modification, as a Windows FILETIME.
    pub last_write: Option<u64>,
}

impl std::fmt::Debug for LocalFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Names and paths are user data: not printed.
        f.debug_struct("LocalFile")
            .field("is_dir", &self.is_dir)
            .field("size", &self.size)
            .finish_non_exhaustive()
    }
}

/// Local files offered to the server, in the order they are announced
/// (a folder before its content).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LocalFileList {
    files: Vec<LocalFile>,
}

impl LocalFileList {
    /// Entries (files and folders).
    pub fn files(&self) -> &[LocalFile] {
        &self.files
    }

    /// Number of regular files.
    pub fn file_count(&self) -> usize {
        self.files.iter().filter(|f| !f.is_dir).count()
    }

    /// Total size of the regular files.
    pub fn total_bytes(&self) -> u64 {
        self.files.iter().map(|f| f.size).fold(0, u64::saturating_add)
    }
}

/// Why local files cannot be offered.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum LocalFilesError {
    /// Nothing to offer (no path, or only unsupported entries).
    #[error("there is nothing to copy")]
    Empty,
    /// More than [`MAX_CLIPBOARD_FILES`] entries.
    #[error("too many files and folders (at most {MAX_CLIPBOARD_FILES} at once)")]
    TooMany,
    /// Folders nested deeper than [`MAX_LOCAL_DEPTH`].
    #[error("the folders are nested too deeply")]
    TooDeep,
    /// A name that is not valid UTF-8 or too long for Windows.
    #[error("a file name is too long or cannot be represented on Windows")]
    InvalidName,
    /// Two selected items have the same name.
    #[error("two selected items have the same name")]
    DuplicateName,
    /// A file or folder could not be read.
    #[error("a file or folder could not be read")]
    Unreadable,
}

/// Converts a modification time to a Windows FILETIME (100 ns units since
/// 1601-01-01 UTC).
fn filetime(time: SystemTime) -> Option<u64> {
    let since_unix = time.duration_since(UNIX_EPOCH).ok()?;
    let secs = since_unix.as_secs().checked_add(FILETIME_UNIX_OFFSET_SECS)?;
    secs.checked_mul(10_000_000)?
        .checked_add(u64::from(since_unix.subsec_nanos() / 100))
}

/// Converts a Windows FILETIME to a modification time.
fn system_time(filetime: u64) -> Option<SystemTime> {
    let secs = (filetime / 10_000_000).checked_sub(FILETIME_UNIX_OFFSET_SECS)?;
    let nanos = u32::try_from((filetime % 10_000_000) * 100).ok()?;
    UNIX_EPOCH.checked_add(Duration::new(secs, nanos))
}

fn name_fits(name: &str) -> bool {
    !name.is_empty() && name.encode_utf16().count() <= MAX_NAME_UNITS && !name.chars().any(char::is_control)
}

struct Collector {
    files: Vec<LocalFile>,
}

impl Collector {
    fn push(&mut self, file: LocalFile) -> Result<(), LocalFilesError> {
        if self.files.len() >= MAX_CLIPBOARD_FILES {
            return Err(LocalFilesError::TooMany);
        }
        if !name_fits(&file.name) {
            return Err(LocalFilesError::InvalidName);
        }
        self.files.push(file);
        Ok(())
    }

    fn entry(path: PathBuf, name: String, metadata: &fs::Metadata) -> LocalFile {
        LocalFile {
            path,
            name,
            is_dir: metadata.is_dir(),
            size: if metadata.is_dir() { 0 } else { metadata.len() },
            last_write: metadata.modified().ok().and_then(filetime),
        }
    }

    /// Adds the content of `dir` (named `prefix`). Symbolic links inside
    /// folders are skipped: they could point outside the selection or loop.
    fn walk(&mut self, dir: &Path, prefix: &str, depth: usize) -> Result<(), LocalFilesError> {
        if depth > MAX_LOCAL_DEPTH {
            return Err(LocalFilesError::TooDeep);
        }
        let mut children: Vec<(String, PathBuf)> = Vec::new();
        for child in fs::read_dir(dir).map_err(|_| LocalFilesError::Unreadable)? {
            let child = child.map_err(|_| LocalFilesError::Unreadable)?;
            let name = child
                .file_name()
                .into_string()
                .map_err(|_| LocalFilesError::InvalidName)?;
            children.push((name, child.path()));
            if children.len() > MAX_CLIPBOARD_FILES {
                return Err(LocalFilesError::TooMany);
            }
        }
        children.sort();
        for (name, path) in children {
            let metadata = fs::symlink_metadata(&path).map_err(|_| LocalFilesError::Unreadable)?;
            if metadata.file_type().is_symlink() || !(metadata.is_dir() || metadata.is_file()) {
                continue;
            }
            let full = format!("{prefix}\\{name}");
            let is_dir = metadata.is_dir();
            self.push(Self::entry(path.clone(), full.clone(), &metadata))?;
            if is_dir {
                self.walk(&path, &full, depth + 1)?;
            }
        }
        Ok(())
    }
}

/// Lists the files and folders selected on this computer (dropped on the
/// session or copied in the file manager), folders recursively. Selected
/// items are followed if they are symbolic links; links found inside
/// folders are skipped. Blocking I/O: never call it on the UI thread.
pub fn collect_local_files(paths: &[PathBuf]) -> Result<LocalFileList, LocalFilesError> {
    if paths.is_empty() {
        return Err(LocalFilesError::Empty);
    }
    if paths.len() > MAX_CLIPBOARD_FILES {
        return Err(LocalFilesError::TooMany);
    }
    let mut collector = Collector { files: Vec::new() };
    let mut top_names = HashSet::new();
    for path in paths {
        let metadata = fs::metadata(path).map_err(|_| LocalFilesError::Unreadable)?;
        if !(metadata.is_dir() || metadata.is_file()) {
            continue;
        }
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or(LocalFilesError::InvalidName)?
            .to_owned();
        if !top_names.insert(name.to_lowercase()) {
            return Err(LocalFilesError::DuplicateName);
        }
        let is_dir = metadata.is_dir();
        collector.push(Collector::entry(path.clone(), name.clone(), &metadata))?;
        if is_dir {
            collector.walk(path, &name, 1)?;
        }
    }
    if collector.files.is_empty() {
        return Err(LocalFilesError::Empty);
    }
    Ok(LocalFileList {
        files: collector.files,
    })
}

/// Encodes local files as `FileGroupDescriptorW` data.
pub fn encode_file_list(list: &LocalFileList) -> Vec<u8> {
    let count = u32::try_from(list.files.len()).unwrap_or(u32::MAX);
    let mut out = Vec::with_capacity(4 + list.files.len() * FILE_DESCRIPTOR_SIZE);
    out.extend_from_slice(&count.to_le_bytes());
    for file in list.files.iter().take(count as usize) {
        let mut record = [0u8; FILE_DESCRIPTOR_SIZE];
        let mut flags = FD_ATTRIBUTES | FD_FILESIZE | FD_SHOWPROGRESSUI;
        if let Some(time) = file.last_write {
            flags |= FD_WRITESTIME;
            record[OFF_WRITE_TIME..OFF_WRITE_TIME + 8].copy_from_slice(&time.to_le_bytes());
        }
        record[OFF_FLAGS..OFF_FLAGS + 4].copy_from_slice(&flags.to_le_bytes());
        let attributes = if file.is_dir {
            FILE_ATTRIBUTE_DIRECTORY
        } else {
            FILE_ATTRIBUTE_NORMAL
        };
        record[OFF_ATTRIBUTES..OFF_ATTRIBUTES + 4].copy_from_slice(&attributes.to_le_bytes());
        let size = if file.is_dir { 0 } else { file.size };
        // Truncation intended: the size is split into two 32-bit halves.
        record[OFF_SIZE_HIGH..OFF_SIZE_HIGH + 4].copy_from_slice(&((size >> 32) as u32).to_le_bytes());
        record[OFF_SIZE_LOW..OFF_SIZE_LOW + 4].copy_from_slice(&(size as u32).to_le_bytes());
        for (i, unit) in file.name.encode_utf16().take(MAX_NAME_UNITS).enumerate() {
            let at = OFF_NAME + 2 * i;
            record[at..at + 2].copy_from_slice(&unit.to_le_bytes());
        }
        out.extend_from_slice(&record);
    }
    out
}

/// A file or folder copied on the server, with a validated relative path.
#[derive(Clone, PartialEq, Eq)]
pub struct RemoteFile {
    /// Path components (at least one), each a safe file name.
    pub components: Vec<String>,
    /// A folder.
    pub is_dir: bool,
    /// Size in bytes, when the server sent it (always 0 for folders).
    pub size: Option<u64>,
    /// Last modification time, when the server sent it.
    pub last_write: Option<SystemTime>,
}

impl std::fmt::Debug for RemoteFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RemoteFile")
            .field("depth", &self.components.len())
            .field("is_dir", &self.is_dir)
            .field("size", &self.size)
            .finish_non_exhaustive()
    }
}

/// Files copied on the server, as announced by `FileGroupDescriptorW`.
/// The index of an entry is its `lindex` in file contents requests.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RemoteFileList {
    files: Vec<RemoteFile>,
}

impl RemoteFileList {
    /// Entries, in the server's order.
    pub fn files(&self) -> &[RemoteFile] {
        &self.files
    }

    /// Top-level names (what the user copied), in order.
    pub fn top_level_names(&self) -> Vec<String> {
        let mut seen = HashSet::new();
        self.files
            .iter()
            .filter_map(|f| f.components.first())
            .filter(|name| seen.insert(name.to_lowercase()))
            .cloned()
            .collect()
    }

    /// Number of regular files.
    pub fn file_count(&self) -> usize {
        self.files.iter().filter(|f| !f.is_dir).count()
    }

    /// Total size of the regular files, when every size is known.
    pub fn total_bytes(&self) -> Option<u64> {
        self.files
            .iter()
            .filter(|f| !f.is_dir)
            .try_fold(0u64, |sum, f| f.size.map(|s| sum.saturating_add(s)))
    }
}

/// Why a server file list is refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum FileListError {
    /// Truncated or inconsistent data.
    #[error("malformed file list")]
    Malformed,
    /// No entry.
    #[error("empty file list")]
    Empty,
    /// More than [`MAX_CLIPBOARD_FILES`] entries.
    #[error("too many files")]
    TooMany,
    /// A name that is not a safe relative path.
    #[error("unsafe file name")]
    UnsafeName,
    /// Two entries with the same path, or a file used as a folder.
    #[error("conflicting file names")]
    Conflict,
}

/// Device names reserved by Windows, with or without an extension.
fn is_reserved_device_name(name: &str) -> bool {
    let stem = name
        .split('.')
        .next()
        .unwrap_or(name)
        .trim_end()
        .to_ascii_uppercase();
    matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) || ((stem.starts_with("COM") || stem.starts_with("LPT"))
        && stem.len() == 4
        && stem.as_bytes()[3].is_ascii_digit()
        && stem.as_bytes()[3] != b'0')
}

/// Whether `component` is a single, portable file name: not empty, not `.`
/// or `..`, no separator, drive or stream marker, wildcard, control
/// character or trailing dot/space, not a reserved device name.
pub fn is_safe_component(component: &str) -> bool {
    !component.is_empty()
        && component != "."
        && component != ".."
        && component.len() <= 255
        && !component
            .chars()
            .any(|c| c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*'))
        && !component.ends_with('.')
        && !component.ends_with(' ')
        && !is_reserved_device_name(component)
}

fn read_u32(record: &[u8], at: usize) -> u32 {
    let mut bytes = [0u8; 4];
    bytes.copy_from_slice(&record[at..at + 4]);
    u32::from_le_bytes(bytes)
}

fn read_u64(record: &[u8], at: usize) -> u64 {
    let mut bytes = [0u8; 8];
    bytes.copy_from_slice(&record[at..at + 8]);
    u64::from_le_bytes(bytes)
}

fn decode_record(record: &[u8]) -> Result<RemoteFile, FileListError> {
    let flags = read_u32(record, OFF_FLAGS);
    let attributes = read_u32(record, OFF_ATTRIBUTES);
    let units: Vec<u16> = record[OFF_NAME..OFF_NAME + 2 * NAME_UNITS]
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| u16::from_le_bytes(*pair))
        .collect();
    // The name must be terminated inside its 260-unit field.
    let end = units
        .iter()
        .position(|u| *u == 0)
        .ok_or(FileListError::Malformed)?;
    let name = String::from_utf16(&units[..end]).map_err(|_| FileListError::UnsafeName)?;
    let components: Vec<String> = name.split('\\').map(str::to_owned).collect();
    if !components.iter().all(|c| is_safe_component(c)) {
        return Err(FileListError::UnsafeName);
    }
    let is_dir = flags & FD_ATTRIBUTES != 0 && attributes & FILE_ATTRIBUTE_DIRECTORY != 0;
    let size = (flags & FD_FILESIZE != 0).then(|| {
        (u64::from(read_u32(record, OFF_SIZE_HIGH)) << 32) | u64::from(read_u32(record, OFF_SIZE_LOW))
    });
    let last_write = (flags & FD_WRITESTIME != 0)
        .then(|| system_time(read_u64(record, OFF_WRITE_TIME)))
        .flatten();
    Ok(RemoteFile {
        components,
        is_dir,
        size: if is_dir { Some(0) } else { size },
        last_write,
    })
}

/// Decodes and validates `FileGroupDescriptorW` data received from the
/// server. The whole list is refused if any entry is unsafe.
pub fn decode_file_list(data: &[u8]) -> Result<RemoteFileList, FileListError> {
    if data.len() < 4 {
        return Err(FileListError::Malformed);
    }
    let count = read_u32(data, 0) as usize;
    if count == 0 {
        return Err(FileListError::Empty);
    }
    if count > MAX_CLIPBOARD_FILES {
        return Err(FileListError::TooMany);
    }
    let needed = count
        .checked_mul(FILE_DESCRIPTOR_SIZE)
        .and_then(|n| n.checked_add(4))
        .ok_or(FileListError::Malformed)?;
    if data.len() < needed {
        return Err(FileListError::Malformed);
    }
    let files = data[4..needed]
        .as_chunks::<FILE_DESCRIPTOR_SIZE>()
        .0
        .iter()
        .map(|record| decode_record(record))
        .collect::<Result<Vec<_>, _>>()?;
    // Case-insensitive, as on Windows and macOS: two entries never map to
    // the same local path, and a file is never used as a folder.
    let key = |components: &[String]| components.join("\\").to_lowercase();
    let mut paths = HashSet::new();
    let mut file_paths = HashSet::new();
    for file in &files {
        if !paths.insert(key(&file.components)) {
            return Err(FileListError::Conflict);
        }
        if !file.is_dir {
            file_paths.insert(key(&file.components));
        }
    }
    for file in &files {
        for depth in 1..file.components.len() {
            if file_paths.contains(&key(&file.components[..depth])) {
                return Err(FileListError::Conflict);
            }
        }
    }
    Ok(RemoteFileList { files })
}

/// Serves the content of offered local files to the server, one open file
/// at a time.
#[derive(Debug, Default)]
pub(crate) struct FileServer {
    open: Option<(usize, File)>,
}

impl FileServer {
    /// Reads up to `len` bytes of entry `index` at `position`. Only regular
    /// files of the current offer are served.
    pub(crate) fn read(
        &mut self,
        list: &LocalFileList,
        index: usize,
        position: u64,
        len: u32,
    ) -> io::Result<Vec<u8>> {
        let entry = list
            .files
            .get(index)
            .filter(|f| !f.is_dir)
            .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))?;
        if self.open.as_ref().is_none_or(|(open, _)| *open != index) {
            self.open = None;
            let file = File::open(&entry.path)?;
            if !file.metadata()?.is_file() {
                return Err(io::Error::from(io::ErrorKind::InvalidInput));
            }
            self.open = Some((index, file));
        }
        let Some((_, file)) = self.open.as_mut() else {
            return Err(io::Error::from(io::ErrorKind::NotFound));
        };
        file.seek(SeekFrom::Start(position))?;
        let len = len.min(MAX_CHUNK_BYTES) as usize;
        let mut buffer = Vec::with_capacity(len);
        file.take(len as u64).read_to_end(&mut buffer)?;
        Ok(buffer)
    }

    /// Current size of entry `index` (it may have changed since the offer).
    pub(crate) fn size(list: &LocalFileList, index: usize) -> io::Result<u64> {
        let entry = list
            .files
            .get(index)
            .filter(|f| !f.is_dir)
            .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))?;
        Ok(fs::metadata(&entry.path)?.len())
    }

    /// Closes the open file (new offer or channel closed).
    pub(crate) fn close(&mut self) {
        self.open = None;
    }
}

/// `FILECONTENTS_SIZE` request flag.
pub(crate) const FILECONTENTS_SIZE: u32 = 0x0000_0001;
/// `FILECONTENTS_RANGE` request flag.
pub(crate) const FILECONTENTS_RANGE: u32 = 0x0000_0002;

/// A file contents request to send to the server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ContentsRequest {
    pub(crate) stream_id: u32,
    pub(crate) list_index: u32,
    pub(crate) flags: u32,
    pub(crate) position: u64,
    pub(crate) size: u32,
}

/// Progress of a download.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DownloadProgress {
    /// Files written completely.
    pub files_done: usize,
    /// Files to write.
    pub files_total: usize,
    /// Bytes written.
    pub bytes_done: u64,
    /// Bytes to write (known sizes only).
    pub bytes_total: u64,
}

/// Why a download stopped.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DownloadError {
    /// The server refused or failed a request.
    #[error("the remote computer did not send the file")]
    Refused,
    /// The server sent more data than requested or than the file size.
    #[error("the remote computer sent unexpected data")]
    Protocol,
    /// Writing on this computer failed.
    #[error("the files could not be written in the destination folder")]
    Write,
    /// No free name for an item in the destination folder.
    #[error("a file with the same name already exists")]
    NameTaken,
    /// The remote clipboard changed or the session ended.
    #[error("the copy was interrupted (the remote clipboard changed or the session ended)")]
    Interrupted,
    /// The user cancelled the copy.
    #[error("the copy was cancelled")]
    Cancelled,
}

/// What [`Download::next`] wants to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DownloadStep {
    /// Send this request and wait for its response.
    Request(ContentsRequest),
    /// Every entry was written.
    Done,
}

struct PartFile {
    file: File,
    part: PathBuf,
    target: PathBuf,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Waiting {
    Nothing,
    Size { stream_id: u32 },
    Range { stream_id: u32, requested: u32 },
}

/// Writes the files of a [`RemoteFileList`] under a destination folder.
///
/// * Each top-level item gets a name that is free in the destination
///   (`name (2).ext` …); nothing is ever overwritten.
/// * A file is written to a hidden `.name.part` file and renamed once
///   complete; an interrupted download removes its partial file and keeps
///   the files already completed.
/// * Data is accepted only for the request in flight, never beyond the
///   size announced by the server.
pub(crate) struct Download {
    list: RemoteFileList,
    /// Local path of each entry.
    targets: Vec<PathBuf>,
    /// Top-level items created, for the user.
    saved: Vec<PathBuf>,
    /// Sizes learnt from the server (index-aligned).
    sizes: Vec<Option<u64>>,
    current: usize,
    position: u64,
    waiting: Waiting,
    part: Option<PartFile>,
    next_stream: u32,
    progress: DownloadProgress,
}

impl std::fmt::Debug for Download {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Download")
            .field("progress", &self.progress)
            .finish_non_exhaustive()
    }
}

/// `name (n).ext` for `n >= 2`.
fn numbered_name(name: &str, n: u32) -> String {
    match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() => format!("{stem} ({n}).{ext}"),
        _ => format!("{name} ({n})"),
    }
}

/// A name for `name` that is free in `dir` and not in `taken`.
fn free_name(dir: &Path, name: &str, taken: &HashSet<String>) -> Result<String, DownloadError> {
    for n in 1..=1000u32 {
        let candidate = if n == 1 {
            name.to_owned()
        } else {
            numbered_name(name, n)
        };
        let path = dir.join(&candidate);
        let part = dir.join(format!(".{candidate}.part"));
        if !taken.contains(&candidate.to_lowercase())
            && fs::symlink_metadata(&path).is_err()
            && fs::symlink_metadata(&part).is_err()
        {
            return Ok(candidate);
        }
    }
    Err(DownloadError::NameTaken)
}

impl Download {
    /// Plans the download of `list` into `destination` (created if
    /// missing). Blocking I/O.
    pub(crate) fn new(
        list: RemoteFileList,
        destination: &Path,
        first_stream: u32,
    ) -> Result<Self, DownloadError> {
        fs::create_dir_all(destination).map_err(|_| DownloadError::Write)?;
        let mut taken = HashSet::new();
        let mut renamed: Vec<(String, String)> = Vec::new();
        let mut targets = Vec::with_capacity(list.files.len());
        for file in &list.files {
            let top = &file.components[0];
            let local_top = match renamed
                .iter()
                .find(|(remote, _)| remote.eq_ignore_ascii_case(top))
            {
                Some((_, local)) => local.clone(),
                None => {
                    let local = free_name(destination, top, &taken)?;
                    taken.insert(local.to_lowercase());
                    renamed.push((top.clone(), local.clone()));
                    local
                }
            };
            let mut target = destination.join(local_top);
            for component in &file.components[1..] {
                target.push(component);
            }
            targets.push(target);
        }
        let sizes = list.files.iter().map(|f| f.size).collect();
        let progress = DownloadProgress {
            files_done: 0,
            files_total: list.file_count(),
            bytes_done: 0,
            bytes_total: list
                .files
                .iter()
                .filter(|f| !f.is_dir)
                .filter_map(|f| f.size)
                .fold(0, u64::saturating_add),
        };
        Ok(Self {
            saved: renamed
                .into_iter()
                .map(|(_, local)| destination.join(local))
                .collect(),
            list,
            targets,
            sizes,
            current: 0,
            position: 0,
            waiting: Waiting::Nothing,
            part: None,
            next_stream: first_stream,
            progress,
        })
    }

    /// Progress so far.
    pub(crate) fn progress(&self) -> DownloadProgress {
        self.progress
    }

    /// Top-level items written (or being written) in the destination.
    pub(crate) fn saved(&self) -> &[PathBuf] {
        &self.saved
    }

    /// Top-level items that exist on disk now (completed files and
    /// created folders).
    pub(crate) fn existing(&self) -> Vec<PathBuf> {
        self.saved.iter().filter(|p| p.exists()).cloned().collect()
    }

    fn stream_id(&mut self) -> u32 {
        let id = self.next_stream;
        self.next_stream = self.next_stream.wrapping_add(1);
        id
    }

    fn range_request(&mut self, index: usize) -> ContentsRequest {
        let size = self.sizes[index].unwrap_or(0);
        let remaining = size.saturating_sub(self.position);
        let chunk =
            u32::try_from(remaining.min(u64::from(DOWNLOAD_CHUNK_BYTES))).unwrap_or(DOWNLOAD_CHUNK_BYTES);
        let stream_id = self.stream_id();
        self.waiting = Waiting::Range {
            stream_id,
            requested: chunk,
        };
        ContentsRequest {
            stream_id,
            list_index: u32::try_from(index).unwrap_or(u32::MAX),
            flags: FILECONTENTS_RANGE,
            position: self.position,
            size: chunk,
        }
    }

    fn finish_file(&mut self) -> Result<(), DownloadError> {
        let Some(part) = self.part.take() else {
            return Ok(());
        };
        let PartFile { file, part, target } = part;
        let synced = file.sync_all();
        drop(file);
        if synced.is_err() {
            let _ = fs::remove_file(&part);
            return Err(DownloadError::Write);
        }
        if let Some(time) = self.list.files[self.current].last_write
            && let Ok(file) = File::options().write(true).open(&part)
        {
            let _ = file.set_modified(time);
        }
        if fs::symlink_metadata(&target).is_ok() {
            let _ = fs::remove_file(&part);
            return Err(DownloadError::NameTaken);
        }
        if fs::rename(&part, &target).is_err() {
            let _ = fs::remove_file(&part);
            return Err(DownloadError::Write);
        }
        self.progress.files_done += 1;
        self.current += 1;
        self.position = 0;
        Ok(())
    }

    /// Creates folders and opens files until a request to the server is
    /// needed. Blocking I/O.
    pub(crate) fn next(&mut self) -> Result<DownloadStep, DownloadError> {
        if self.waiting != Waiting::Nothing {
            return Err(DownloadError::Protocol);
        }
        loop {
            let Some(file) = self.list.files.get(self.current) else {
                return Ok(DownloadStep::Done);
            };
            let target = self.targets[self.current].clone();
            if file.is_dir {
                match fs::create_dir(&target) {
                    Ok(()) => {}
                    Err(err) if err.kind() == io::ErrorKind::AlreadyExists && target.is_dir() => {}
                    Err(_) => return Err(DownloadError::Write),
                }
                self.current += 1;
                continue;
            }
            if self.part.is_none() {
                if let Some(parent) = target.parent() {
                    fs::create_dir_all(parent).map_err(|_| DownloadError::Write)?;
                }
                let name = target
                    .file_name()
                    .and_then(|n| n.to_str())
                    .ok_or(DownloadError::Write)?;
                let part = target.with_file_name(format!(".{name}.part"));
                let handle = File::options()
                    .write(true)
                    .create_new(true)
                    .open(&part)
                    .map_err(|err| {
                        if err.kind() == io::ErrorKind::AlreadyExists {
                            DownloadError::NameTaken
                        } else {
                            DownloadError::Write
                        }
                    })?;
                self.part = Some(PartFile {
                    file: handle,
                    part,
                    target,
                });
                self.position = 0;
            }
            match self.sizes[self.current] {
                None => {
                    let stream_id = self.stream_id();
                    self.waiting = Waiting::Size { stream_id };
                    return Ok(DownloadStep::Request(ContentsRequest {
                        stream_id,
                        list_index: u32::try_from(self.current).unwrap_or(u32::MAX),
                        flags: FILECONTENTS_SIZE,
                        position: 0,
                        size: 8,
                    }));
                }
                Some(size) if self.position >= size => self.finish_file()?,
                Some(_) => return Ok(DownloadStep::Request(self.range_request(self.current))),
            }
        }
    }

    /// Handles the server's response to the request in flight. Returns
    /// `false` when the response is not for that request (ignored).
    pub(crate) fn on_response(
        &mut self,
        stream_id: u32,
        ok: bool,
        data: &[u8],
    ) -> Result<bool, DownloadError> {
        match self.waiting {
            Waiting::Size { stream_id: expected } if expected == stream_id => {
                self.waiting = Waiting::Nothing;
                if !ok {
                    return Err(DownloadError::Refused);
                }
                let bytes: [u8; 8] = data
                    .get(..8)
                    .and_then(|d| d.try_into().ok())
                    .ok_or(DownloadError::Protocol)?;
                let size = u64::from_le_bytes(bytes);
                self.sizes[self.current] = Some(size);
                self.progress.bytes_total = self.progress.bytes_total.saturating_add(size);
                Ok(true)
            }
            Waiting::Range {
                stream_id: expected,
                requested,
            } if expected == stream_id => {
                self.waiting = Waiting::Nothing;
                if !ok {
                    return Err(DownloadError::Refused);
                }
                let size = self.sizes[self.current].ok_or(DownloadError::Protocol)?;
                let len = data.len() as u64;
                if len > u64::from(requested) || self.position.saturating_add(len) > size {
                    return Err(DownloadError::Protocol);
                }
                if len == 0 {
                    // The file shrank on the server: keep what was sent.
                    self.sizes[self.current] = Some(self.position);
                    return Ok(true);
                }
                let part = self.part.as_mut().ok_or(DownloadError::Protocol)?;
                part.file.write_all(data).map_err(|_| DownloadError::Write)?;
                self.position += len;
                self.progress.bytes_done = self.progress.bytes_done.saturating_add(len);
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    /// Stops the download: the partial file is removed, completed files
    /// are kept.
    pub(crate) fn abort(&mut self) {
        if let Some(part) = self.part.take() {
            drop(part.file);
            let _ = fs::remove_file(&part.part);
        }
        self.waiting = Waiting::Nothing;
    }
}

impl Drop for Download {
    fn drop(&mut self) {
        self.abort();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(name: &str, is_dir: bool, size: Option<u64>) -> Vec<u8> {
        let list = LocalFileList {
            files: vec![LocalFile {
                path: PathBuf::new(),
                name: name.to_owned(),
                is_dir,
                size: size.unwrap_or(0),
                last_write: None,
            }],
        };
        let mut bytes = encode_file_list(&list)[4..].to_vec();
        if size.is_none() {
            let flags = read_u32(&bytes, OFF_FLAGS) & !FD_FILESIZE;
            bytes[..4].copy_from_slice(&flags.to_le_bytes());
        }
        bytes
    }

    fn list(records: &[Vec<u8>]) -> Vec<u8> {
        let mut data = u32::try_from(records.len())
            .expect("count")
            .to_le_bytes()
            .to_vec();
        for r in records {
            data.extend_from_slice(r);
        }
        data
    }

    fn names(list: &RemoteFileList) -> Vec<String> {
        list.files().iter().map(|f| f.components.join("/")).collect()
    }

    #[test]
    fn descriptor_layout_matches_the_specification() {
        assert_eq!(OFF_NAME + 2 * NAME_UNITS, FILE_DESCRIPTOR_SIZE);
        let bytes = record("a.txt", false, Some(0x1_0000_0002));
        assert_eq!(bytes.len(), FILE_DESCRIPTOR_SIZE);
        assert_eq!(read_u32(&bytes, OFF_SIZE_HIGH), 1);
        assert_eq!(read_u32(&bytes, OFF_SIZE_LOW), 2);
        assert_eq!(read_u32(&bytes, OFF_ATTRIBUTES), FILE_ATTRIBUTE_NORMAL);
        assert_eq!(&bytes[OFF_NAME..OFF_NAME + 4], &[b'a', 0, b'.', 0]);
    }

    #[test]
    fn local_selection_round_trips_through_the_wire_format() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().join("Tools");
        fs::create_dir_all(root.join("sub")).expect("mkdir");
        fs::write(root.join("run.bat"), b"echo").expect("write");
        fs::write(root.join("sub").join("data.bin"), vec![7u8; 1000]).expect("write");
        let single = dir.path().join("setup.exe");
        fs::write(&single, b"MZ").expect("write");

        let local = collect_local_files(&[root.clone(), single.clone()]).expect("collect");
        assert_eq!(local.file_count(), 3);
        assert_eq!(local.total_bytes(), 4 + 1000 + 2);
        let decoded = decode_file_list(&encode_file_list(&local)).expect("decode");
        assert_eq!(
            names(&decoded),
            vec![
                "Tools",
                "Tools/run.bat",
                "Tools/sub",
                "Tools/sub/data.bin",
                "setup.exe"
            ]
        );
        assert_eq!(decoded.top_level_names(), vec!["Tools", "setup.exe"]);
        assert_eq!(decoded.total_bytes(), Some(1006));
        assert!(decoded.files()[0].is_dir);
        assert!(decoded.files()[4].last_write.is_some());
    }

    #[test]
    fn local_selection_limits_are_enforced() {
        let dir = tempfile::tempdir().expect("tempdir");
        assert_eq!(collect_local_files(&[]), Err(LocalFilesError::Empty));
        assert_eq!(
            collect_local_files(&[dir.path().join("missing")]),
            Err(LocalFilesError::Unreadable)
        );
        let a = dir.path().join("a");
        let b = dir.path().join("b");
        fs::create_dir_all(&a).expect("mkdir");
        fs::create_dir_all(&b).expect("mkdir");
        fs::write(a.join("same.txt"), b"1").expect("write");
        fs::write(b.join("SAME.txt"), b"2").expect("write");
        assert_eq!(
            collect_local_files(&[a.join("same.txt"), b.join("SAME.txt")]),
            Err(LocalFilesError::DuplicateName)
        );
        let long = dir.path().join("x".repeat(200));
        fs::create_dir_all(long.join("y".repeat(70))).expect("mkdir");
        assert_eq!(collect_local_files(&[long]), Err(LocalFilesError::InvalidName));
        let mut deep = dir.path().join("deep");
        for _ in 0..=MAX_LOCAL_DEPTH {
            deep.push("d");
        }
        fs::create_dir_all(&deep).expect("mkdir");
        assert_eq!(
            collect_local_files(&[dir.path().join("deep")]),
            Err(LocalFilesError::TooDeep)
        );
    }

    #[cfg(unix)]
    #[test]
    fn symbolic_links_inside_folders_are_skipped() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().join("root");
        fs::create_dir_all(&root).expect("mkdir");
        fs::write(root.join("real.txt"), b"x").expect("write");
        std::os::unix::fs::symlink("/etc", root.join("escape")).expect("symlink");
        std::os::unix::fs::symlink(&root, root.join("loop")).expect("symlink");
        let local = collect_local_files(&[root]).expect("collect");
        let names: Vec<_> = local.files().iter().map(|f| f.name.clone()).collect();
        assert_eq!(names, vec!["root", "root\\real.txt"]);
    }

    #[test]
    fn unsafe_remote_names_are_refused() {
        for name in [
            "..\\evil.exe",
            "a\\..\\..\\b",
            "\\absolute",
            "C:\\Windows\\x",
            "C:file",
            "a/../b",
            "file.txt:stream",
            "CON",
            "nul.txt",
            "com1",
            "LPT9.log",
            "trailing.",
            "trailing ",
            "a\\\\b",
            "",
            "tab\tname",
            "wild*card",
            "q?",
        ] {
            assert_eq!(
                decode_file_list(&list(&[record(name, false, Some(1))])),
                Err(FileListError::UnsafeName),
                "{name:?}"
            );
        }
        // Ordinary names, including dots and unicode, are accepted.
        for name in [
            "a.b.c",
            ".hidden",
            "Résumé (1).pdf",
            "COM0",
            "console.log",
            "folder\\file",
        ] {
            assert!(
                decode_file_list(&list(&[record(name, false, Some(1))])).is_ok(),
                "{name:?}"
            );
        }
    }

    #[test]
    fn malformed_and_oversized_lists_are_refused() {
        assert_eq!(decode_file_list(&[]), Err(FileListError::Malformed));
        assert_eq!(decode_file_list(&[0, 0, 0, 0]), Err(FileListError::Empty));
        assert_eq!(
            decode_file_list(&(MAX_CLIPBOARD_FILES as u32 + 1).to_le_bytes()),
            Err(FileListError::TooMany)
        );
        assert_eq!(
            decode_file_list(&u32::MAX.to_le_bytes()),
            Err(FileListError::TooMany)
        );
        // Count larger than the data.
        let mut short = list(&[record("a", false, Some(1))]);
        short[0] = 2;
        assert_eq!(decode_file_list(&short), Err(FileListError::Malformed));
        // A name without terminator.
        let mut unterminated = record("a", false, Some(1));
        for unit in unterminated[OFF_NAME..].as_chunks_mut::<2>().0 {
            unit.copy_from_slice(&u16::from(b'a').to_le_bytes());
        }
        assert_eq!(
            decode_file_list(&list(&[unterminated])),
            Err(FileListError::Malformed)
        );
        // Unpaired surrogate.
        let mut surrogate = record("ab", false, Some(1));
        surrogate[OFF_NAME..OFF_NAME + 2].copy_from_slice(&0xD800u16.to_le_bytes());
        assert_eq!(
            decode_file_list(&list(&[surrogate])),
            Err(FileListError::UnsafeName)
        );
    }

    #[test]
    fn conflicting_remote_names_are_refused() {
        let duplicate = list(&[record("a.txt", false, Some(1)), record("A.TXT", false, Some(1))]);
        assert_eq!(decode_file_list(&duplicate), Err(FileListError::Conflict));
        let file_as_dir = list(&[record("a", false, Some(1)), record("a\\b", false, Some(1))]);
        assert_eq!(decode_file_list(&file_as_dir), Err(FileListError::Conflict));
        let ok = list(&[record("a", true, None), record("a\\b", false, Some(1))]);
        assert!(decode_file_list(&ok).is_ok());
    }

    /// Plays the server's side of a download from in-memory contents.
    fn serve(download: &mut Download, contents: &[&[u8]]) -> Result<(), DownloadError> {
        loop {
            match download.next()? {
                DownloadStep::Done => return Ok(()),
                DownloadStep::Request(request) => {
                    let body = contents[request.list_index as usize];
                    let reply = if request.flags == FILECONTENTS_SIZE {
                        (body.len() as u64).to_le_bytes().to_vec()
                    } else {
                        let start = usize::try_from(request.position).expect("position");
                        let end = (start + request.size as usize).min(body.len());
                        body[start..end].to_vec()
                    };
                    assert!(download.on_response(request.stream_id, true, &reply)?);
                }
            }
        }
    }

    fn remote_list(entries: &[(&str, bool, Option<u64>)]) -> RemoteFileList {
        let records: Vec<_> = entries.iter().map(|(n, d, s)| record(n, *d, *s)).collect();
        decode_file_list(&list(&records)).expect("valid list")
    }

    #[test]
    fn download_writes_every_file_without_overwriting() {
        let dir = tempfile::tempdir().expect("tempdir");
        let dest = dir.path().join("Downloads");
        fs::create_dir_all(&dest).expect("mkdir");
        fs::write(dest.join("report.pdf"), b"existing").expect("write");
        let big = vec![42u8; DOWNLOAD_CHUNK_BYTES as usize * 2 + 17];
        let list = remote_list(&[
            ("report.pdf", false, Some(5)),
            ("Tools", true, None),
            ("Tools\\bin\\app.exe", false, None),
            ("Tools\\empty.txt", false, Some(0)),
            ("big.iso", false, Some(big.len() as u64)),
        ]);
        let mut download = Download::new(list, &dest, 1).expect("plan");
        serve(&mut download, &[b"hello", b"", b"MZ\x90", b"", &big]).expect("download");

        assert_eq!(fs::read(dest.join("report.pdf")).expect("read"), b"existing");
        assert_eq!(fs::read(dest.join("report (2).pdf")).expect("read"), b"hello");
        assert_eq!(
            fs::read(dest.join("Tools").join("bin").join("app.exe")).expect("read"),
            b"MZ\x90"
        );
        assert_eq!(fs::read(dest.join("Tools").join("empty.txt")).expect("read"), b"");
        assert_eq!(fs::read(dest.join("big.iso")).expect("read"), big);
        assert_eq!(
            download.saved(),
            &[
                dest.join("report (2).pdf"),
                dest.join("Tools"),
                dest.join("big.iso")
            ]
        );
        let progress = download.progress();
        assert_eq!((progress.files_done, progress.files_total), (4, 4));
        assert_eq!(progress.bytes_done, progress.bytes_total);
        // No partial file is left behind.
        let leftovers: Vec<_> = fs::read_dir(&dest)
            .expect("read dir")
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().ends_with(".part"))
            .collect();
        assert!(leftovers.is_empty());
    }

    #[test]
    fn download_rejects_bad_responses_and_cleans_up() {
        let dir = tempfile::tempdir().expect("tempdir");
        let list = remote_list(&[("a.bin", false, Some(4))]);
        let part = dir.path().join(".a.bin.part");

        // More data than the file size.
        let mut download = Download::new(list.clone(), dir.path(), 1).expect("plan");
        let DownloadStep::Request(request) = download.next().expect("next") else {
            panic!("request expected");
        };
        assert!(part.exists());
        // A response for another stream is ignored.
        assert_eq!(
            download.on_response(request.stream_id + 1, true, b"zz"),
            Ok(false)
        );
        assert_eq!(
            download.on_response(request.stream_id, true, b"12345"),
            Err(DownloadError::Protocol)
        );
        download.abort();
        assert!(!part.exists());
        assert!(!dir.path().join("a.bin").exists());

        // Refused by the server.
        let mut download = Download::new(list.clone(), dir.path(), 1).expect("plan");
        let DownloadStep::Request(request) = download.next().expect("next") else {
            panic!("request expected");
        };
        assert_eq!(
            download.on_response(request.stream_id, false, b""),
            Err(DownloadError::Refused)
        );
        drop(download);
        assert!(!part.exists());

        // A request while another is in flight is a protocol error.
        let mut download = Download::new(list, dir.path(), 1).expect("plan");
        assert!(matches!(download.next(), Ok(DownloadStep::Request(_))));
        assert_eq!(download.next(), Err(DownloadError::Protocol));
    }

    #[test]
    fn offered_files_are_served_by_index_only() {
        let dir = tempfile::tempdir().expect("tempdir");
        let file = dir.path().join("data.bin");
        fs::write(&file, b"0123456789").expect("write");
        let local = collect_local_files(&[dir.path().to_path_buf()]).expect("collect");
        let index = local
            .files()
            .iter()
            .position(|f| f.name.ends_with("data.bin"))
            .expect("entry");
        let mut server = FileServer::default();
        assert_eq!(server.read(&local, index, 2, 3).expect("read"), b"234");
        assert_eq!(server.read(&local, index, 8, 100).expect("read"), b"89");
        assert_eq!(server.read(&local, index, 100, 10).expect("read"), b"");
        assert_eq!(FileServer::size(&local, index).expect("size"), 10);
        // Folders and indexes outside the offer are never read.
        assert!(server.read(&local, 0, 0, 10).is_err());
        assert!(server.read(&local, 99, 0, 10).is_err());
        assert!(FileServer::size(&local, 99).is_err());
    }

    #[test]
    fn filetime_conversion_round_trips() {
        let time = UNIX_EPOCH + Duration::new(1_700_000_000, 123_456_700);
        let ft = filetime(time).expect("filetime");
        assert_eq!(system_time(ft), Some(time));
        assert_eq!(system_time(0), None);
        assert_eq!(numbered_name("a.tar.gz", 2), "a.tar (2).gz");
        assert_eq!(numbered_name(".bashrc", 3), ".bashrc (3)");
        assert_eq!(numbered_name("folder", 2), "folder (2)");
    }
}
