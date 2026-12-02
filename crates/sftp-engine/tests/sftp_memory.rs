//! SFTP client tests against an in-memory `russh-sftp` server connected
//! through an in-process duplex pipe. No network or real file server.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};

use russh_sftp::protocol::{
    Attrs, Data, File, FileAttributes, Handle, Name, OpenFlags, Status, StatusCode, Version,
};
use sftp_engine::{MAX_UPLOAD_BATCH, NameError, Progress, SftpClient, SftpError};
use tokio_util::sync::CancellationToken;

/// Directory whose listing also contains hostile names.
const HOSTILE_DIR: &str = "/home/user";
/// Directory where every change is refused with "permission denied".
const READ_ONLY_DIR: &str = "/readonly";

#[derive(Clone)]
enum Node {
    Dir,
    File(Vec<u8>),
}

type Fs = Arc<Mutex<BTreeMap<String, Node>>>;

struct MemServer {
    fs: Fs,
    handles: HashMap<String, (String, bool)>,
    next: u32,
}

fn ok(id: u32) -> Status {
    Status {
        id,
        status_code: StatusCode::Ok,
        error_message: "Ok".into(),
        language_tag: "en-US".into(),
    }
}

fn attrs_of(node: &Node) -> FileAttributes {
    let mut attrs = FileAttributes::empty();
    match node {
        Node::Dir => {
            attrs.set_dir(true);
            attrs.permissions = Some(0o040_755);
        }
        Node::File(data) => {
            attrs.set_regular(true);
            attrs.permissions = Some(0o100_644);
            attrs.size = Some(data.len() as u64);
        }
    }
    attrs
}

fn normalize(path: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    let base = if path.starts_with('/') { "" } else { "/home/user" };
    let full = format!("{base}/{path}");
    for part in full.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            p => parts.push(p),
        }
    }
    format!("/{}", parts.join("/"))
}

fn parent_of(path: &str) -> String {
    match path.rfind('/') {
        Some(0) | None => "/".to_owned(),
        Some(index) => path[..index].to_owned(),
    }
}

fn read_only(path: &str) -> bool {
    path == READ_ONLY_DIR || path.starts_with(&format!("{READ_ONLY_DIR}/"))
}

fn has_children(fs: &BTreeMap<String, Node>, path: &str) -> bool {
    let prefix = format!("{path}/");
    fs.keys().any(|key| key.starts_with(&prefix))
}

impl russh_sftp::server::Handler for MemServer {
    type Error = StatusCode;

    fn unimplemented(&self) -> Self::Error {
        StatusCode::OpUnsupported
    }

    async fn init(&mut self, _version: u32, _ext: HashMap<String, String>) -> Result<Version, Self::Error> {
        Ok(Version::new())
    }

    async fn realpath(&mut self, id: u32, path: String) -> Result<Name, Self::Error> {
        Ok(Name {
            id,
            files: vec![File::dummy(normalize(&path))],
        })
    }

    async fn stat(&mut self, id: u32, path: String) -> Result<Attrs, Self::Error> {
        let fs = self.fs.lock().map_err(|_| StatusCode::Failure)?;
        let node = fs.get(&normalize(&path)).ok_or(StatusCode::NoSuchFile)?;
        Ok(Attrs {
            id,
            attrs: attrs_of(node),
        })
    }

    async fn lstat(&mut self, id: u32, path: String) -> Result<Attrs, Self::Error> {
        self.stat(id, path).await
    }

    async fn opendir(&mut self, id: u32, path: String) -> Result<Handle, Self::Error> {
        let path = normalize(&path);
        if !matches!(
            self.fs.lock().map_err(|_| StatusCode::Failure)?.get(&path),
            Some(Node::Dir)
        ) {
            return Err(StatusCode::NoSuchFile);
        }
        self.next += 1;
        let handle = format!("d{}", self.next);
        self.handles.insert(handle.clone(), (path, false));
        Ok(Handle { id, handle })
    }

