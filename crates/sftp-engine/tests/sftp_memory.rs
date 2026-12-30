//! SFTP client tests against an in-memory `russh-sftp` server connected
//! through an in-process duplex pipe. No network or real file server.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};

use protocol_api::files::ProgressFn;
use russh_sftp::protocol::{
    Attrs, Data, File, FileAttributes, Handle, Name, OpenFlags, Status, StatusCode, Version,
};
use sftp_engine::{
    Listing, MAX_TREE_DEPTH, MAX_TREE_ENTRIES, MAX_UPLOAD_BATCH, NameError, Progress, RemoteEntry, RemoteFs,
    SftpClient, SftpError, TreeLimits, download_entry, is_safe_name, upload_entry,
};
use tokio_util::sync::CancellationToken;

/// Directory whose listing also contains hostile names.
const HOSTILE_DIR: &str = "/home/user";
/// Directory where every change is refused with "permission denied".
const READ_ONLY_DIR: &str = "/readonly";
/// Directory where files can be created and removed, but not renamed.
const NO_RENAME_DIR: &str = "/norename";
/// Directory where files can be created, but neither renamed nor removed.
const UPLOAD_ONLY_DIR: &str = "/uploadonly";
/// Directory where a new name must not start with a dot.
const NO_HIDDEN_DIR: &str = "/nohidden";
/// Directory where only a temporary name can be the target of a rename.
const PARTS_ONLY_DIR: &str = "/partsonly";
/// Directory where the rename to a real name works but reports a failure.
const LATE_DIR: &str = "/late";
/// Directory where the first rename takes longer than the client waits.
const STALLING_DIR: &str = "/stalling";
/// Directory where a rename replaces its target.
const REPLACING_DIR: &str = "/replacing";

#[derive(Clone)]
enum Node {
    Dir,
    File(Vec<u8>),
    /// Symbolic link to an absolute path (followed by `stat`, `open` and
    /// `opendir` like a real server, never by `lstat` or `readdir`).
    Link(String),
}

type Fs = Arc<Mutex<BTreeMap<String, Node>>>;

struct MemServer {
    fs: Fs,
    handles: HashMap<String, (String, bool)>,
    next: u32,
    stalled: bool,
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
        Node::Link(_) => {
            attrs.permissions = Some(0o120_777);
        }
    }
    attrs
}

