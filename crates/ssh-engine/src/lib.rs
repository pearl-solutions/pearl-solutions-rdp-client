//! SSH engine: transport, host key verification, authentication and an
//! interactive PTY shell, built on `russh`.
//!
//! Security properties:
//! * The server host key is always submitted to a [`TrustVerifier`]; there
//!   is no "accept everything" mode. Waiting for the user's answer does not
//!   count against the connection timeout.
//! * Algorithms are russh's safe defaults minus the SHA-1 `ssh-rsa` host key
//!   signature. There is no fallback to weaker algorithms.
//! * No command is executed automatically: only a login shell is requested.
//! * Private key files are refused when they are readable by other users
//!   (Unix) or larger than [`MAX_KEY_FILE_BYTES`].
//! * Secrets are held in [`SecretString`]s and never logged. Host names and
//!   user names are not logged either; logs only carry the session id.

mod errors;

use std::borrow::Cow;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as StdMutex, PoisonError};
use std::time::Duration;

use domain::{FailureKind, SecretString, SessionFailure, SessionId, SessionStatus};
use protocol_api::{
    BoxFuture, ByteStream, ChannelOpener, EngineCommand, EngineContext, EngineEvent, RenderSignal,
    SessionEngine, SharedTerminal, SshHostKey, TrustOutcome, TrustVerifier,
};
use russh::client::{self, Handle};
use russh::keys::{Algorithm, EcdsaCurve, HashAlg, PrivateKeyWithHashAlg, PublicKeyOrCertificate};
use russh::{ChannelMsg, Disconnect, Preferred};
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tracing::{debug, info, warn};

pub use errors::map_russh_error;

/// Maximum size of a private key file.
pub const MAX_KEY_FILE_BYTES: u64 = 64 * 1024;
/// Capacity of the outgoing data queue (chunks).
const WRITE_QUEUE_CAPACITY: usize = 256;
/// Maximum size of one input chunk.
pub const MAX_INPUT_CHUNK: usize = 64 * 1024;
/// Time allowed for the server to accept a subsystem (SFTP) request.
const SUBSYSTEM_TIMEOUT: Duration = Duration::from_secs(15);
/// Time allowed for a graceful SSH disconnect.
const DISCONNECT_TIMEOUT: Duration = Duration::from_secs(2);

/// Authentication material resolved by the application layer.
pub enum SshAuth {
    /// Password authentication.
    Password(SecretString),
    /// Private key file with an optional passphrase.
    PrivateKey {
        /// Key file path.
        path: PathBuf,
        /// Passphrase, if the key is encrypted.
        passphrase: Option<SecretString>,
    },
}

impl std::fmt::Debug for SshAuth {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SshAuth::Password(_) => f.write_str("SshAuth::Password([REDACTED])"),
            SshAuth::PrivateKey { .. } => f.write_str("SshAuth::PrivateKey([REDACTED])"),
        }
    }
}

/// Everything needed to open one SSH connection.
#[derive(Debug)]
pub struct SshConnectRequest {
    /// Host name or IP address.
    pub host: String,
    /// TCP port.
    pub port: u16,
    /// Remote user.
    pub username: String,
    /// Authentication.
    pub auth: SshAuth,
    /// Timeout for resolution, TCP connect, handshake and authentication.
    pub connect_timeout: Duration,
    /// Keepalive interval (`None` disables keepalives).
    pub keepalive_interval: Option<Duration>,
    /// `TERM` value for the PTY.
    pub term: String,
}

type ClientHandle = Handle<ClientHandler>;

/// Slot holding the live SSH connection, used to open extra channels
/// (SFTP) while the session is connected.
#[derive(Default)]
pub struct SshChannels {
    handle: StdMutex<Option<Arc<ClientHandle>>>,
}

impl SshChannels {
    /// Creates an empty slot.
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    fn set(&self, handle: Option<Arc<ClientHandle>>) {
        *self.handle.lock().unwrap_or_else(PoisonError::into_inner) = handle;
    }

    fn get(&self) -> Option<Arc<ClientHandle>> {
        self.handle.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }
}