    async fn readdir(&mut self, id: u32, handle: String) -> Result<Name, Self::Error> {
        let (dir, done) = self.handles.get_mut(&handle).ok_or(StatusCode::Failure)?;
        if *done {
            return Err(StatusCode::Eof);
        }
        *done = true;
        let prefix = if dir == "/" {
            "/".to_owned()
        } else {
            format!("{dir}/")
        };
        // Hostile names a malicious server could send, only in the home
        // directory so that other directories can be empty.
        let hostile = if dir.as_str() == HOSTILE_DIR {
            vec![
                File::new("../escape", FileAttributes::empty()),
                File::new("bad\u{1b}name", FileAttributes::empty()),
            ]
        } else {
            Vec::new()
        };
        let fs = self.fs.lock().map_err(|_| StatusCode::Failure)?;
        let mut dot = FileAttributes::empty();
        dot.set_dir(true);
        let files = [File::new(".", dot.clone()), File::new("..", dot)]
            .into_iter()
            .chain(fs.iter().filter_map(|(path, node)| {
                let rest = path.strip_prefix(&prefix)?;
                (!rest.is_empty() && !rest.contains('/')).then(|| File::new(rest, attrs_of(node)))
            }))
            .chain(hostile)
            .collect();
        Ok(Name { id, files })
    }

    async fn open(
        &mut self,
        id: u32,
        filename: String,
        pflags: OpenFlags,
        _attrs: FileAttributes,
    ) -> Result<Handle, Self::Error> {
        let path = normalize(&filename);
        let mut fs = self.fs.lock().map_err(|_| StatusCode::Failure)?;
        match fs.get(&path) {
            Some(Node::File(_)) if pflags.contains(OpenFlags::EXCLUDE) => return Err(StatusCode::Failure),
            Some(Node::Dir) => return Err(StatusCode::Failure),
            Some(Node::File(_)) => {}
            None if pflags.contains(OpenFlags::CREATE) && read_only(&path) => {
                return Err(StatusCode::PermissionDenied);
            }
            None if pflags.contains(OpenFlags::CREATE) => {
                fs.insert(path.clone(), Node::File(Vec::new()));
            }
            None => return Err(StatusCode::NoSuchFile),
        }
        self.next += 1;
        let handle = format!("f{}", self.next);
        self.handles.insert(handle.clone(), (path, false));
        Ok(Handle { id, handle })
    }

    async fn read(&mut self, id: u32, handle: String, offset: u64, len: u32) -> Result<Data, Self::Error> {
        let (path, _) = self.handles.get(&handle).ok_or(StatusCode::Failure)?;
        let fs = self.fs.lock().map_err(|_| StatusCode::Failure)?;
        let Some(Node::File(data)) = fs.get(path) else {
            return Err(StatusCode::Failure);
        };
        let start = usize::try_from(offset).map_err(|_| StatusCode::Failure)?;
        if start >= data.len() {
            return Err(StatusCode::Eof);
        }
        let end = (start + len as usize).min(data.len());
        Ok(Data {
            id,
            data: data[start..end].to_vec(),
        })
    }

    async fn write(
        &mut self,
        id: u32,
        handle: String,
        offset: u64,
        data: Vec<u8>,
    ) -> Result<Status, Self::Error> {
        let (path, _) = self.handles.get(&handle).ok_or(StatusCode::Failure)?;
        let mut fs = self.fs.lock().map_err(|_| StatusCode::Failure)?;
        let Some(Node::File(content)) = fs.get_mut(path) else {
            return Err(StatusCode::Failure);
        };
        let start = usize::try_from(offset).map_err(|_| StatusCode::Failure)?;
        if content.len() < start + data.len() {
            content.resize(start + data.len(), 0);
        }
        content[start..start + data.len()].copy_from_slice(&data);
        Ok(ok(id))
    }

    async fn fstat(&mut self, id: u32, handle: String) -> Result<Attrs, Self::Error> {
        let (path, _) = self.handles.get(&handle).ok_or(StatusCode::Failure)?.clone();
        self.stat(id, path).await
    }

