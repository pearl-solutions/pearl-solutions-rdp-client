//! An in-process FTP server for the engine tests: 127.0.0.1 only, an
//! in-memory folder tree, scripted features (MLST, EPSV, AUTH TLS) and a
//! log of every command received.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use suppaftp::tokio_rustls::TlsAcceptor;
use suppaftp::tokio_rustls::rustls::ServerConfig;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio_util::sync::CancellationToken;

pub const USER: &str = "test-user";
pub const PASS: &str = "test-pass";

trait Io: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Io for T {}

#[derive(Clone)]
pub enum Node {
    Dir,
    File(Vec<u8>),
}

pub struct Config {
    /// `AUTH TLS` is accepted with this configuration; refused when `None`.
    pub tls: Option<Arc<ServerConfig>>,
    /// Data connections (defaults to `tls`).
    pub data_tls: Option<Arc<ServerConfig>>,
    /// `FEAT` announces `MLST` (and `MLSD`/`MLST` work).
    pub mlst: bool,
    /// `EPSV` works; refused with 502 otherwise.
    pub epsv: bool,
    /// Lines added to every listing.
    pub extra_lines: Vec<String>,
    /// `LIST` hides dot-files (vsftpd's default).
    pub hide_dot_files: bool,
    /// `SIZE` works; refused with 502 otherwise.
    pub size: bool,
    /// Data connections are closed without TLS close_notify.
    pub unclean_data_close: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            tls: None,
            data_tls: None,
            mlst: true,
            epsv: true,
            extra_lines: Vec::new(),
            hide_dot_files: false,
            size: true,
            unclean_data_close: false,
        }
    }
}

pub struct Server {
    pub addr: SocketAddr,
    pub log: Arc<Mutex<Vec<String>>>,
    pub fs: Arc<Mutex<BTreeMap<String, Node>>>,
    pub connections: Arc<AtomicUsize>,
    /// Closes every control connection.
    pub kill: CancellationToken,
}

impl Server {
    pub fn log(&self) -> Vec<String> {
        self.log.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    pub fn put(&self, path: &str, node: Node) {
        self.fs
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(path.to_owned(), node);
    }

    pub fn get(&self, path: &str) -> Option<Node> {
        self.fs
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(path)
            .cloned()
    }

    pub fn connections(&self) -> usize {
        self.connections.load(Ordering::SeqCst)
    }

    /// Whether a command starting with `prefix` was received.
    pub fn received(&self, prefix: &str) -> bool {
        self.log().iter().any(|line| line.starts_with(prefix))
    }
}

struct Shared {
    config: Config,
    log: Arc<Mutex<Vec<String>>>,
    fs: Arc<Mutex<BTreeMap<String, Node>>>,
    kill: CancellationToken,
}

pub async fn start(config: Config) -> Server {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let mut tree = BTreeMap::new();
    tree.insert("/".to_owned(), Node::Dir);
    let shared = Arc::new(Shared {
        config,
        log: Arc::default(),
        fs: Arc::new(Mutex::new(tree)),
        kill: CancellationToken::new(),
    });
    let connections = Arc::new(AtomicUsize::new(0));
    let server = Server {
        addr,
        log: Arc::clone(&shared.log),
        fs: Arc::clone(&shared.fs),
        connections: Arc::clone(&connections),
        kill: shared.kill.clone(),
    };
    tokio::spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            connections.fetch_add(1, Ordering::SeqCst);
            let shared = Arc::clone(&shared);
            tokio::spawn(async move {
                let kill = shared.kill.clone();
                tokio::select! {
                    () = kill.cancelled() => {}
                    _ = session(socket, shared) => {}
                }
            });
        }
    });
    server
}

fn normalize(cwd: &str, arg: &str) -> String {
    let joined = if arg.starts_with('/') {
        arg.to_owned()
    } else {
        format!("{}/{arg}", cwd.trim_end_matches('/'))
    };
    let mut parts: Vec<&str> = Vec::new();
    for part in joined.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    format!("/{}", parts.join("/"))
}