impl ChannelOpener for SshChannels {
    fn open_subsystem(&self, name: &'static str) -> BoxFuture<'static, Result<Box<dyn ByteStream>, String>> {
        let handle = self.get();
        Box::pin(async move {
            let handle = handle.ok_or_else(|| "the session is not connected".to_owned())?;
            let open = async move {
                let mut channel = handle
                    .channel_open_session()
                    .await
                    .map_err(|e| map_russh_error(&e).message)?;
                channel
                    .request_subsystem(true, name)
                    .await
                    .map_err(|e| map_russh_error(&e).message)?;
                loop {
                    match channel.wait().await {
                        Some(ChannelMsg::Success) => break,
                        Some(ChannelMsg::Failure) | None | Some(ChannelMsg::Close) => {
                            return Err(format!("the server refused the {name} subsystem"));
                        }
                        Some(_) => {}
                    }
                }
                Ok(Box::new(channel.into_stream()) as Box<dyn ByteStream>)
            };
            tokio::time::timeout(SUBSYSTEM_TIMEOUT, open)
                .await
                .map_err(|_| format!("the server did not answer the {name} subsystem request"))?
        })
    }
}

/// russh client handler: host key verification.
pub struct ClientHandler {
    verifier: Arc<dyn TrustVerifier>,
    session_id: SessionId,
    host: String,
    port: u16,
    outcome: Arc<StdMutex<Option<TrustOutcome>>>,
    prompting: Arc<AtomicBool>,
}

impl client::Handler for ClientHandler {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        server_public_key: &PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        let PublicKeyOrCertificate::PublicKey { key, .. } = server_public_key else {
            // Host certificates are not requested (empty preference list),
            // so receiving one is unexpected: refuse it.
            *self.outcome.lock().unwrap_or_else(PoisonError::into_inner) = Some(TrustOutcome::Rejected);
            return Ok(false);
        };
        let info = SshHostKey {
            host: self.host.clone(),
            port: self.port,
            algorithm: key.algorithm().as_str().to_owned(),
            fingerprint: key.fingerprint(HashAlg::Sha256).to_string(),
        };
        self.prompting.store(true, Ordering::SeqCst);
        let outcome = self.verifier.verify_ssh_host_key(self.session_id, info).await;
        self.prompting.store(false, Ordering::SeqCst);
        *self.outcome.lock().unwrap_or_else(PoisonError::into_inner) = Some(outcome);
        Ok(outcome == TrustOutcome::Trusted)
    }
}

/// Algorithm preferences: russh defaults without SHA-1 `ssh-rsa`.
fn preferred_algorithms() -> Preferred {
    Preferred {
        key: Cow::Owned(vec![
            Algorithm::Ed25519,
            Algorithm::Ecdsa {
                curve: EcdsaCurve::NistP256,
            },
            Algorithm::Ecdsa {
                curve: EcdsaCurve::NistP384,
            },
            Algorithm::Ecdsa {
                curve: EcdsaCurve::NistP521,
            },
            Algorithm::Rsa {
                hash: Some(HashAlg::Sha512),
            },
            Algorithm::Rsa {
                hash: Some(HashAlg::Sha256),
            },
        ]),
        ..Preferred::default()
    }
}

/// The SSH engine for one connection attempt.
pub struct SshEngine {
    request: SshConnectRequest,
    terminal: SharedTerminal,
    signal: Arc<RenderSignal>,
    verifier: Arc<dyn TrustVerifier>,
    channels: Arc<SshChannels>,
}

impl SshEngine {
    /// Creates an engine.
    pub fn new(
        request: SshConnectRequest,
        terminal: SharedTerminal,
        signal: Arc<RenderSignal>,
        verifier: Arc<dyn TrustVerifier>,
        channels: Arc<SshChannels>,
    ) -> Self {
        Self {
            request,
            terminal,
            signal,
            verifier,
            channels,
        }
    }
}