    async fn close(&mut self, id: u32, handle: String) -> Result<Status, Self::Error> {
        self.handles.remove(&handle);
        Ok(ok(id))
    }

    // Like a POSIX server: `remove` refuses directories, `rmdir` refuses
    // files and non-empty directories, `mkdir` and `rename` never replace
    // an existing entry. All failures use the generic SFTP v3 statuses.
    async fn remove(&mut self, id: u32, filename: String) -> Result<Status, Self::Error> {
        let path = normalize(&filename);
        let mut fs = self.fs.lock().map_err(|_| StatusCode::Failure)?;
        match fs.get(&path) {
            None => Err(StatusCode::NoSuchFile),
            Some(_) if read_only(&path) => Err(StatusCode::PermissionDenied),
            Some(Node::Dir) => Err(StatusCode::Failure),
            Some(Node::File(_)) => {
                fs.remove(&path);
                Ok(ok(id))
            }
        }
    }

    async fn mkdir(&mut self, id: u32, path: String, _attrs: FileAttributes) -> Result<Status, Self::Error> {
        let path = normalize(&path);
        let mut fs = self.fs.lock().map_err(|_| StatusCode::Failure)?;
        if read_only(&path) {
            return Err(StatusCode::PermissionDenied);
        }
        if fs.contains_key(&path) {
            return Err(StatusCode::Failure);
        }
        if !matches!(fs.get(&parent_of(&path)), Some(Node::Dir)) {
            return Err(StatusCode::NoSuchFile);
        }
        fs.insert(path, Node::Dir);
        Ok(ok(id))
    }

    async fn rmdir(&mut self, id: u32, path: String) -> Result<Status, Self::Error> {
        let path = normalize(&path);
        let mut fs = self.fs.lock().map_err(|_| StatusCode::Failure)?;
        match fs.get(&path) {
            None => Err(StatusCode::NoSuchFile),
            Some(_) if read_only(&path) => Err(StatusCode::PermissionDenied),
            Some(Node::File(_)) => Err(StatusCode::Failure),
            Some(Node::Dir) if has_children(&fs, &path) => Err(StatusCode::Failure),
            Some(Node::Dir) => {
                fs.remove(&path);
                Ok(ok(id))
            }
        }
    }

    async fn rename(&mut self, id: u32, oldpath: String, newpath: String) -> Result<Status, Self::Error> {
        let old = normalize(&oldpath);
        let new = normalize(&newpath);
        let mut fs = self.fs.lock().map_err(|_| StatusCode::Failure)?;
        if !fs.contains_key(&old) {
            return Err(StatusCode::NoSuchFile);
        }
        if read_only(&old) || read_only(&new) {
            return Err(StatusCode::PermissionDenied);
        }
        if fs.contains_key(&new) {
            return Err(StatusCode::Failure);
        }
        let prefix = format!("{old}/");
        let moved: Vec<String> = fs
            .keys()
            .filter(|key| **key == old || key.starts_with(&prefix))
            .cloned()
            .collect();
        for key in moved {
            if let Some(node) = fs.remove(&key) {
                fs.insert(format!("{new}{}", &key[old.len()..]), node);
            }
        }
        Ok(ok(id))
    }
}

async fn connect(fs: Fs) -> SftpClient {
    let (client_end, server_end) = tokio::io::duplex(256 * 1024);
    russh_sftp::server::run(
        server_end,
        MemServer {
            fs,
            handles: HashMap::new(),
            next: 0,
        },
    )
    .await;
    SftpClient::connect(Box::new(client_end))
        .await
        .expect("sftp init")
}