/// Follows one symbolic link at `path`.
fn resolve(fs: &BTreeMap<String, Node>, path: String) -> Option<(String, Node)> {
    match fs.get(&path)? {
        Node::Link(target) => fs.get(target).map(|node| (target.clone(), node.clone())),
        node => Some((path, node.clone())),
    }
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
        let (_, node) = resolve(&fs, normalize(&path)).ok_or(StatusCode::NoSuchFile)?;
        Ok(Attrs {
            id,
            attrs: attrs_of(&node),
        })
    }

    async fn lstat(&mut self, id: u32, path: String) -> Result<Attrs, Self::Error> {
        let fs = self.fs.lock().map_err(|_| StatusCode::Failure)?;
        let node = fs.get(&normalize(&path)).ok_or(StatusCode::NoSuchFile)?;
        Ok(Attrs {
            id,
            attrs: attrs_of(node),
        })
    }

    async fn opendir(&mut self, id: u32, path: String) -> Result<Handle, Self::Error> {
        let resolved = resolve(
            &*self.fs.lock().map_err(|_| StatusCode::Failure)?,
            normalize(&path),
        );
        let Some((path, Node::Dir)) = resolved else {
            return Err(StatusCode::NoSuchFile);
        };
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
        let mut fs = self.fs.lock().map_err(|_| StatusCode::Failure)?;
        let path = match resolve(&fs, normalize(&filename)) {
            Some((target, _)) => target,
            None => normalize(&filename),
        };
        match fs.get(&path) {
            Some(Node::File(_)) if pflags.contains(OpenFlags::EXCLUDE) => return Err(StatusCode::Failure),
            Some(Node::Dir | Node::Link(_)) => return Err(StatusCode::Failure),
            Some(Node::File(_)) => {}
            None if pflags.contains(OpenFlags::CREATE)
                && (read_only(&path) || path.starts_with(&format!("{NO_HIDDEN_DIR}/."))) =>
            {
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
            Some(_) if read_only(&path) || parent_of(&path) == UPLOAD_ONLY_DIR => {
                Err(StatusCode::PermissionDenied)
            }
            Some(Node::Dir) => Err(StatusCode::Failure),
            Some(Node::File(_) | Node::Link(_)) => {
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
            Some(Node::File(_) | Node::Link(_)) => Err(StatusCode::Failure),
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
        if parent_of(&old) == STALLING_DIR && !std::mem::replace(&mut self.stalled, true) {
            tokio::time::sleep(std::time::Duration::from_secs(15)).await;
        }
        let mut fs = self.fs.lock().map_err(|_| StatusCode::Failure)?;
        if !fs.contains_key(&old) {
            return Err(StatusCode::NoSuchFile);
        }
        let dir = parent_of(&old);
        let real_name = !new.ends_with(".part");
        if read_only(&old)
            || read_only(&new)
            || dir == NO_RENAME_DIR
            || dir == UPLOAD_ONLY_DIR
            || (dir == PARTS_ONLY_DIR && real_name)
        {
            return Err(StatusCode::PermissionDenied);
        }
        if fs.contains_key(&new) && dir != REPLACING_DIR {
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
        if dir == LATE_DIR && real_name {
            return Err(StatusCode::Failure);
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
            stalled: false,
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
    for dir in [
        NO_RENAME_DIR,
        UPLOAD_ONLY_DIR,
        NO_HIDDEN_DIR,
        PARTS_ONLY_DIR,
        LATE_DIR,
        STALLING_DIR,
        REPLACING_DIR,
    ] {
        fs.insert(dir.to_owned(), Node::Dir);
    }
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
async fn concurrent_downloads_of_one_name_get_distinct_files() {
    let client = connect(sample_fs()).await;
    let dir = tempfile::tempdir().expect("tempdir");
    let cancel = CancellationToken::new();
    let (first, second) = tokio::join!(
        client.download("/home/user", "data.bin", dir.path(), &cancel, |_| {}),
        client.download("/home/user", "data.bin", dir.path(), &cancel, |_| {}),
    );
    let (first, second) = (first.expect("first"), second.expect("second"));
    assert_ne!(first, second);
    let mut names = vec![first, second];
    names.sort();
    assert_eq!(
        names,
        [dir.path().join("data (1).bin"), dir.path().join("data.bin")]
    );
    for path in &names {
        assert_eq!(std::fs::read(path).expect("read").len(), 200_000);
    }
}

#[tokio::test]
async fn a_dropped_download_leaves_no_file() {
    let client = connect(sample_fs()).await;
    let dir = tempfile::tempdir().expect("tempdir");
    let cancel = CancellationToken::new();
    let first_chunk = tokio::sync::Notify::new();
    // The transfer future is dropped mid-file, as the queue does after its
    // cancellation grace period.
    tokio::select! {
        result = client.download("/home/user", "data.bin", dir.path(), &cancel, |_| first_chunk.notify_one()) => {
            panic!("finished before the drop: {result:?}");
        }
        () = first_chunk.notified() => {}
    }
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

/// Temporary upload files left on the server.
fn upload_parts(fs: &Fs) -> usize {
    let fs = fs.lock().expect("lock");
    fs.keys().filter(|path| path.ends_with(".part")).count()
}

#[tokio::test]
async fn an_interrupted_upload_leaves_nothing_under_the_real_name() {
    let fs = sample_fs();
    let client = connect(Arc::clone(&fs)).await;
    let dir = tempfile::tempdir().expect("tempdir");
    let local = dir.path().join("report.txt");
    std::fs::write(&local, vec![7u8; 200_000]).expect("write");
    let cancel = CancellationToken::new();
    let first_chunk = tokio::sync::Notify::new();
    // Dropped mid-file: no clean-up request reaches the server, as when the
    // connection is lost.
    tokio::select! {
        result = client.upload(&local, "/home/user/docs", &cancel, |_| first_chunk.notify_one()) => {
            panic!("finished before the drop: {result:?}");
        }
        () = first_chunk.notified() => {}
    }
    assert!(node(&fs, "/home/user/docs/report.txt").is_none());

    // What was left does not block the next attempt.
    client
        .upload(&local, "/home/user/docs", &cancel, |_| {})
        .await
        .expect("second attempt");
    assert_eq!(
        file_content(&fs, "/home/user/docs/report.txt"),
        Some(vec![7u8; 200_000])
    );
}

#[tokio::test]
async fn uploads_adapt_to_what_the_server_refuses() {
    let dir = tempfile::tempdir().expect("tempdir");
    let content = vec![7u8; 100_000];
    let locals = ["one.txt", "two.txt"].map(|name| dir.path().join(name));
    for local in &locals {
        std::fs::write(local, &content).expect("write");
    }
    // Directory, times each file is sent, empty files left for both uploads.
    for (remote_dir, sent, left) in [
        ("/home/user/docs", 1, 0),
        (NO_RENAME_DIR, 1, 0),
        (UPLOAD_ONLY_DIR, 1, 1),
        (NO_HIDDEN_DIR, 1, 0),
        (PARTS_ONLY_DIR, 2, 0),
        (LATE_DIR, 1, 0),
    ] {
        let fs = sample_fs();
        let client = connect(Arc::clone(&fs)).await;
        for local in &locals {
            let mut complete = 0;
            let remote = client
                .upload(local, remote_dir, &CancellationToken::new(), |p| {
                    complete += usize::from(Some(p.done) == p.total);
                })
                .await
                .unwrap_or_else(|err| panic!("{remote_dir}: {err}"));
            assert_eq!(
                file_content(&fs, &remote).as_ref(),
                Some(&content),
                "{remote_dir}"
            );
            assert_eq!(complete, sent, "{remote_dir}");
        }
        assert_eq!(upload_parts(&fs), left, "{remote_dir}");
        let fs = fs.lock().expect("lock");
        assert!(
            fs.iter()
                .filter(|(path, _)| path.ends_with(".part"))
                .all(|(_, node)| matches!(node, Node::File(data) if data.is_empty())),
            "{remote_dir}: no copy of the file is left"
        );
    }
}

#[tokio::test(start_paused = true)]
async fn a_slow_answer_is_not_a_refusal() {
    let fs = sample_fs();
    let client = connect(Arc::clone(&fs)).await;
    let dir = tempfile::tempdir().expect("tempdir");
    let local = dir.path().join("report.txt");
    std::fs::write(&local, vec![7u8; 100_000]).expect("write");
    let remote = format!("{STALLING_DIR}/report.txt");
    let cancel = CancellationToken::new();
    let first = client.upload(&local, STALLING_DIR, &cancel, |_| {}).await;
    assert!(matches!(first, Err(SftpError::Protocol(_))), "{first:?}");
    assert!(node(&fs, &remote).is_none());

    // The next upload still hides the file until it is complete.
    client
        .upload(&local, STALLING_DIR, &cancel, |_| {
            assert!(node(&fs, &remote).is_none(), "partial file under the real name");
        })
        .await
        .expect("second attempt");
    assert_eq!(file_content(&fs, &remote), Some(vec![7u8; 100_000]));
}

#[tokio::test]
async fn parallel_uploads_of_one_name_never_replace_each_other() {
    let fs = sample_fs();
    let client = connect(Arc::clone(&fs)).await;
    let dir = tempfile::tempdir().expect("tempdir");
    let [first, second] = b"12".map(|byte| {
        let folder = dir.path().join(char::from(byte).to_string());
        std::fs::create_dir(&folder).expect("folder");
        let local = folder.join("report.txt");
        std::fs::write(&local, vec![byte; 100_000]).expect("write");
        local
    });
    let cancel = CancellationToken::new();
    let (first, second) = tokio::join!(
        client.upload(&first, REPLACING_DIR, &cancel, |_| {}),
        client.upload(&second, REPLACING_DIR, &cancel, |_| {}),
    );
    let kept = match (&first, &second) {
        (Ok(_), Err(SftpError::AlreadyExists)) => b'1',
        (Err(SftpError::AlreadyExists), Ok(_)) => b'2',
        other => panic!("one upload must win: {other:?}"),
    };
    assert_eq!(
        file_content(&fs, &format!("{REPLACING_DIR}/report.txt")),
        Some(vec![kept; 100_000])
    );
    assert_eq!(upload_parts(&fs), 0);
}

#[tokio::test]
async fn a_file_created_during_the_upload_is_kept() {
    let fs = sample_fs();
    let client = connect(Arc::clone(&fs)).await;
    let dir = tempfile::tempdir().expect("tempdir");
    let local = dir.path().join("report.txt");
    std::fs::write(&local, vec![7u8; 100_000]).expect("write");
    let result = client
        .upload(&local, "/home/user/docs", &CancellationToken::new(), |_| {
            fs.lock().expect("lock").insert(
                "/home/user/docs/report.txt".to_owned(),
                Node::File(b"someone else".to_vec()),
            );
        })
        .await;
    assert!(matches!(result, Err(SftpError::AlreadyExists)), "{result:?}");
    assert_eq!(
        file_content(&fs, "/home/user/docs/report.txt"),
        Some(b"someone else".to_vec())
    );
    assert_eq!(upload_parts(&fs), 0);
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
        // `create_dir` takes existing local names as they are (folder
        // uploads): only unsafe ones are refused; the services check typed
        // names.
        if !is_safe_name(bad) {
            assert!(
                matches!(
                    client.create_dir("/home/user", bad).await,
                    Err(SftpError::UnsafeName)
                ),
                "{bad:?}"
            );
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

// ----- neutral contract and folder transfers (ADR 0021) ---------------------

/// A project folder with nested folders, an empty folder and two links: one
/// to a folder outside the project, one to a file inside it.
fn tree_fs() -> Fs {
    let fs = sample_fs();
    {
        let mut map = fs.lock().expect("lock");
        let mut put = |path: &str, node: Node| {
            map.insert(path.to_owned(), node);
        };
        put("/home/user/project", Node::Dir);
        put("/home/user/project/a.txt", Node::File(b"A".to_vec()));
        put("/home/user/project/sub", Node::Dir);
        put("/home/user/project/sub/b.txt", Node::File(b"BB".to_vec()));
        put("/home/user/project/sub/empty", Node::Dir);
        put("/home/user/project/outside", Node::Link("/private".into()));
        put(
            "/home/user/project/alias.txt",
            Node::Link("/home/user/project/a.txt".into()),
        );
        put("/private", Node::Dir);
        put("/private/secret.txt", Node::File(b"never copied".to_vec()));
    }
    fs
}

/// A chain of `levels` nested folders below `/home/user/deep`, with a file
/// in the last one.
fn deep_fs(levels: usize) -> Fs {
    let fs = sample_fs();
    {
        let mut map = fs.lock().expect("lock");
        let mut path = "/home/user/deep".to_owned();
        map.insert(path.clone(), Node::Dir);
        for level in 1..=levels {
            path = format!("{path}/d{level}");
            map.insert(path.clone(), Node::Dir);
        }
        map.insert(format!("{path}/leaf.txt"), Node::File(b"leaf".to_vec()));
    }
    fs
}

fn dir_entry(name: &str) -> RemoteEntry {
    RemoteEntry {
        name: name.into(),
        is_dir: true,
        is_symlink: false,
        size: 0,
        modified: None,
    }
}

fn local_names(dir: &std::path::Path) -> Vec<String> {
    let mut names: Vec<_> = std::fs::read_dir(dir)
        .expect("readdir")
        .filter_map(Result::ok)
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

#[tokio::test]
async fn the_client_serves_the_neutral_contract() {
    let fs = sample_fs();
    let remote: Arc<dyn RemoteFs> = Arc::new(connect(Arc::clone(&fs)).await);
    assert_eq!(remote.home().await.expect("home"), "/home/user");
    let listing = remote.list("/home/user").await.expect("list");
    assert_eq!(listing.entries.len(), 4);
    assert_eq!(
        remote.create_dir("/home/user", "new").await.expect("mkdir"),
        "/home/user/new"
    );
    assert_eq!(
        remote
            .rename("/home/user", "new", "renamed")
            .await
            .expect("rename"),
        "/home/user/renamed"
    );
    remote
        .remove_empty_dir("/home/user", "renamed")
        .await
        .expect("rmdir");
    remote.remove_file("/home/user", "a.txt").await.expect("rm");
    assert!(node(&fs, "/home/user/a.txt").is_none());
    let dir = tempfile::tempdir().expect("tempdir");
    let mut last = None;
    let path = remote
        .download(
            "/home/user/docs",
            "readme.md",
            dir.path(),
            &CancellationToken::new(),
            &mut |p| last = Some(p),
        )
        .await
        .expect("download");
    assert_eq!(std::fs::read(path).expect("read"), b"# docs");
    assert_eq!(last.map(|p| p.done), Some(6));
}

#[tokio::test]
async fn folder_download_copies_the_tree_without_following_links() {
    let client = connect(tree_fs()).await;
    let dir = tempfile::tempdir().expect("tempdir");
    // A local folder with the same name is never merged nor replaced.
    std::fs::create_dir(dir.path().join("project")).expect("mkdir");
    let mut last = None;
    let done = download_entry(
        &client,
        "/home/user",
        &dir_entry("project"),
        dir.path(),
        TreeLimits::default(),
        &CancellationToken::new(),
        &mut |p| last = Some(p),
    )
    .await
    .expect("download");
    let root = dir.path().join("project (1)");
    assert_eq!(local_names(&root), vec!["a.txt", "sub"]);
    assert_eq!(local_names(&root.join("sub")), vec!["b.txt", "empty"]);
    assert_eq!(std::fs::read(root.join("sub/b.txt")).expect("read"), b"BB");
    assert_eq!(local_names(&dir.path().join("project")), Vec::<String>::new());
    let outcome = done;
    assert_eq!(
        (outcome.files, outcome.folders, outcome.bytes),
        (2, 3, 3),
        "{outcome:?}"
    );
    assert_eq!(outcome.skipped_links, 2);
    assert_eq!(outcome.failed, 0);
    assert!(!outcome.is_complete());
    assert_eq!(
        last,
        Some(Progress {
            done: 3,
            total: Some(3)
        })
    );
}

#[tokio::test]
async fn folder_download_never_writes_outside_the_chosen_folder() {
    // `/home/user` also lists `../escape` and a name with an escape
    // sequence: both are dropped, nothing lands next to the target.
    let client = connect(sample_fs()).await;
    let dir = tempfile::tempdir().expect("tempdir");
    let target = dir.path().join("target");
    std::fs::create_dir(&target).expect("mkdir");
    let done = download_entry(
        &client,
        "/home",
        &dir_entry("user"),
        &target,
        TreeLimits::default(),
        &CancellationToken::new(),
        &mut |_| {},
    )
    .await
    .expect("download");
    assert_eq!(local_names(dir.path()), vec!["target"]);
    assert_eq!(local_names(&target), vec!["user"]);
    assert_eq!(
        local_names(&target.join("user")),
        vec!["a.txt", "data.bin", "docs", "empty"]
    );
    assert_eq!(done.files, 3);
    assert_eq!(done.failed, 0);
    // An unsafe name given by the caller is refused before any request.
    assert!(matches!(
        download_entry(
            &client,
            "/home",
            &dir_entry(".."),
            &target,
            TreeLimits::default(),
            &CancellationToken::new(),
            &mut |_| {},
        )
        .await,
        Err(SftpError::UnsafeName)
    ));
}

/// A server that sends unsafe names without the client's filter: the
/// folder transfer checks every name itself.
struct Unfiltered(SftpClient);

impl RemoteFs for Unfiltered {
    fn home(&self) -> protocol_api::BoxFuture<'_, Result<String, SftpError>> {
        RemoteFs::home(&self.0)
    }
    fn list<'a>(&'a self, path: &'a str) -> protocol_api::BoxFuture<'a, Result<Listing, SftpError>> {
        Box::pin(async move {
            let mut listing = self.0.list(path).await?;
            for name in ["../evil", "a/b", "c\u{0}d", ".."] {
                listing.entries.push(RemoteEntry {
                    name: name.into(),
                    is_dir: name == "..",
                    is_symlink: false,
                    size: 1,
                    modified: None,
                });
            }
            Ok(listing)
        })
    }
    fn download<'a>(
        &'a self,
        remote_dir: &'a str,
        name: &'a str,
        local_dir: &'a std::path::Path,
        cancel: &'a CancellationToken,
        progress: ProgressFn<'a>,
    ) -> protocol_api::BoxFuture<'a, Result<std::path::PathBuf, SftpError>> {
        RemoteFs::download(&self.0, remote_dir, name, local_dir, cancel, progress)
    }
    fn upload<'a>(
        &'a self,
        local: &'a std::path::Path,
        remote_dir: &'a str,
        cancel: &'a CancellationToken,
        progress: ProgressFn<'a>,
    ) -> protocol_api::BoxFuture<'a, Result<String, SftpError>> {
        RemoteFs::upload(&self.0, local, remote_dir, cancel, progress)
    }
    fn create_dir<'a>(
        &'a self,
        dir: &'a str,
        name: &'a str,
    ) -> protocol_api::BoxFuture<'a, Result<String, SftpError>> {
        RemoteFs::create_dir(&self.0, dir, name)
    }
    fn rename<'a>(
        &'a self,
        dir: &'a str,
        from: &'a str,
        to: &'a str,
    ) -> protocol_api::BoxFuture<'a, Result<String, SftpError>> {
        RemoteFs::rename(&self.0, dir, from, to)
    }
    fn remove_file<'a>(
        &'a self,
        dir: &'a str,
        name: &'a str,
    ) -> protocol_api::BoxFuture<'a, Result<(), SftpError>> {
        RemoteFs::remove_file(&self.0, dir, name)
    }
    fn remove_empty_dir<'a>(
        &'a self,
        dir: &'a str,
        name: &'a str,
    ) -> protocol_api::BoxFuture<'a, Result<(), SftpError>> {
        RemoteFs::remove_empty_dir(&self.0, dir, name)
    }
}