impl SessionEngine for SshEngine {
    fn run(self: Box<Self>, mut ctx: EngineContext) -> BoxFuture<'static, ()> {
        Box::pin(async move {
            let channels = Arc::clone(&self.channels);
            let cancel = ctx.cancel.clone();
            tokio::select! {
                () = cancel.cancelled() => debug!(session = %ctx.session_id, "ssh engine cancelled"),
                () = run_session(*self, &mut ctx) => {}
            }
            channels.set(None);
        })
    }
}

/// Runs a future with a deadline that is suspended while `paused` is set
/// (used while the user answers a host key prompt).
async fn with_pausable_timeout<F: std::future::Future>(
    timeout: Duration,
    paused: &AtomicBool,
    fut: F,
) -> Option<F::Output> {
    tokio::pin!(fut);
    loop {
        tokio::select! {
            out = &mut fut => return Some(out),
            () = tokio::time::sleep(timeout) => {
                if !paused.load(Ordering::SeqCst) {
                    return None;
                }
            }
        }
    }
}

fn failure(kind: FailureKind, message: &str) -> SessionStatus {
    SessionStatus::Failed(SessionFailure::new(kind, message))
}

async fn run_session(engine: SshEngine, ctx: &mut EngineContext) {
    let request = &engine.request;
    let timeout = request.connect_timeout;

    // 1. Resolve.
    if !ctx.status(SessionStatus::Resolving).await {
        return;
    }
    let addrs = match tokio::time::timeout(
        timeout,
        tokio::net::lookup_host((request.host.as_str(), request.port)),
    )
    .await
    {
        Ok(Ok(addrs)) => addrs.collect::<Vec<_>>(),
        Ok(Err(_)) => {
            ctx.status(failure(FailureKind::Dns, "")).await;
            return;
        }
        Err(_) => {
            ctx.status(failure(FailureKind::Timeout, "name resolution timed out"))
                .await;
            return;
        }
    };
    if addrs.is_empty() {
        ctx.status(failure(FailureKind::Dns, "")).await;
        return;
    }

    // 2. TCP connection, trying each address.
    if !ctx.status(SessionStatus::Connecting).await {
        return;
    }
    let mut last_error = failure(FailureKind::Network, "");
    let mut stream = None;
    for addr in addrs {
        match tokio::time::timeout(timeout, TcpStream::connect(addr)).await {
            Ok(Ok(s)) => {
                stream = Some(s);
                break;
            }
            Ok(Err(err)) => last_error = SessionStatus::Failed(errors::map_io_error(&err)),
            Err(_) => last_error = failure(FailureKind::Timeout, "TCP connection timed out"),
        }
    }
    let Some(stream) = stream else {
        ctx.status(last_error).await;
        return;
    };
    let _ = stream.set_nodelay(true);

    // 3. SSH handshake and host key verification.
    let config = Arc::new(client::Config {
        preferred: preferred_algorithms(),
        keepalive_interval: request.keepalive_interval,
        keepalive_max: 3,
        inactivity_timeout: None,
        nodelay: true,
        ..client::Config::default()
    });
    let outcome = Arc::new(StdMutex::new(None));
    let prompting = Arc::new(AtomicBool::new(false));
    let handler = ClientHandler {
        verifier: Arc::clone(&engine.verifier),
        session_id: ctx.session_id,
        host: request.host.clone(),
        port: request.port,
        outcome: Arc::clone(&outcome),
        prompting: Arc::clone(&prompting),
    };
    let handshake = with_pausable_timeout(
        timeout,
        &prompting,
        client::connect_stream(config, stream, handler),
    )
    .await;
    let mut handle = match handshake {
        Some(Ok(handle)) => handle,
        Some(Err(err)) => {
            let trust = *outcome.lock().unwrap_or_else(PoisonError::into_inner);
            let status = match trust {
                Some(TrustOutcome::Rejected) => failure(FailureKind::HostKeyRejected, ""),
                Some(TrustOutcome::Changed) => failure(
                    FailureKind::HostKeyChanged,
                    "the server key differs from the trusted key; connection refused",
                ),
                _ => SessionStatus::Failed(map_russh_error(&err)),
            };
            ctx.status(status).await;
            return;
        }
        None => {
            ctx.status(failure(FailureKind::Timeout, "SSH handshake timed out"))
                .await;
            return;
        }
    };

    // 4. Authentication.
    if !ctx.status(SessionStatus::Authenticating).await {
        return;
    }
    match tokio::time::timeout(timeout, authenticate(&mut handle, request)).await {
        Ok(Ok(())) => {}
        Ok(Err(status)) => {
            ctx.status(status).await;
            disconnect(&handle).await;
            return;
        }
        Err(_) => {
            ctx.status(failure(FailureKind::Timeout, "authentication timed out"))
                .await;
            disconnect(&handle).await;
            return;
        }
    }

    // 5. PTY and shell.
    let handle = Arc::new(handle);
    let (cols, rows) = engine
        .terminal
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .size();
    let channel = match tokio::time::timeout(timeout, open_shell(&handle, &request.term, cols, rows)).await {
        Ok(Ok(channel)) => channel,
        Ok(Err(status)) => {
            ctx.status(status).await;
            disconnect(&handle).await;
            return;
        }
        Err(_) => {
            ctx.status(failure(FailureKind::Timeout, "opening the shell timed out"))
                .await;
            disconnect(&handle).await;
            return;
        }
    };
    engine.channels.set(Some(Arc::clone(&handle)));
    if !ctx.status(SessionStatus::Connected).await {
        disconnect(&handle).await;
        return;
    }
    info!(session = %ctx.session_id, "ssh session connected");

    // 6. Interactive loop.
    let ended_by_remote = interactive_loop(&engine, ctx, channel).await;
    engine.channels.set(None);
    disconnect(&handle).await;
    if ended_by_remote {
        ctx.status(SessionStatus::Disconnected).await;
    }
}