fn sample_fs() -> Fs {
    let mut fs = BTreeMap::new();
    fs.insert("/".to_owned(), Node::Dir);
    fs.insert("/home".to_owned(), Node::Dir);
    fs.insert("/home/user".to_owned(), Node::Dir);
    fs.insert("/home/user/docs".to_owned(), Node::Dir);
    fs.insert(
        "/home/user/data.bin".to_owned(),
        Node::File((0..200_000u32).map(|i| (i % 251) as u8).collect()),
    );
    fs.insert("/home/user/a.txt".to_owned(), Node::File(b"hello".to_vec()));
    fs.insert("/home/user/empty".to_owned(), Node::Dir);
    fs.insert(
        "/home/user/docs/readme.md".to_owned(),
        Node::File(b"# docs".to_vec()),
    );
    fs.insert(READ_ONLY_DIR.to_owned(), Node::Dir);
    fs.insert(format!("{READ_ONLY_DIR}/locked.txt"), Node::File(b"x".to_vec()));
    fs.insert(format!("{READ_ONLY_DIR}/sub"), Node::Dir);
    Arc::new(Mutex::new(fs))
}

fn node(fs: &Fs, path: &str) -> Option<Node> {
    fs.lock().expect("lock").get(path).cloned()
}

fn is_dir(fs: &Fs, path: &str) -> bool {
    matches!(node(fs, path), Some(Node::Dir))
}

fn file_content(fs: &Fs, path: &str) -> Option<Vec<u8>> {
    match node(fs, path) {
        Some(Node::File(data)) => Some(data),
        _ => None,
    }
}

#[tokio::test]
async fn listing_is_sorted_and_filters_hostile_names() {
    let client = connect(sample_fs()).await;
    assert_eq!(client.home().await.expect("home"), "/home/user");
    let listing = client.list(".").await.expect("list");
    assert_eq!(listing.path, "/home/user");
    let names: Vec<_> = listing.entries.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(names, vec!["docs", "empty", "a.txt", "data.bin"]);
    assert!(listing.entries[0].is_dir);
    assert!(listing.entries[1].is_dir);
    assert_eq!(listing.entries[3].size, 200_000);
    assert!(!listing.truncated);
}

#[tokio::test]
async fn missing_directory_is_not_found() {
    let client = connect(sample_fs()).await;
    assert!(matches!(client.list("/nope").await, Err(SftpError::NotFound)));
    assert!(matches!(
        client.list("bad\npath").await,
        Err(SftpError::UnsafeName)
    ));
}

#[tokio::test]
async fn download_streams_to_a_new_file() {
    let fs = sample_fs();
    let client = connect(Arc::clone(&fs)).await;
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("data.bin"), b"existing").expect("write");
    let mut last = Progress { done: 0, total: None };
    let path = client
        .download(
            "/home/user",
            "data.bin",
            dir.path(),
            &CancellationToken::new(),
            |p| last = p,
        )
        .await
        .expect("download");
    assert_eq!(path, dir.path().join("data (1).bin"));
    let expected: Vec<u8> = (0..200_000u32).map(|i| (i % 251) as u8).collect();
    assert_eq!(std::fs::read(&path).expect("read"), expected);
    assert_eq!(
        last,
        Progress {
            done: 200_000,
            total: Some(200_000)
        }
    );
    // The pre-existing file is untouched and no temporary file remains.
    assert_eq!(
        std::fs::read(dir.path().join("data.bin")).expect("read"),
        b"existing"
    );
    let leftovers: Vec<_> = std::fs::read_dir(dir.path())
        .expect("readdir")
        .filter_map(Result::ok)
        .filter(|e| e.file_name().to_string_lossy().ends_with(".part"))
        .collect();
    assert!(leftovers.is_empty());
}

#[tokio::test]
async fn download_rejects_unsafe_names_and_directories() {
    let client = connect(sample_fs()).await;
    let dir = tempfile::tempdir().expect("tempdir");
    let cancel = CancellationToken::new();
    assert!(matches!(
        client
            .download("/home/user", "../escape", dir.path(), &cancel, |_| {})
            .await,
        Err(SftpError::UnsafeName)
    ));
    assert!(matches!(
        client
            .download("/home/user", "docs", dir.path(), &cancel, |_| {})
            .await,
        Err(SftpError::WrongType)
    ));
}

