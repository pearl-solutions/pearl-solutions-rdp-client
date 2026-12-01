//! SFTP client tests against an in-memory `russh-sftp` server connected
//! through an in-process duplex pipe. No network or real file server.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};

use russh_sftp::protocol::{
    Attrs, Data, File, FileAttributes, Handle, Name, OpenFlags, Status, StatusCode, Version,
};
use sftp_engine::{Progress, SftpClient, SftpError};
use tokio_util::sync::CancellationToken;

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
        let fs = self.fs.lock().map_err(|_| StatusCode::Failure)?;
        let files = fs
            .iter()
            .filter_map(|(path, node)| {
                let rest = path.strip_prefix(&prefix)?;
                (!rest.is_empty() && !rest.contains('/')).then(|| File::new(rest, attrs_of(node)))
            })
            // Hostile names a malicious server could send.
            .chain([
                File::new("../escape", FileAttributes::empty()),
                File::new("bad\u{1b}name", FileAttributes::empty()),
                File::new(".", FileAttributes::empty()),
            ])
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

    async fn remove(&mut self, id: u32, filename: String) -> Result<Status, Self::Error> {
        self.fs
            .lock()
            .map_err(|_| StatusCode::Failure)?
            .remove(&normalize(&filename));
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
    Arc::new(Mutex::new(fs))
}

#[tokio::test]
async fn listing_is_sorted_and_filters_hostile_names() {
    let client = connect(sample_fs()).await;
    assert_eq!(client.home().await.expect("home"), "/home/user");
    let listing = client.list(".").await.expect("list");
    assert_eq!(listing.path, "/home/user");
    let names: Vec<_> = listing.entries.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(names, vec!["docs", "a.txt", "data.bin"]);
    assert!(listing.entries[0].is_dir);
    assert_eq!(listing.entries[2].size, 200_000);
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