async fn authenticate(handle: &mut ClientHandle, request: &SshConnectRequest) -> Result<(), SessionStatus> {
    let result = match &request.auth {
        SshAuth::Password(password) => handle
            .authenticate_password(request.username.as_str(), password.expose())
            .await
            .map_err(|e| SessionStatus::Failed(map_russh_error(&e)))?,
        SshAuth::PrivateKey { path, passphrase } => {
            let key = load_private_key(path.clone(), passphrase.clone()).await?;
            let hash = handle
                .best_supported_rsa_hash()
                .await
                .map_err(|e| SessionStatus::Failed(map_russh_error(&e)))?
                .flatten();
            handle
                .authenticate_publickey(
                    request.username.as_str(),
                    PrivateKeyWithHashAlg::new(Arc::new(key), hash),
                )
                .await
                .map_err(|e| SessionStatus::Failed(map_russh_error(&e)))?
        }
    };
    if result.success() {
        Ok(())
    } else {
        Err(failure(
            FailureKind::Authentication,
            "the server rejected the credentials",
        ))
    }
}

/// Reads and decodes a private key on the blocking pool.
async fn load_private_key(
    path: PathBuf,
    passphrase: Option<SecretString>,
) -> Result<russh::keys::PrivateKey, SessionStatus> {
    let joined = tokio::task::spawn_blocking(move || {
        let text = read_key_file(&path)?;
        russh::keys::decode_secret_key(text.expose(), passphrase.as_ref().map(SecretString::expose)).map_err(
            |err| match err {
                russh::keys::Error::KeyIsEncrypted => failure(
                    FailureKind::Credentials,
                    "the private key is encrypted; a passphrase is required",
                ),
                _ => failure(
                    FailureKind::Credentials,
                    "the private key could not be decoded (wrong passphrase or unsupported format)",
                ),
            },
        )
    })
    .await;
    joined.unwrap_or_else(|_| Err(failure(FailureKind::Internal, "key loading task failed")))
}