#[tokio::test]
async fn cancelled_download_leaves_no_file() {
    let client = connect(sample_fs()).await;
    let dir = tempfile::tempdir().expect("tempdir");
    let cancel = CancellationToken::new();
    cancel.cancel();
    assert!(matches!(
        client
            .download("/home/user", "data.bin", dir.path(), &cancel, |_| {})
            .await,
        Err(SftpError::Cancelled)
    ));
    assert_eq!(std::fs::read_dir(dir.path()).expect("readdir").count(), 0);
}

#[tokio::test]
async fn upload_creates_and_never_overwrites() {
    let fs = sample_fs();
    let client = connect(Arc::clone(&fs)).await;
    let dir = tempfile::tempdir().expect("tempdir");
    let local = dir.path().join("report.txt");
    let content = vec![7u8; 100_000];
    std::fs::write(&local, &content).expect("write");
    let cancel = CancellationToken::new();
    let remote = client
        .upload(&local, "/home/user/docs", &cancel, |_| {})
        .await
        .expect("upload");
    assert_eq!(remote, "/home/user/docs/report.txt");
    match fs.lock().expect("lock").get("/home/user/docs/report.txt") {
        Some(Node::File(data)) => assert_eq!(data, &content),
        _ => panic!("uploaded file missing"),
    }
    let second = client.upload(&local, "/home/user/docs", &cancel, |_| {}).await;
    assert!(matches!(second, Err(SftpError::AlreadyExists)));
    match fs.lock().expect("lock").get("/home/user/docs/report.txt") {
        Some(Node::File(data)) => assert_eq!(data, &content),
        _ => panic!("uploaded file missing"),
    }
}

#[tokio::test]
async fn create_dir_adds_a_folder_and_never_replaces() {
    let fs = sample_fs();
    let client = connect(Arc::clone(&fs)).await;
    let path = client
        .create_dir("/home/user", "new folder")
        .await
        .expect("mkdir");
    assert_eq!(path, "/home/user/new folder");
    assert!(is_dir(&fs, "/home/user/new folder"));
    // Existing folder or file: refused, nothing replaced.
    assert!(matches!(
        client.create_dir("/home/user", "new folder").await,
        Err(SftpError::AlreadyExists)
    ));
    assert!(matches!(
        client.create_dir("/home/user", "a.txt").await,
        Err(SftpError::AlreadyExists)
    ));
    assert_eq!(
        file_content(&fs, "/home/user/a.txt").as_deref(),
        Some(&b"hello"[..])
    );
    // Missing parent and permission errors are reported, not hidden.
    assert!(matches!(
        client.create_dir("/home/user/nope", "x").await,
        Err(SftpError::NotFound)
    ));
    assert!(matches!(
        client.create_dir(READ_ONLY_DIR, "x").await,
        Err(SftpError::PermissionDenied)
    ));
}

#[tokio::test]
async fn invalid_names_are_refused_before_any_change() {
    let fs = sample_fs();
    let before = fs.lock().expect("lock").len();
    let client = connect(Arc::clone(&fs)).await;
    let long = "a".repeat(256);
    for (bad, expected) in [
        ("", NameError::Empty),
        ("   ", NameError::Empty),
        (".", NameError::Reserved),
        ("..", NameError::Reserved),
        ("a/b", NameError::ForbiddenCharacter),
        ("../x", NameError::ForbiddenCharacter),
        ("a\\b", NameError::ForbiddenCharacter),
        ("nul\0byte", NameError::ForbiddenCharacter),
        ("line\nbreak", NameError::ForbiddenCharacter),
        (" padded", NameError::SurroundingWhitespace),
        (long.as_str(), NameError::TooLong),
    ] {
        match client.create_dir("/home/user", bad).await {
            Err(SftpError::InvalidName(err)) => assert_eq!(err, expected, "{bad:?}"),
            other => panic!("{bad:?}: unexpected {other:?}"),
        }
        match client.rename("/home/user", "a.txt", bad).await {
            Err(SftpError::InvalidName(err)) => assert_eq!(err, expected, "{bad:?}"),
            other => panic!("{bad:?}: unexpected {other:?}"),
        }
    }
    // Existing names that are unsafe are refused too.
    assert!(matches!(
        client.rename("/home/user", "../escape", "x").await,
        Err(SftpError::UnsafeName)
    ));
    assert!(matches!(
        client.remove_file("/home/user", "../escape").await,
        Err(SftpError::UnsafeName)
    ));
    assert!(matches!(
        client.remove_empty_dir("/home/user", "..").await,
        Err(SftpError::UnsafeName)
    ));
    assert!(matches!(
        client.create_dir("bad\ndir", "x").await,
        Err(SftpError::UnsafeName)
    ));
    assert_eq!(fs.lock().expect("lock").len(), before);
}

