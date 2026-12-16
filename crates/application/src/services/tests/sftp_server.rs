//! A minimal in-memory SFTP server (folders only) for files sessions.

use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, Mutex};

use russh_sftp::protocol::{Attrs, File, FileAttributes, Handle, Name, Status, StatusCode, Version};

/// Folder paths (absolute, normalized), shared with the test.
pub type Tree = Arc<Mutex<BTreeSet<String>>>;

pub fn tree(folders: &[&str]) -> Tree {
    Arc::new(Mutex::new(folders.iter().map(|f| (*f).to_owned()).collect()))
}

pub struct Server {
    tree: Tree,
    handles: HashMap<String, bool>,
}

impl Server {
    pub fn new(tree: &Tree) -> Self {
        Self {
            tree: Arc::clone(tree),
            handles: HashMap::new(),
        }
    }

    fn folders(&self) -> Result<std::sync::MutexGuard<'_, BTreeSet<String>>, StatusCode> {
        self.tree.lock().map_err(|_| StatusCode::Failure)
    }
}

fn ok(id: u32) -> Status {
    Status {
        id,
        status_code: StatusCode::Ok,
        error_message: "Ok".into(),
        language_tag: "en-US".into(),
    }
}

fn dir_attrs() -> FileAttributes {
    let mut attrs = FileAttributes::empty();
    attrs.set_dir(true);
    attrs.permissions = Some(0o040_755);
    attrs
}

fn children(folders: &BTreeSet<String>, dir: &str) -> Vec<String> {
    let prefix = if dir == "/" {
        "/".to_owned()
    } else {
        format!("{dir}/")
    };
    folders
        .iter()
        .filter_map(|f| f.strip_prefix(&prefix))
        .filter(|rest| !rest.is_empty() && !rest.contains('/'))
        .map(str::to_owned)
        .collect()
}

impl russh_sftp::server::Handler for Server {
    type Error = StatusCode;

    fn unimplemented(&self) -> Self::Error {
        StatusCode::OpUnsupported
    }

    async fn init(&mut self, _version: u32, _ext: HashMap<String, String>) -> Result<Version, Self::Error> {
        Ok(Version::new())
    }

    async fn realpath(&mut self, id: u32, path: String) -> Result<Name, Self::Error> {
        let path = if path == "." || path.is_empty() {
            "/".to_owned()
        } else {
            path
        };
        Ok(Name {
            id,
            files: vec![File::dummy(path)],
        })
    }

    async fn lstat(&mut self, id: u32, path: String) -> Result<Attrs, Self::Error> {
        if self.folders()?.contains(&path) {
            Ok(Attrs {
                id,
                attrs: dir_attrs(),
            })
        } else {
            Err(StatusCode::NoSuchFile)
        }
    }

    async fn stat(&mut self, id: u32, path: String) -> Result<Attrs, Self::Error> {
        self.lstat(id, path).await
    }

    async fn opendir(&mut self, id: u32, path: String) -> Result<Handle, Self::Error> {
        if !self.folders()?.contains(&path) {
            return Err(StatusCode::NoSuchFile);
        }
        self.handles.insert(path.clone(), false);
        Ok(Handle { id, handle: path })
    }

    async fn readdir(&mut self, id: u32, handle: String) -> Result<Name, Self::Error> {
        let done = self.handles.get_mut(&handle).ok_or(StatusCode::Failure)?;
        if std::mem::replace(done, true) {
            return Err(StatusCode::Eof);
        }
        let names = children(&*self.folders()?, &handle);
        Ok(Name {
            id,
            files: names.into_iter().map(|n| File::new(n, dir_attrs())).collect(),
        })
    }

    async fn close(&mut self, id: u32, handle: String) -> Result<Status, Self::Error> {
        self.handles.remove(&handle);
        Ok(ok(id))
    }

    async fn mkdir(&mut self, id: u32, path: String, _attrs: FileAttributes) -> Result<Status, Self::Error> {
        if self.folders()?.insert(path) {
            Ok(ok(id))
        } else {
            Err(StatusCode::Failure)
        }
    }

    async fn rmdir(&mut self, id: u32, path: String) -> Result<Status, Self::Error> {
        let mut folders = self.folders()?;
        if !children(&folders, &path).is_empty() || !folders.remove(&path) {
            return Err(StatusCode::Failure);
        }
        Ok(ok(id))
    }

    async fn rename(&mut self, id: u32, from: String, to: String) -> Result<Status, Self::Error> {
        let mut folders = self.folders()?;
        if folders.contains(&to) || !children(&folders, &from).is_empty() || !folders.remove(&from) {
            return Err(StatusCode::Failure);
        }
        folders.insert(to);
        Ok(ok(id))
    }
}