/// Checks whether a private key file needs a passphrase (blocking I/O:
/// call it off the UI thread). Applies the same file checks as the engine.
pub fn private_key_needs_passphrase(path: &Path) -> Result<bool, SessionFailure> {
    let text = read_key_file(path).map_err(|status| match status {
        SessionStatus::Failed(failure) => failure,
        _ => SessionFailure::new(FailureKind::Internal, ""),
    })?;
    match russh::keys::decode_secret_key(text.expose(), None) {
        Ok(_) => Ok(false),
        Err(russh::keys::Error::KeyIsEncrypted) => Ok(true),
        Err(_) => Err(SessionFailure::new(
            FailureKind::Credentials,
            "the private key could not be decoded (unsupported format)",
        )),
    }
}

fn read_key_file(path: &Path) -> Result<SecretString, SessionStatus> {
    let unreadable = || failure(FailureKind::Credentials, "the private key file cannot be read");
    let metadata = std::fs::metadata(path).map_err(|_| unreadable())?;
    if !metadata.is_file() {
        return Err(unreadable());
    }
    if metadata.len() > MAX_KEY_FILE_BYTES {
        return Err(failure(
            FailureKind::Credentials,
            "the private key file is too large",
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o077 != 0 {
            return Err(failure(
                FailureKind::Credentials,
                "the private key file is accessible by other users; restrict it to mode 600",
            ));
        }
    }
    let text = std::fs::read_to_string(path).map_err(|_| unreadable())?;
    Ok(SecretString::new(text))
}

async fn open_shell(
    handle: &ClientHandle,
    term: &str,
    cols: u16,
    rows: u16,
) -> Result<russh::Channel<client::Msg>, SessionStatus> {
    let mut channel = handle
        .channel_open_session()
        .await
        .map_err(|e| SessionStatus::Failed(map_russh_error(&e)))?;
    channel
        .request_pty(true, term, u32::from(cols), u32::from(rows), 0, 0, &[])
        .await
        .map_err(|e| SessionStatus::Failed(map_russh_error(&e)))?;
    wait_reply(&mut channel, "the server refused to allocate a terminal").await?;
    channel
        .request_shell(true)
        .await
        .map_err(|e| SessionStatus::Failed(map_russh_error(&e)))?;
    wait_reply(&mut channel, "the server refused to start a shell").await?;
    Ok(channel)
}

async fn wait_reply(channel: &mut russh::Channel<client::Msg>, refused: &str) -> Result<(), SessionStatus> {
    loop {
        match channel.wait().await {
            Some(ChannelMsg::Success) => return Ok(()),
            Some(ChannelMsg::Failure) => return Err(failure(FailureKind::Protocol, refused)),
            None | Some(ChannelMsg::Close | ChannelMsg::Eof) => {
                return Err(failure(FailureKind::Network, "the channel closed during setup"));
            }
            Some(_) => {}
        }
    }
}

async fn disconnect(handle: &ClientHandle) {
    let _ = tokio::time::timeout(
        DISCONNECT_TIMEOUT,
        handle.disconnect(Disconnect::ByApplication, "", "en"),
    )
    .await;
}

/// Returns `true` when the remote side ended the session.
async fn interactive_loop(
    engine: &SshEngine,
    ctx: &mut EngineContext,
    channel: russh::Channel<client::Msg>,
) -> bool {
    let (mut reader, writer) = channel.split();
    let (write_tx, mut write_rx) = mpsc::channel::<Vec<u8>>(WRITE_QUEUE_CAPACITY);
    let writer = Arc::new(writer);
    let writer_task = {
        let writer = Arc::clone(&writer);
        tokio::spawn(async move {
            while let Some(chunk) = write_rx.recv().await {
                if writer.data(chunk.as_slice()).await.is_err() {
                    break;
                }
            }
        })
    };

    let mut commands_open = true;
    let ended_by_remote = loop {
        tokio::select! {
            command = ctx.commands.recv(), if commands_open => match command {
                None => commands_open = false,
                Some(EngineCommand::TerminalInput(bytes)) => {
                    if bytes.len() > MAX_INPUT_CHUNK {
                        warn!(session = %ctx.session_id, "oversized input chunk dropped");
                        continue;
                    }
                    // Typing scrolls the view back to live output.
                    engine.terminal.lock().unwrap_or_else(PoisonError::into_inner).scroll_to_bottom();
                    if write_tx.try_send(bytes).is_err() {
                        warn!(session = %ctx.session_id, "ssh write queue full; input dropped");
                    }
                }
                Some(EngineCommand::TerminalResize { cols, rows }) => {
                    let applied = engine
                        .terminal
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .resize(cols, rows);
                    if let Some((cols, rows)) = applied {
                        if writer.window_change(u32::from(cols), u32::from(rows), 0, 0).await.is_err() {
                            break true;
                        }
                        if engine.signal.mark() {
                            let _ = ctx.events.send(EngineEvent::OutputReady).await;
                        }
                    }
                }
                Some(EngineCommand::Rdp(_) | EngineCommand::RdpResize(_)) => {}
            },
            message = reader.wait() => match message {
                Some(ChannelMsg::Data { data }) | Some(ChannelMsg::ExtendedData { data, .. }) => {
                    let effects = engine
                        .terminal
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .feed(&data);
                    if !effects.responses.is_empty() {
                        let _ = write_tx.try_send(effects.responses);
                    }
                    if let Some(title) = effects.title {
                        let _ = ctx.events.send(EngineEvent::TitleChanged(title)).await;
                    }
                    if effects.bell {
                        let _ = ctx.events.send(EngineEvent::Bell).await;
                    }
                    if engine.signal.mark() {
                        let _ = ctx.events.send(EngineEvent::OutputReady).await;
                    }
                }
                Some(ChannelMsg::Close) | None => break true,
                Some(ChannelMsg::ExitStatus { exit_status }) => {
                    debug!(session = %ctx.session_id, exit_status, "remote shell exited");
                }
                Some(_) => {}
            },
        }
    };
    drop(write_tx);
    writer_task.abort();
    ended_by_remote
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn pausable_timeout_expires_when_not_paused() {
        let paused = AtomicBool::new(false);
        let out = with_pausable_timeout(
            Duration::from_millis(20),
            &paused,
            tokio::time::sleep(Duration::from_secs(5)),
        )
        .await;
        assert!(out.is_none());
    }

    #[tokio::test]
    async fn pausable_timeout_waits_while_paused() {
        let paused = Arc::new(AtomicBool::new(true));
        let p = Arc::clone(&paused);
        let fut = async move {
            tokio::time::sleep(Duration::from_millis(80)).await;
            p.store(false, Ordering::SeqCst);
            7
        };
        let out = with_pausable_timeout(Duration::from_millis(20), &paused, fut).await;
        assert_eq!(out, Some(7));
    }

    #[test]
    fn sha1_rsa_is_not_offered() {
        let preferred = preferred_algorithms();
        assert!(!preferred.key.contains(&Algorithm::Rsa { hash: None }));
        assert!(preferred.key.contains(&Algorithm::Ed25519));
    }

    #[test]
    fn auth_debug_is_redacted() {
        let auth = SshAuth::Password(SecretString::from("pw"));
        assert!(!format!("{auth:?}").contains("pw]"));
        assert!(!format!("{auth:?}").contains("\"pw\""));
    }

    #[cfg(unix)]
    #[test]
    fn key_file_permissions_are_checked() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("id");
        std::fs::write(&path, "data").expect("write");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).expect("chmod");
        assert!(matches!(
            read_key_file(&path),
            Err(SessionStatus::Failed(f)) if f.kind == FailureKind::Credentials && f.message.contains("600")
        ));
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).expect("chmod");
        assert!(read_key_file(&path).is_ok());
    }

    #[test]
    fn oversized_key_file_is_refused() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("big");
        std::fs::write(&path, vec![b'a'; (MAX_KEY_FILE_BYTES + 1) as usize]).expect("write");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).expect("chmod");
        }
        assert!(matches!(
            read_key_file(&path),
            Err(SessionStatus::Failed(f)) if f.message.contains("too large")
        ));
        assert!(read_key_file(&dir.path().join("missing")).is_err());
        assert!(read_key_file(dir.path()).is_err());
    }
}