#[tokio::test]
async fn rename_moves_files_and_folders_within_the_directory() {
    let fs = sample_fs();
    let client = connect(Arc::clone(&fs)).await;
    let path = client
        .rename("/home/user", "a.txt", "b.txt")
        .await
        .expect("rename file");
    assert_eq!(path, "/home/user/b.txt");
    assert!(node(&fs, "/home/user/a.txt").is_none());
    assert_eq!(
        file_content(&fs, "/home/user/b.txt").as_deref(),
        Some(&b"hello"[..])
    );

    client
        .rename("/home/user", "docs", "documents")
        .await
        .expect("rename folder");
    assert!(is_dir(&fs, "/home/user/documents"));
    assert!(file_content(&fs, "/home/user/documents/readme.md").is_some());

    // Same name: nothing to do.
    assert_eq!(
        client
            .rename("/home/user", "b.txt", "b.txt")
            .await
            .expect("same name"),
        "/home/user/b.txt"
    );
}

#[tokio::test]
async fn rename_never_overwrites_and_reports_errors() {
    let fs = sample_fs();
    let client = connect(Arc::clone(&fs)).await;
    assert!(matches!(
        client.rename("/home/user", "a.txt", "data.bin").await,
        Err(SftpError::AlreadyExists)
    ));
    assert!(matches!(
        client.rename("/home/user", "a.txt", "docs").await,
        Err(SftpError::AlreadyExists)
    ));
    assert_eq!(
        file_content(&fs, "/home/user/a.txt").as_deref(),
        Some(&b"hello"[..])
    );
    assert_eq!(
        file_content(&fs, "/home/user/data.bin").map(|d| d.len()),
        Some(200_000)
    );
    assert!(matches!(
        client.rename("/home/user", "missing.txt", "x").await,
        Err(SftpError::NotFound)
    ));
    assert!(matches!(
        client.rename(READ_ONLY_DIR, "locked.txt", "x").await,
        Err(SftpError::PermissionDenied)
    ));
}

#[tokio::test]
async fn delete_file_and_empty_folder() {
    let fs = sample_fs();
    let client = connect(Arc::clone(&fs)).await;
    client.remove_file("/home/user", "a.txt").await.expect("rm file");
    assert!(node(&fs, "/home/user/a.txt").is_none());
    client
        .remove_empty_dir("/home/user", "empty")
        .await
        .expect("rmdir");
    assert!(node(&fs, "/home/user/empty").is_none());
    assert!(matches!(
        client.remove_file("/home/user", "a.txt").await,
        Err(SftpError::NotFound)
    ));
}