#[tokio::test]
async fn folder_download_drops_hostile_names_from_any_backend() {
    let remote = Unfiltered(connect(tree_fs()).await);
    let dir = tempfile::tempdir().expect("tempdir");
    let done = download_entry(
        &remote,
        "/home/user/project",
        &dir_entry("sub"),
        dir.path(),
        TreeLimits::default(),
        &CancellationToken::new(),
        &mut |_| {},
    )
    .await
    .expect("download");
    // Four hostile names per listed folder (`sub` and `sub/empty`).
    assert_eq!(done.skipped_other, 8);
    assert_eq!(done.files, 1);
    assert_eq!(local_names(dir.path()), vec!["sub"]);
    assert_eq!(local_names(&dir.path().join("sub")), vec!["b.txt", "empty"]);
}

#[tokio::test]
async fn folder_download_stops_at_the_depth_limit_before_writing() {
    let dir = tempfile::tempdir().expect("tempdir");
    let client = connect(deep_fs(MAX_TREE_DEPTH)).await;
    let done = download_entry(
        &client,
        "/home/user",
        &dir_entry("deep"),
        dir.path(),
        TreeLimits::default(),
        &CancellationToken::new(),
        &mut |_| {},
    )
    .await
    .expect("32 levels are allowed");
    assert_eq!(done.folders, MAX_TREE_DEPTH + 1);
    assert_eq!(done.files, 1);

    let dir = tempfile::tempdir().expect("tempdir");
    let client = connect(deep_fs(MAX_TREE_DEPTH + 1)).await;
    let result = download_entry(
        &client,
        "/home/user",
        &dir_entry("deep"),
        dir.path(),
        TreeLimits::default(),
        &CancellationToken::new(),
        &mut |_| {},
    )
    .await;
    assert!(matches!(result, Err(SftpError::TooDeep)), "{result:?}");
    assert!(local_names(dir.path()).is_empty());
}