fn children(fs: &BTreeMap<String, Node>, dir: &str) -> Vec<(String, Node)> {
    let prefix = if dir == "/" {
        "/".to_owned()
    } else {
        format!("{dir}/")
    };
    fs.iter()
        .filter_map(|(path, node)| {
            let rest = path.strip_prefix(&prefix)?;
            (!rest.is_empty() && !rest.contains('/')).then(|| (rest.to_owned(), node.clone()))
        })
        .collect()
}

fn parent(path: &str) -> String {
    match path.rfind('/') {
        Some(0) | None => "/".to_owned(),
        Some(i) => path[..i].to_owned(),
    }
}

async fn reply(control: &mut BufReader<Box<dyn Io>>, text: &str) -> std::io::Result<()> {
    control
        .get_mut()
        .write_all(format!("{text}\r\n").as_bytes())
        .await?;
    control.get_mut().flush().await
}

/// Accepts the data connection of a data command (TLS when `PROT P`).
async fn accept_data(
    shared: &Shared,
    passive: &mut Option<TcpListener>,
    prot_p: bool,
) -> Option<Box<dyn Io>> {
    let listener = passive.take()?;
    let (socket, _) = tokio::time::timeout(Duration::from_secs(5), listener.accept())
        .await
        .ok()?
        .ok()?;
    let tls = shared.config.data_tls.as_ref().or(shared.config.tls.as_ref());
    match (prot_p, tls) {
        (true, Some(config)) => {
            let stream = TlsAcceptor::from(Arc::clone(config)).accept(socket).await.ok()?;
            Some(Box::new(stream))
        }
        _ => Some(Box::new(socket)),
    }
}

async fn send_data(shared: &Shared, mut data: Box<dyn Io>, bytes: &[u8]) {
    let _ = data.write_all(bytes).await;
    if shared.config.unclean_data_close {
        // Dropped without shutdown: no close_notify on a TLS stream.
        let _ = data.flush().await;
    } else {
        let _ = data.shutdown().await;
    }
}