#[tokio::test]
async fn delete_refuses_non_empty_folders_and_wrong_types() {
    let fs = sample_fs();
    let client = connect(Arc::clone(&fs)).await;
    assert!(matches!(
        client.remove_empty_dir("/home/user", "docs").await,
        Err(SftpError::NotEmpty)
    ));
    assert!(file_content(&fs, "/home/user/docs/readme.md").is_some());
    // A folder through the file path, a file through the folder path.
    assert!(matches!(
        client.remove_file("/home/user", "docs").await,
        Err(SftpError::WrongType)
    ));
    assert!(matches!(
        client.remove_empty_dir("/home/user", "a.txt").await,
        Err(SftpError::WrongType)
    ));
    assert!(is_dir(&fs, "/home/user/docs"));
    assert!(file_content(&fs, "/home/user/a.txt").is_some());
    // Permission denied is reported.
    assert!(matches!(
        client.remove_file(READ_ONLY_DIR, "locked.txt").await,
        Err(SftpError::PermissionDenied)
    ));
    assert!(matches!(
        client.remove_empty_dir(READ_ONLY_DIR, "sub").await,
        Err(SftpError::PermissionDenied)
    ));
}

#[tokio::test]
async fn upload_many_skips_folders_and_existing_names() {
    let fs = sample_fs();
    let client = connect(Arc::clone(&fs)).await;
    let dir = tempfile::tempdir().expect("tempdir");
    let new_file = dir.path().join("new.txt");
    std::fs::write(&new_file, b"fresh").expect("write");
    let existing = dir.path().join("a.txt");
    std::fs::write(&existing, b"local copy").expect("write");
    let folder = dir.path().join("folder");
    std::fs::create_dir(&folder).expect("mkdir");
    let missing = dir.path().join("missing.txt");
    let locals = vec![new_file, existing, folder, missing];
    let mut progressed = Vec::new();
    let outcomes = client
        .upload_many(&locals, "/home/user", &CancellationToken::new(), |index, p| {
            progressed.push((index, p.done));
        })
        .await
        .expect("batch");
    assert_eq!(outcomes.len(), 4);
    assert_eq!(outcomes[0].local, locals[0]);
    assert_eq!(
        outcomes[0].result.as_ref().expect("uploaded"),
        "/home/user/new.txt"
    );
    assert!(matches!(outcomes[1].result, Err(SftpError::AlreadyExists)));
    assert!(matches!(outcomes[2].result, Err(SftpError::WrongType)));
    assert!(matches!(outcomes[3].result, Err(SftpError::Local(_))));
    assert_eq!(
        file_content(&fs, "/home/user/new.txt").as_deref(),
        Some(&b"fresh"[..])
    );
    // The existing remote file is untouched.
    assert_eq!(
        file_content(&fs, "/home/user/a.txt").as_deref(),
        Some(&b"hello"[..])
    );
    assert_eq!(progressed, vec![(0, 5)]);
}

#[tokio::test]
async fn upload_many_is_bounded_and_cancellable() {
    let fs = sample_fs();
    let client = connect(Arc::clone(&fs)).await;
    let dir = tempfile::tempdir().expect("tempdir");
    let file = dir.path().join("f.txt");
    std::fs::write(&file, b"x").expect("write");
    let too_many = vec![file.clone(); MAX_UPLOAD_BATCH + 1];
    assert!(matches!(
        client
            .upload_many(&too_many, "/home/user", &CancellationToken::new(), |_, _| {})
            .await,
        Err(SftpError::TooManyFiles)
    ));
    let cancel = CancellationToken::new();
    cancel.cancel();
    let outcomes = client
        .upload_many(&[file], "/home/user", &cancel, |_, _| {})
        .await
        .expect("batch");
    assert!(matches!(outcomes[0].result, Err(SftpError::Cancelled)));
    assert!(node(&fs, "/home/user/f.txt").is_none());
}

#[tokio::test]
async fn upload_reports_permission_denied() {
    let client = connect(sample_fs()).await;
    let dir = tempfile::tempdir().expect("tempdir");
    let local = dir.path().join("new.txt");
    std::fs::write(&local, b"x").expect("write");
    assert!(matches!(
        client
            .upload(&local, READ_ONLY_DIR, &CancellationToken::new(), |_| {})
            .await,
        Err(SftpError::PermissionDenied)
    ));
}