#[tokio::test]
async fn folder_download_stops_at_the_entry_limit_before_writing() {
    let client = connect(tree_fs()).await;
    let dir = tempfile::tempdir().expect("tempdir");
    let limits = TreeLimits {
        max_depth: MAX_TREE_DEPTH,
        max_entries: 5,
    };
    let result = download_entry(
        &client,
        "/home/user",
        &dir_entry("project"),
        dir.path(),
        limits,
        &CancellationToken::new(),
        &mut |_| {},
    )
    .await;
    assert!(matches!(result, Err(SftpError::TooManyEntries)), "{result:?}");
    assert!(local_names(dir.path()).is_empty());
    // Six entries in all (four in `project`, two in `sub`).
    let limits = TreeLimits {
        max_entries: 6,
        ..limits
    };
    download_entry(
        &client,
        "/home/user",
        &dir_entry("project"),
        dir.path(),
        limits,
        &CancellationToken::new(),
        &mut |_| {},
    )
    .await
    .expect("within the limit");
}

#[tokio::test]
async fn cancelled_folder_download_writes_nothing() {
    let client = connect(tree_fs()).await;
    let dir = tempfile::tempdir().expect("tempdir");
    let cancel = CancellationToken::new();
    cancel.cancel();
    let result = download_entry(
        &client,
        "/home/user",
        &dir_entry("project"),
        dir.path(),
        TreeLimits::default(),
        &cancel,
        &mut |_| {},
    )
    .await;
    assert!(matches!(result, Err(SftpError::Cancelled)));
    assert!(local_names(dir.path()).is_empty());
}