#[allow(clippy::too_many_lines)] // one match over the supported commands
async fn session(socket: TcpStream, shared: Arc<Shared>) -> std::io::Result<()> {
    let config = &shared.config;
    let mut control: BufReader<Box<dyn Io>> = BufReader::new(Box::new(socket));
    reply(&mut control, "220 fake server ready").await?;
    let mut cwd = "/".to_owned();
    let mut user: Option<String> = None;
    let mut logged_in = false;
    let mut prot_p = false;
    let mut passive: Option<TcpListener> = None;
    let mut rename_from: Option<String> = None;
    loop {
        let mut line = String::new();
        if control.read_line(&mut line).await? == 0 {
            return Ok(());
        }
        let line = line.trim_end_matches(['\r', '\n']).to_owned();
        shared
            .log
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(line.clone());
        let (command, arg) = match line.split_once(' ') {
            Some((command, arg)) => (command.to_ascii_uppercase(), arg.to_owned()),
            None => (line.to_ascii_uppercase(), String::new()),
        };
        let open = matches!(
            command.as_str(),
            "AUTH" | "PBSZ" | "PROT" | "USER" | "PASS" | "FEAT" | "QUIT" | "NOOP"
        );
        if !open && !logged_in {
            reply(&mut control, "530 please log in").await?;
            continue;
        }
        let path = normalize(&cwd, &arg);
        match command.as_str() {
            "AUTH" => match &config.tls {
                Some(tls) => {
                    reply(&mut control, "234 starting TLS").await?;
                    let inner = control.into_inner();
                    let stream = TlsAcceptor::from(Arc::clone(tls)).accept(inner).await?;
                    control = BufReader::new(Box::new(stream));
                }
                None => reply(&mut control, "502 AUTH not supported").await?,
            },
            "PBSZ" => reply(&mut control, "200 PBSZ=0").await?,
            "PROT" => {
                prot_p = arg.eq_ignore_ascii_case("P");
                reply(&mut control, "200 protection set").await?;
            }
            "USER" => {
                user = Some(arg);
                reply(&mut control, "331 password required").await?;
            }
            "PASS" => {
                if user.as_deref() == Some(USER) && arg == PASS {
                    logged_in = true;
                    reply(&mut control, "230 logged in").await?;
                } else {
                    reply(&mut control, "530 login incorrect").await?;
                }
            }
            "FEAT" => {
                let mut text = String::from("211-Features:\r\n PASV\r\n SIZE\r\n");
                if config.epsv {
                    text.push_str(" EPSV\r\n");
                }
                if config.mlst {
                    text.push_str(" MLST type*;size*;modify*;\r\n");
                }
                text.push_str("211 End");
                reply(&mut control, &text).await?;
            }
            "TYPE" => reply(&mut control, "200 type set").await?,
            "NOOP" => reply(&mut control, "200 ok").await?,
            "QUIT" => {
                reply(&mut control, "221 bye").await?;
                return Ok(());
            }
            "PWD" => {
                let quoted = cwd.replace('"', "\"\"");
                reply(&mut control, &format!("257 \"{quoted}\" is the current folder")).await?;
            }
            "CWD" => {
                let is_dir = matches!(
                    shared
                        .fs
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .get(&path),
                    Some(Node::Dir)
                );
                if is_dir {
                    cwd = path;
                    reply(&mut control, "250 ok").await?;
                } else {
                    reply(&mut control, "550 no such folder").await?;
                }
            }
            "EPSV" if config.epsv => {
                let listener = TcpListener::bind("127.0.0.1:0").await?;
                let port = listener.local_addr()?.port();
                passive = Some(listener);
                reply(
                    &mut control,
                    &format!("229 Entering Extended Passive Mode (|||{port}|)"),
                )
                .await?;
            }
            "PASV" => {
                let listener = TcpListener::bind("127.0.0.1:0").await?;
                let port = listener.local_addr()?.port();
                passive = Some(listener);
                // A bogus address: the client must ignore it.
                reply(
                    &mut control,
                    &format!(
                        "227 Entering Passive Mode (10,255,255,1,{},{})",
                        port / 256,
                        port % 256
                    ),
                )
                .await?;
            }
            "MLSD" | "LIST" => {
                let dir = if arg.is_empty() { cwd.clone() } else { path };
                let listing = {
                    let fs = shared.fs.lock().unwrap_or_else(PoisonError::into_inner);
                    if !matches!(fs.get(&dir), Some(Node::Dir)) {
                        None
                    } else {
                        let mut text = String::new();
                        if command == "MLSD" {
                            text.push_str(&format!("type=cdir;modify=20240102030405; {dir}\r\n"));
                        } else {
                            text.push_str("total 1\r\n");
                        }
                        for (name, node) in children(&fs, &dir) {
                            if command == "LIST" && config.hide_dot_files && name.starts_with('.') {
                                continue;
                            }
                            let (is_dir, size) = match &node {
                                Node::Dir => (true, 0),
                                Node::File(data) => (false, data.len()),
                            };
                            if command == "MLSD" {
                                let kind = if is_dir { "dir" } else { "file" };
                                text.push_str(&format!(
                                    "type={kind};size={size};modify=20240102030405; {name}\r\n"
                                ));
                            } else {
                                let mode = if is_dir { "drwxr-xr-x" } else { "-rw-r--r--" };
                                text.push_str(&format!(
                                    "{mode} 1 owner group {size} Jan 02 03:04 {name}\r\n"
                                ));
                            }
                        }
                        for extra in &config.extra_lines {
                            text.push_str(extra);
                            text.push_str("\r\n");
                        }
                        Some(text)
                    }
                };
                if command == "MLSD" && !config.mlst {
                    reply(&mut control, "500 unknown command").await?;
                    continue;
                }
                let Some(text) = listing else {
                    reply(&mut control, "550 no such folder").await?;
                    continue;
                };
                reply(&mut control, "150 here it comes").await?;
                match accept_data(&shared, &mut passive, prot_p).await {
                    Some(data) => {
                        send_data(&shared, data, text.as_bytes()).await;
                        reply(&mut control, "226 done").await?;
                    }
                    None => reply(&mut control, "425 no data connection").await?,
                }
            }
            "MLST" if config.mlst => {
                let node = shared
                    .fs
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .get(&path)
                    .cloned();
                match node {
                    Some(Node::Dir) => {
                        reply(
                            &mut control,
                            &format!("250-Listing\r\n type=dir; {path}\r\n250 End"),
                        )
                        .await?;
                    }
                    Some(Node::File(data)) => {
                        let size = data.len();
                        reply(
                            &mut control,
                            &format!("250-Listing\r\n type=file;size={size}; {path}\r\n250 End"),
                        )
                        .await?;
                    }
                    None => reply(&mut control, "550 not found").await?,
                }
            }
            "SIZE" if config.size => {
                let node = shared
                    .fs
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .get(&path)
                    .cloned();
                match node {
                    Some(Node::File(data)) => reply(&mut control, &format!("213 {}", data.len())).await?,
                    _ => reply(&mut control, "550 not a file").await?,
                }
            }
            "RETR" => {
                let node = shared
                    .fs
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .get(&path)
                    .cloned();
                let Some(Node::File(data)) = node else {
                    reply(&mut control, "550 not a file").await?;
                    continue;
                };
                reply(&mut control, "150 sending").await?;
                match accept_data(&shared, &mut passive, prot_p).await {
                    Some(stream) => {
                        send_data(&shared, stream, &data).await;
                        reply(&mut control, "226 done").await?;
                    }
                    None => reply(&mut control, "425 no data connection").await?,
                }
            }
            "STOR" => {
                if !matches!(
                    shared
                        .fs
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .get(&parent(&path)),
                    Some(Node::Dir)
                ) {
                    reply(&mut control, "550 no such folder").await?;
                    continue;
                }
                shared
                    .fs
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .insert(path.clone(), Node::File(Vec::new()));
                reply(&mut control, "150 ready").await?;
                match accept_data(&shared, &mut passive, prot_p).await {
                    Some(mut stream) => {
                        let mut data = Vec::new();
                        let _ = stream.read_to_end(&mut data).await;
                        let _ = stream.shutdown().await;
                        shared
                            .fs
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .insert(path, Node::File(data));
                        reply(&mut control, "226 stored").await?;
                    }
                    None => reply(&mut control, "425 no data connection").await?,
                }
            }
            "DELE" => {
                let ok = {
                    let mut fs = shared.fs.lock().unwrap_or_else(PoisonError::into_inner);
                    matches!(fs.get(&path), Some(Node::File(_))) && fs.remove(&path).is_some()
                };
                reply(&mut control, if ok { "250 deleted" } else { "550 not a file" }).await?;
            }
            "MKD" => {
                let ok = {
                    let mut fs = shared.fs.lock().unwrap_or_else(PoisonError::into_inner);
                    let ok = !fs.contains_key(&path) && matches!(fs.get(&parent(&path)), Some(Node::Dir));
                    if ok {
                        fs.insert(path.clone(), Node::Dir);
                    }
                    ok
                };
                if ok {
                    reply(&mut control, &format!("257 \"{path}\" created")).await?;
                } else {
                    reply(&mut control, "550 cannot create").await?;
                }
            }
            "RMD" => {
                let ok = {
                    let mut fs = shared.fs.lock().unwrap_or_else(PoisonError::into_inner);
                    matches!(fs.get(&path), Some(Node::Dir))
                        && children(&fs, &path).is_empty()
                        && path != "/"
                        && fs.remove(&path).is_some()
                };
                reply(&mut control, if ok { "250 removed" } else { "550 cannot remove" }).await?;
            }
            "RNFR" => {
                if shared
                    .fs
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .contains_key(&path)
                {
                    rename_from = Some(path);
                    reply(&mut control, "350 ready for RNTO").await?;
                } else {
                    reply(&mut control, "550 not found").await?;
                }
            }
            "RNTO" => {
                let Some(from) = rename_from.take() else {
                    reply(&mut control, "503 RNFR first").await?;
                    continue;
                };
                {
                    let mut fs = shared.fs.lock().unwrap_or_else(PoisonError::into_inner);
                    let moved: Vec<(String, Node)> = fs
                        .iter()
                        .filter(|(p, _)| **p == from || p.starts_with(&format!("{from}/")))
                        .map(|(p, n)| (p.clone(), n.clone()))
                        .collect();
                    for (old, node) in moved {
                        fs.remove(&old);
                        fs.insert(format!("{path}{}", &old[from.len()..]), node);
                    }
                }
                reply(&mut control, "250 renamed").await?;
            }
            _ => reply(&mut control, "502 not implemented").await?,
        }
    }
}