#[tokio::test]
async fn a_listed_file_or_link_downloads_as_one_file() {
    let client = connect(tree_fs()).await;
    let dir = tempfile::tempdir().expect("tempdir");
    let file = RemoteEntry {
        name: "alias.txt".into(),
        is_dir: false,
        is_symlink: true,
        size: 0,
        modified: None,
    };
    // A link chosen explicitly is a file download (same as before).
    let done = download_entry(
        &client,
        "/home/user/project",
        &file,
        dir.path(),
        TreeLimits::default(),
        &CancellationToken::new(),
        &mut |_| {},
    )
    .await
    .expect("download");
    assert_eq!(std::fs::read(dir.path().join("alias.txt")).expect("read"), b"A");
    assert_eq!((done.files, done.bytes), (1, 1));
    // A link to a folder is never followed.
    let link = RemoteEntry {
        name: "outside".into(),
        is_dir: true,
        is_symlink: true,
        size: 0,
        modified: None,
    };
    let result = download_entry(
        &client,
        "/home/user/project",
        &link,
        dir.path(),
        TreeLimits::default(),
        &CancellationToken::new(),
        &mut |_| {},
    )
    .await;
    assert!(matches!(result, Err(SftpError::WrongType)), "{result:?}");
    assert_eq!(local_names(dir.path()), vec!["alias.txt"]);
}

/// Local tree: `album/{one.txt, two.txt, inner/three.txt}`.
fn local_tree(dir: &std::path::Path) -> std::path::PathBuf {
    let root = dir.join("album");
    std::fs::create_dir_all(root.join("inner")).expect("mkdir");
    std::fs::write(root.join("one.txt"), b"1").expect("write");
    std::fs::write(root.join("two.txt"), b"22").expect("write");
    std::fs::write(root.join("inner/three.txt"), b"333").expect("write");
    root
}

#[tokio::test]
async fn folders_with_surrounding_spaces_are_uploaded() {
    let fs = sample_fs();
    let client = connect(Arc::clone(&fs)).await;
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().join("Project ");
    std::fs::create_dir_all(root.join(" old")).expect("mkdir");
    std::fs::write(root.join(" old/a.txt"), b"a").expect("write");
    let done = upload_entry(
        &client,
        &root,
        "/home/user",
        TreeLimits::default(),
        &CancellationToken::new(),
        &mut |_| {},
    )
    .await
    .expect("upload");
    assert!(done.is_complete(), "{done:?}");
    assert_eq!(
        file_content(&fs, "/home/user/Project / old/a.txt").as_deref(),
        Some(&b"a"[..])
    );
}

#[tokio::test]
async fn folder_upload_creates_the_tree_and_never_overwrites() {
    let fs = sample_fs();
    let client = connect(Arc::clone(&fs)).await;
    let dir = tempfile::tempdir().expect("tempdir");
    let root = local_tree(dir.path());
    let mut last = None;
    let done = upload_entry(
        &client,
        &root,
        "/home/user",
        TreeLimits::default(),
        &CancellationToken::new(),
        &mut |p| last = Some(p),
    )
    .await
    .expect("upload");
    assert_eq!((done.files, done.folders, done.bytes), (3, 2, 6));
    assert!(done.is_complete());
    assert_eq!(
        file_content(&fs, "/home/user/album/inner/three.txt").as_deref(),
        Some(&b"333"[..])
    );
    assert_eq!(
        last,
        Some(Progress {
            done: 6,
            total: Some(6)
        })
    );
    // Sending the folder again fails as a whole: nothing is merged.
    std::fs::write(root.join("one.txt"), b"changed").expect("write");
    let again = upload_entry(
        &client,
        &root,
        "/home/user",
        TreeLimits::default(),
        &CancellationToken::new(),
        &mut |_| {},
    )
    .await;
    assert!(matches!(again, Err(SftpError::AlreadyExists)), "{again:?}");
    assert_eq!(
        file_content(&fs, "/home/user/album/one.txt").as_deref(),
        Some(&b"1"[..])
    );
    // A single file with an existing name fails for that file.
    let single = upload_entry(
        &client,
        &root.join("one.txt"),
        "/home/user/album",
        TreeLimits::default(),
        &CancellationToken::new(),
        &mut |_| {},
    )
    .await;
    assert!(matches!(single, Err(SftpError::AlreadyExists)));
}

#[cfg(unix)]
#[tokio::test]
async fn folder_upload_skips_links_and_unsafe_names_and_reports_failures() {
    use std::os::unix::fs::PermissionsExt;

    let fs = sample_fs();
    let client = connect(Arc::clone(&fs)).await;
    let dir = tempfile::tempdir().expect("tempdir");
    let root = local_tree(dir.path());
    let private = dir.path().join("private");
    std::fs::create_dir(&private).expect("mkdir");
    std::fs::write(private.join("secret.txt"), b"never sent").expect("write");
    std::os::unix::fs::symlink(&private, root.join("outside")).expect("symlink");
    std::os::unix::fs::symlink(root.join("one.txt"), root.join("alias.txt")).expect("symlink");
    std::fs::write(root.join("bad\u{1b}name.txt"), b"x").expect("write");
    std::fs::write(root.join("a:b"), b"x").expect("write");
    let locked = root.join("locked.txt");
    std::fs::write(&locked, b"x").expect("write");
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).expect("chmod");
    // Running as root can read the file anyway.
    let unreadable = std::fs::File::open(&locked).is_err();

    let done = upload_entry(
        &client,
        &root,
        "/home/user",
        TreeLimits::default(),
        &CancellationToken::new(),
        &mut |_| {},
    )
    .await
    .expect("upload");
    let outcome = &done;
    assert_eq!(outcome.skipped_links, 2, "{outcome:?}");
    assert_eq!(outcome.skipped_other, 2, "{outcome:?}");
    if unreadable {
        assert_eq!(outcome.files, 3);
        assert_eq!(outcome.failed, 1);
    }
    let map = fs.lock().expect("lock");
    assert!(!map.keys().any(|k| k.contains("secret") || k.contains("outside")));
    assert!(!map.keys().any(|k| k.contains("alias") || k.contains("bad")));
    drop(map);
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o600)).expect("chmod");
}

#[tokio::test]
async fn folder_upload_stops_at_the_limits_before_sending() {
    let fs = sample_fs();
    let client = connect(Arc::clone(&fs)).await;
    let dir = tempfile::tempdir().expect("tempdir");
    let mut path = dir.path().join("deep");
    for level in 1..=MAX_TREE_DEPTH + 1 {
        path = path.join(format!("d{level}"));
    }
    std::fs::create_dir_all(&path).expect("mkdir");
    let result = upload_entry(
        &client,
        &dir.path().join("deep"),
        "/home/user",
        TreeLimits::default(),
        &CancellationToken::new(),
        &mut |_| {},
    )
    .await;
    assert!(matches!(result, Err(SftpError::TooDeep)), "{result:?}");
    assert!(node(&fs, "/home/user/deep").is_none());

    // The real entry limit: one entry too many.
    let wide = dir.path().join("wide");
    std::fs::create_dir(&wide).expect("mkdir");
    for n in 0..=MAX_TREE_ENTRIES {
        std::fs::write(wide.join(format!("f{n}")), b"").expect("write");
    }
    let result = upload_entry(
        &client,
        &wide,
        "/home/user",
        TreeLimits::default(),
        &CancellationToken::new(),
        &mut |_| {},
    )
    .await;
    assert!(matches!(result, Err(SftpError::TooManyEntries)), "{result:?}");
    assert!(node(&fs, "/home/user/wide").is_none());
}

#[tokio::test]
async fn cancelled_folder_upload_sends_nothing() {
    let fs = sample_fs();
    let client = connect(Arc::clone(&fs)).await;
    let dir = tempfile::tempdir().expect("tempdir");
    let root = local_tree(dir.path());
    let cancel = CancellationToken::new();
    cancel.cancel();
    let result = upload_entry(
        &client,
        &root,
        "/home/user",
        TreeLimits::default(),
        &cancel,
        &mut |_| {},
    )
    .await;
    assert!(matches!(result, Err(SftpError::Cancelled)));
    assert!(node(&fs, "/home/user/album").is_none());
}
