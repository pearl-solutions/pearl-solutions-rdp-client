//! End-to-end tests of the SSH engine against an in-process russh server
//! listening on 127.0.0.1. No external host or real credential is used.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use domain::SessionFailure;
use domain::{FailureKind, SecretString, SessionId, SessionStatus};
use protocol_api::{
    BoxFuture, ChannelOpener, EngineCommand, EngineContext, EngineEvent, FileSlot, RdpCertificate,
    RenderSignal, SessionEngine, SshHostKey, TrustOutcome, TrustVerifier,
};
use russh::keys::agent::Constraint;
use russh::keys::agent::client::AgentClient;
use russh::keys::ssh_key::LineEnding;
use russh::keys::{Algorithm, PrivateKey, PublicKey};
use russh::server::{Auth, Msg, Session};
use russh::{Channel, ChannelId};
use ssh_engine::{
    AgentConnection, AgentConnector, MAX_AGENT_IDENTITIES, SshAuth, SshChannels, SshConnectRequest, SshEngine,
};
use terminal_engine::TerminalEmulator;
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

const USER: &str = "tester";
const PASSWORD: &str = "correct horse";
const WAIT: Duration = Duration::from_secs(10);
/// Titles and bells the server sends at once for the input "flood".
const FLOOD: usize = 500;

#[derive(Clone)]
struct TestServer {
    /// Public keys accepted for `USER`.
    client_keys: Arc<Vec<PublicKey>>,
    /// Number of public keys offered (probes without a signature).
    offers: Arc<AtomicUsize>,
    /// Number of signed public key attempts the server checked.
    signed_attempts: Arc<AtomicUsize>,
    /// When set, the server opens an agent channel once the shell starts
    /// and reports whether the client accepted it.
    agent_probe: Option<mpsc::UnboundedSender<bool>>,
    /// Accept the `sftp` subsystem (a minimal in-memory SFTP server).
    sftp: bool,
    /// Number of PTY and shell requests received.
    shells: Arc<AtomicUsize>,
    /// Session channels kept for the SFTP subsystem.
    open_channels: Arc<Mutex<HashMap<ChannelId, Channel<Msg>>>>,
    /// Cancelled to make the server disconnect its SFTP clients.
    kick: CancellationToken,
}

impl TestServer {
    fn authorizes(&self, user: &str, key: &PublicKey) -> bool {
        user == USER && self.client_keys.iter().any(|k| k.key_data() == key.key_data())
    }
}

impl russh::server::Handler for TestServer {
    type Error = russh::Error;

    async fn auth_password(&mut self, user: &str, password: &str) -> Result<Auth, Self::Error> {
        if user == USER && password == PASSWORD {
            Ok(Auth::Accept)
        } else {
            Ok(Auth::reject())
        }
    }

    async fn auth_publickey_offered(
        &mut self,
        user: &str,
        offer: russh::server::PublicKeyOffer<'_>,
    ) -> Result<Auth, Self::Error> {
        self.offers.fetch_add(1, Ordering::SeqCst);
        if self.authorizes(user, offer.public_key) {
            Ok(Auth::Accept)
        } else {
            Ok(Auth::reject())
        }
    }

    async fn auth_publickey(
        &mut self,
        user: &str,
        key: russh::server::VerifiedPublicKey<'_>,
    ) -> Result<Auth, Self::Error> {
        self.signed_attempts.fetch_add(1, Ordering::SeqCst);
        if self.authorizes(user, key.public_key) {
            Ok(Auth::Accept)
        } else {
            Ok(Auth::reject())
        }
    }

    async fn channel_open_session(
        &mut self,
        channel: Channel<Msg>,
        reply: russh::server::ChannelOpenHandle,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        if self.sftp {
            self.open_channels
                .lock()
                .expect("lock")
                .insert(channel.id(), channel);
        }
        reply.accept().await;
        Ok(())
    }

    async fn pty_request(
        &mut self,
        channel: ChannelId,
        _term: &str,
        _col_width: u32,
        _row_height: u32,
        _pix_width: u32,
        _pix_height: u32,
        _modes: &[(russh::Pty, u32)],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.shells.fetch_add(1, Ordering::SeqCst);
        session.channel_success(channel)?;
        Ok(())
    }

    async fn shell_request(&mut self, channel: ChannelId, session: &mut Session) -> Result<(), Self::Error> {
        self.shells.fetch_add(1, Ordering::SeqCst);
        session.channel_success(channel)?;
        session.data(channel, b"welcome\r\n".to_vec())?;
        if let Some(probe) = self.agent_probe.take() {
            let handle = session.handle();
            tokio::spawn(async move {
                let accepted = handle.channel_open_agent().await.is_ok();
                let _ = probe.send(accepted);
            });
        }
        Ok(())
    }

    async fn subsystem_request(
        &mut self,
        channel: ChannelId,
        name: &str,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        let opened = self.open_channels.lock().expect("lock").remove(&channel);
        match opened {
            Some(stream) if self.sftp && name == "sftp" => {
                session.channel_success(channel)?;
                russh_sftp::server::run(stream.into_stream(), MiniSftp { listed: false }).await;
                let handle = session.handle();
                let kick = self.kick.clone();
                tokio::spawn(async move {
                    kick.cancelled().await;
                    let _ = handle
                        .disconnect(russh::Disconnect::ByApplication, "bye".into(), "en".into())
                        .await;
                });
            }
            _ => session.channel_failure(channel)?,
        }
        Ok(())
    }

    async fn window_change_request(
        &mut self,
        channel: ChannelId,
        col_width: u32,
        row_height: u32,
        _pix_width: u32,
        _pix_height: u32,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        session.data(channel, format!("size:{col_width}x{row_height}\r\n").into_bytes())?;
        Ok(())
    }

    async fn data(
        &mut self,
        channel: ChannelId,
        data: &[u8],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        if data == b"bye" {
            session.exit_status_request(channel, 0)?;
            session.eof(channel)?;
            session.close(channel)?;
            return Ok(());
        }
        if data == b"logout" {
            session.data(channel, b"\x1b]0;busy\x07".to_vec())?;
            session.data(channel, b"\x1b]0;reset\x07".to_vec())?;
            session.close(channel)?;
            return Ok(());
        }
        if data == b"flood" {
            for i in 0..FLOOD {
                session.data(channel, format!("\x1b]0;title {i}\x07\x07").into_bytes())?;
            }
            return Ok(());
        }
        session.data(channel, data.to_vec())?;
        Ok(())
    }
}

/// A minimal SFTP server: the home directory is `/`, which holds one file.
struct MiniSftp {
    listed: bool,
}

impl russh_sftp::server::Handler for MiniSftp {
    type Error = russh_sftp::protocol::StatusCode;

    fn unimplemented(&self) -> Self::Error {
        russh_sftp::protocol::StatusCode::OpUnsupported
    }

    async fn init(
        &mut self,
        _version: u32,
        _extensions: HashMap<String, String>,
    ) -> Result<russh_sftp::protocol::Version, Self::Error> {
        Ok(russh_sftp::protocol::Version::new())
    }

    async fn realpath(&mut self, id: u32, _path: String) -> Result<russh_sftp::protocol::Name, Self::Error> {
        Ok(russh_sftp::protocol::Name {
            id,
            files: vec![russh_sftp::protocol::File::dummy("/")],
        })
    }

    async fn opendir(&mut self, id: u32, _path: String) -> Result<russh_sftp::protocol::Handle, Self::Error> {
        self.listed = false;
        Ok(russh_sftp::protocol::Handle {
            id,
            handle: "root".into(),
        })
    }

    async fn readdir(&mut self, id: u32, _handle: String) -> Result<russh_sftp::protocol::Name, Self::Error> {
        if std::mem::replace(&mut self.listed, true) {
            return Err(russh_sftp::protocol::StatusCode::Eof);
        }
        let mut attrs = russh_sftp::protocol::FileAttributes::empty();
        attrs.set_regular(true);
        attrs.size = Some(5);
        Ok(russh_sftp::protocol::Name {
            id,
            files: vec![russh_sftp::protocol::File::new("hello.txt", attrs)],
        })
    }

    async fn close(&mut self, id: u32, _handle: String) -> Result<russh_sftp::protocol::Status, Self::Error> {
        Ok(russh_sftp::protocol::Status {
            id,
            status_code: russh_sftp::protocol::StatusCode::Ok,
            error_message: "Ok".into(),
            language_tag: "en-US".into(),
        })
    }
}

struct Server {
    port: u16,
    host_key: PrivateKey,
    offers: Arc<AtomicUsize>,
    signed_attempts: Arc<AtomicUsize>,
    shells: Arc<AtomicUsize>,
    kick: CancellationToken,
}

async fn start_server(host_key: PrivateKey, client_key: Option<PublicKey>) -> Server {
    start_server_with(host_key, client_key.into_iter().collect(), None).await
}

async fn start_server_with(
    host_key: PrivateKey,
    client_keys: Vec<PublicKey>,
    agent_probe: Option<mpsc::UnboundedSender<bool>>,
) -> Server {
    start_server_full(host_key, client_keys, agent_probe, false).await
}

async fn start_server_full(
    host_key: PrivateKey,
    client_keys: Vec<PublicKey>,
    agent_probe: Option<mpsc::UnboundedSender<bool>>,
    sftp: bool,
) -> Server {
    let max_auth_attempts = russh::server::Config::default().max_auth_attempts;
    start_server_limited(host_key, client_keys, agent_probe, sftp, max_auth_attempts).await
}

async fn start_server_limited(
    host_key: PrivateKey,
    client_keys: Vec<PublicKey>,
    agent_probe: Option<mpsc::UnboundedSender<bool>>,
    sftp: bool,
    max_auth_attempts: usize,
) -> Server {
    let client_keys = Arc::new(client_keys);
    let offers = Arc::new(AtomicUsize::new(0));
    let signed_attempts = Arc::new(AtomicUsize::new(0));
    let shells = Arc::new(AtomicUsize::new(0));
    let kick = CancellationToken::new();
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let config = Arc::new(russh::server::Config {
        keys: vec![host_key.clone()],
        auth_rejection_time: Duration::from_millis(10),
        auth_rejection_time_initial: Some(Duration::ZERO),
        max_auth_attempts,
        ..Default::default()
    });
    let attempts = Arc::clone(&signed_attempts);
    let offered = Arc::clone(&offers);
    let shell_requests = Arc::clone(&shells);
    let kicked = kick.clone();
    tokio::spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            let config = Arc::clone(&config);
            let handler = TestServer {
                client_keys: Arc::clone(&client_keys),
                offers: Arc::clone(&offered),
                signed_attempts: Arc::clone(&attempts),
                agent_probe: agent_probe.clone(),
                sftp,
                shells: Arc::clone(&shell_requests),
                open_channels: Arc::new(Mutex::new(HashMap::new())),
                kick: kicked.clone(),
            };
            tokio::spawn(async move {
                if let Ok(session) = russh::server::run_stream(config, socket, handler).await {
                    let _ = session.await;
                }
            });
        }
    });
    Server {
        port,
        host_key,
        offers,
        signed_attempts,
        shells,
        kick,
    }
}

fn random_key() -> PrivateKey {
    PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519).expect("key")
}

struct Verifier {
    outcome: TrustOutcome,
    seen: Mutex<Vec<SshHostKey>>,
}

impl Verifier {
    fn new(outcome: TrustOutcome) -> Arc<Self> {
        Arc::new(Self {
            outcome,
            seen: Mutex::new(Vec::new()),
        })
    }
}

impl TrustVerifier for Verifier {
    fn verify_ssh_host_key(&self, _: SessionId, key: SshHostKey) -> BoxFuture<'static, TrustOutcome> {
        self.seen.lock().expect("lock").push(key);
        let outcome = self.outcome;
        Box::pin(async move { outcome })
    }

    fn verify_rdp_certificate(&self, _: SessionId, _: RdpCertificate) -> BoxFuture<'static, TrustOutcome> {
        Box::pin(async { TrustOutcome::Rejected })
    }

    fn verify_tls_certificate(
        &self,
        _: SessionId,
        _: protocol_api::TlsCertificate,
    ) -> BoxFuture<'static, TrustOutcome> {
        Box::pin(async { TrustOutcome::Rejected })
    }
}

struct Running {
    events: mpsc::Receiver<EngineEvent>,
    commands: mpsc::Sender<EngineCommand>,
    cancel: CancellationToken,
    terminal: Arc<Mutex<TerminalEmulator>>,
    signal: Arc<RenderSignal>,
    channels: Arc<SshChannels>,
    task: tokio::task::JoinHandle<()>,
}

impl Running {
    async fn next_status(&mut self) -> SessionStatus {
        tokio::time::timeout(WAIT, async {
            loop {
                match self.events.recv().await {
                    Some(EngineEvent::Status(status)) => return status,
                    Some(_) => {}
                    None => panic!("engine ended without status"),
                }
            }
        })
        .await
        .expect("status in time")
    }

    async fn until_status(&mut self, pred: impl Fn(&SessionStatus) -> bool) -> SessionStatus {
        loop {
            let status = self.next_status().await;
            if pred(&status) {
                return status;
            }
        }
    }

    async fn wait_for_text(&mut self, needle: &str) {
        let terminal = Arc::clone(&self.terminal);
        let signal = Arc::clone(&self.signal);
        let found = tokio::time::timeout(WAIT, async {
            loop {
                signal.clear();
                let text: String = {
                    let term = terminal.lock().expect("lock");
                    term.snapshot().lines.iter().map(|l| l.text() + "\n").collect()
                };
                if text.contains(needle) {
                    return;
                }
                match self.events.recv().await {
                    Some(_) => {}
                    None => panic!("engine ended"),
                }
            }
        })
        .await;
        assert!(found.is_ok(), "text {needle:?} not found");
    }
}

fn start_engine(port: u16, auth: SshAuth, verifier: Arc<dyn TrustVerifier>) -> Running {
    start_engine_with(port, auth, verifier, None)
}

fn start_engine_with(
    port: u16,
    auth: SshAuth,
    verifier: Arc<dyn TrustVerifier>,
    agent: Option<Arc<dyn AgentConnector>>,
) -> Running {
    let terminal = Arc::new(Mutex::new(TerminalEmulator::new(80, 24, 100)));
    let signal = Arc::new(RenderSignal::default());
    let channels = SshChannels::new();
    let engine = SshEngine::new(
        SshConnectRequest {
            host: "127.0.0.1".into(),
            port,
            username: USER.into(),
            auth,
            connect_timeout: Duration::from_secs(5),
            keepalive_interval: None,
            term: "xterm-256color".into(),
        },
        Arc::clone(&terminal),
        Arc::clone(&signal),
        verifier,
        Arc::clone(&channels),
    );
    let engine = match agent {
        Some(agent) => engine.with_agent_connector(agent),
        None => engine,
    };
    let (event_tx, event_rx) = mpsc::channel(64);
    let (cmd_tx, cmd_rx) = mpsc::channel(64);
    let cancel = CancellationToken::new();
    let ctx = EngineContext {
        session_id: SessionId::new(),
        events: event_tx,
        commands: cmd_rx,
        cancel: cancel.clone(),
    };
    let task = tokio::spawn(Box::new(engine).run(ctx));
    Running {
        events: event_rx,
        commands: cmd_tx,
        cancel,
        terminal,
        signal,
        channels,
        task,
    }
}

fn password(pw: &str) -> SshAuth {
    SshAuth::Password(SecretString::from(pw))
}

#[tokio::test]
async fn unknown_host_key_rejected_by_user_aborts_before_auth() {
    let server = start_server(random_key(), None).await;
    let verifier = Verifier::new(TrustOutcome::Rejected);
    let mut run = start_engine(server.port, password(PASSWORD), verifier.clone());
    let status = run.until_status(|s| matches!(s, SessionStatus::Failed(_))).await;
    assert!(matches!(status, SessionStatus::Failed(f) if f.kind == FailureKind::HostKeyRejected));
    let seen = verifier.seen.lock().expect("lock").clone();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].algorithm, "ssh-ed25519");
    let expected = server
        .host_key
        .public_key()
        .fingerprint(russh::keys::HashAlg::Sha256)
        .to_string();
    assert_eq!(seen[0].fingerprint, expected);
    assert!(seen[0].fingerprint.starts_with("SHA256:"));
    assert_eq!(seen[0].port, server.port);
}

#[tokio::test]
async fn changed_host_key_is_reported() {
    let server = start_server(random_key(), None).await;
    let mut run = start_engine(
        server.port,
        password(PASSWORD),
        Verifier::new(TrustOutcome::Changed),
    );
    let status = run.until_status(|s| matches!(s, SessionStatus::Failed(_))).await;
    assert!(matches!(status, SessionStatus::Failed(f) if f.kind == FailureKind::HostKeyChanged));
}

#[tokio::test]
async fn wrong_password_fails_authentication() {
    let server = start_server(random_key(), None).await;
    let mut run = start_engine(
        server.port,
        password("wrong"),
        Verifier::new(TrustOutcome::Trusted),
    );
    assert_eq!(run.next_status().await, SessionStatus::Resolving);
    assert_eq!(run.next_status().await, SessionStatus::Connecting);
    assert_eq!(run.next_status().await, SessionStatus::Authenticating);
    let status = run.next_status().await;
    assert!(matches!(status, SessionStatus::Failed(f) if f.kind == FailureKind::Authentication));
}

#[tokio::test]
async fn interactive_shell_echo_resize_and_remote_close() {
    let server = start_server(random_key(), None).await;
    let mut run = start_engine(
        server.port,
        password(PASSWORD),
        Verifier::new(TrustOutcome::Trusted),
    );
    run.until_status(|s| *s == SessionStatus::Connected).await;
    run.wait_for_text("welcome").await;

    run.commands
        .send(EngineCommand::TerminalInput(b"ping-123".to_vec()))
        .await
        .expect("send");
    run.wait_for_text("ping-123").await;

    run.commands
        .send(EngineCommand::TerminalResize { cols: 100, rows: 30 })
        .await
        .expect("resize");
    run.wait_for_text("size:100x30").await;
    assert_eq!(run.terminal.lock().expect("lock").size(), (100, 30));

    // The SFTP subsystem is refused by this server: the opener reports it.
    let err = run.channels.open_subsystem("sftp").await.err().expect("refused");
    assert!(err.contains("sftp"));

    run.commands
        .send(EngineCommand::TerminalInput(b"bye".to_vec()))
        .await
        .expect("send");
    let status = run.until_status(|s| *s == SessionStatus::Disconnected).await;
    assert_eq!(status, SessionStatus::Disconnected);
    tokio::time::timeout(WAIT, run.task)
        .await
        .expect("engine stops")
        .expect("no panic");
}

#[tokio::test]
async fn a_flood_of_titles_and_bells_is_coalesced() {
    let server = start_server(random_key(), None).await;
    let mut run = start_engine(
        server.port,
        password(PASSWORD),
        Verifier::new(TrustOutcome::Trusted),
    );
    run.until_status(|s| *s == SessionStatus::Connected).await;
    run.wait_for_text("welcome").await;
    run.commands
        .send(EngineCommand::TerminalInput(b"flood".to_vec()))
        .await
        .expect("send");

    // The latest title and the bell still arrive.
    let last = format!("title {}", FLOOD - 1);
    let (mut titles, mut bells, mut done) = (0, 0, false);
    tokio::time::timeout(WAIT, async {
        while !done || bells == 0 {
            match run.events.recv().await.expect("engine runs") {
                EngineEvent::TitleChanged(title) => {
                    titles += 1;
                    done = title == last;
                }
                EngineEvent::Bell => bells += 1,
                _ => {}
            }
        }
    })
    .await
    .expect("last title in time");
    assert!(
        titles < FLOOD / 5 && bells < FLOOD / 5,
        "{titles} titles, {bells} bells"
    );
    run.cancel.cancel();
}

#[tokio::test]
async fn the_title_set_on_logout_is_reported() {
    let server = start_server(random_key(), None).await;
    let mut run = start_engine(
        server.port,
        password(PASSWORD),
        Verifier::new(TrustOutcome::Trusted),
    );
    run.until_status(|s| *s == SessionStatus::Connected).await;
    run.commands
        .send(EngineCommand::TerminalInput(b"logout".to_vec()))
        .await
        .expect("send");
    let mut last = None;
    tokio::time::timeout(WAIT, async {
        loop {
            match run.events.recv().await.expect("engine runs") {
                EngineEvent::TitleChanged(title) => last = Some(title),
                EngineEvent::Status(SessionStatus::Disconnected) => break,
                _ => {}
            }
        }
    })
    .await
    .expect("disconnected in time");
    assert_eq!(last.as_deref(), Some("reset"));
}

#[tokio::test]
async fn cancellation_stops_a_connected_engine() {
    let server = start_server(random_key(), None).await;
    let mut run = start_engine(
        server.port,
        password(PASSWORD),
        Verifier::new(TrustOutcome::Trusted),
    );
    run.until_status(|s| *s == SessionStatus::Connected).await;
    run.cancel.cancel();
    tokio::time::timeout(WAIT, run.task)
        .await
        .expect("engine stops")
        .expect("no panic");
    // After cancellation the channel opener no longer holds the connection.
    assert!(run.channels.open_subsystem("sftp").await.is_err());
}

fn write_key(dir: &tempfile::TempDir, key: &PrivateKey) -> PathBuf {
    let path = dir.path().join("id_ed25519");
    let pem = key.to_openssh(LineEnding::LF).expect("encode");
    std::fs::write(&path, pem.as_bytes()).expect("write");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).expect("chmod");
    }
    path
}

#[tokio::test]
async fn public_key_authentication() {
    let client_key = random_key();
    let server = start_server(random_key(), Some(client_key.public_key().clone())).await;
    let dir = tempfile::tempdir().expect("tempdir");
    let path = write_key(&dir, &client_key);
    let mut run = start_engine(
        server.port,
        SshAuth::PrivateKey {
            path,
            passphrase: None,
        },
        Verifier::new(TrustOutcome::Trusted),
    );
    run.until_status(|s| *s == SessionStatus::Connected).await;
    run.wait_for_text("welcome").await;
}

#[tokio::test]
async fn unauthorized_public_key_is_rejected() {
    let server = start_server(random_key(), Some(random_key().public_key().clone())).await;
    let dir = tempfile::tempdir().expect("tempdir");
    let path = write_key(&dir, &random_key());
    let mut run = start_engine(
        server.port,
        SshAuth::PrivateKey {
            path,
            passphrase: None,
        },
        Verifier::new(TrustOutcome::Trusted),
    );
    let status = run.until_status(|s| matches!(s, SessionStatus::Failed(_))).await;
    assert!(matches!(status, SessionStatus::Failed(f) if f.kind == FailureKind::Authentication));
}

#[tokio::test]
async fn missing_key_file_is_a_credentials_failure() {
    let server = start_server(random_key(), None).await;
    let mut run = start_engine(
        server.port,
        SshAuth::PrivateKey {
            path: PathBuf::from("/nonexistent/pearl-solutions-remote-client-test-key"),
            passphrase: None,
        },
        Verifier::new(TrustOutcome::Trusted),
    );
    let status = run.until_status(|s| matches!(s, SessionStatus::Failed(_))).await;
    assert!(matches!(status, SessionStatus::Failed(f) if f.kind == FailureKind::Credentials));
}

#[tokio::test]
async fn refused_connection_is_typed() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.expect("bind");
    let port = listener.local_addr().expect("addr").port();
    drop(listener);
    let mut run = start_engine(port, password(PASSWORD), Verifier::new(TrustOutcome::Trusted));
    let status = run.until_status(|s| matches!(s, SessionStatus::Failed(_))).await;
    assert!(matches!(status, SessionStatus::Failed(f) if f.kind == FailureKind::ConnectionRefused));
}

#[tokio::test]
async fn non_ssh_server_is_a_protocol_error() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.expect("bind");
    let port = listener.local_addr().expect("addr").port();
    tokio::spawn(async move {
        use tokio::io::AsyncWriteExt;
        if let Ok((mut socket, _)) = listener.accept().await {
            let _ = socket.write_all(b"HTTP/1.1 400 Bad Request\r\n\r\n").await;
            let _ = socket.shutdown().await;
        }
    });
    let mut run = start_engine(port, password(PASSWORD), Verifier::new(TrustOutcome::Trusted));
    let status = run.until_status(|s| matches!(s, SessionStatus::Failed(_))).await;
    assert!(matches!(
        status,
        SessionStatus::Failed(f) if matches!(f.kind, FailureKind::Protocol | FailureKind::Network)
    ));
}

/// In-process SSH agent (`russh::keys::agent::server`) reached over
/// in-memory streams. No socket and no environment variable is used.
struct TestAgent {
    connections: mpsc::UnboundedSender<tokio::io::DuplexStream>,
    opened: AtomicUsize,
}

impl TestAgent {
    /// Starts an agent holding `keys`; keys marked `true` need a
    /// confirmation, which `agent` answers.
    async fn start<A>(agent: A, keys: &[(&PrivateKey, bool)]) -> Arc<Self>
    where
        A: russh::keys::agent::server::Agent + Sync,
    {
        let (tx, rx) = mpsc::unbounded_channel::<tokio::io::DuplexStream>();
        let listener = Box::pin(futures::stream::unfold(rx, |mut rx| async move {
            rx.recv().await.map(|stream| (Ok(stream), rx))
        }));
        tokio::spawn(russh::keys::agent::server::serve(listener, agent));
        let this = Arc::new(Self {
            connections: tx,
            opened: AtomicUsize::new(0),
        });
        let mut client = AgentClient::connect(this.open());
        for (key, confirm) in keys {
            let constraints: &[Constraint] = if *confirm { &[Constraint::Confirm] } else { &[] };
            client
                .add_identity(key, constraints)
                .await
                .expect("seed the agent");
        }
        this.opened.store(0, Ordering::SeqCst);
        this
    }

    fn open(&self) -> tokio::io::DuplexStream {
        let (ours, theirs) = tokio::io::duplex(64 * 1024);
        self.opened.fetch_add(1, Ordering::SeqCst);
        self.connections.send(theirs).expect("agent running");
        ours
    }
}

impl AgentConnector for TestAgent {
    fn connect(&self) -> BoxFuture<'static, Result<AgentConnection, SessionFailure>> {
        let stream = self.open();
        Box::pin(async move { Ok(Box::new(stream) as AgentConnection) })
    }
}

/// Agent behaviour: the first confirmation is refused, later ones are
/// granted. (The russh agent lists its keys in hash order, so the test
/// cannot rely on which key comes first.)
#[derive(Clone)]
struct RefuseFirstConfirmation {
    asked: Arc<AtomicUsize>,
}

impl russh::keys::agent::server::Agent for RefuseFirstConfirmation {
    fn confirm(
        self,
        _key: Arc<PrivateKey>,
    ) -> Box<dyn std::future::Future<Output = (Self, bool)> + Unpin + Send> {
        let granted = self.asked.fetch_add(1, Ordering::SeqCst) > 0;
        Box::new(futures::future::ready((self, granted)))
    }
}

/// An agent whose connection drops before answering.
struct DeadAgent;

impl AgentConnector for DeadAgent {
    fn connect(&self) -> BoxFuture<'static, Result<AgentConnection, SessionFailure>> {
        let (ours, theirs) = tokio::io::duplex(1024);
        drop(theirs);
        Box::pin(async move { Ok(Box::new(ours) as AgentConnection) })
    }
}

/// No agent can be reached.
struct NoAgent;

impl AgentConnector for NoAgent {
    fn connect(&self) -> BoxFuture<'static, Result<AgentConnection, SessionFailure>> {
        Box::pin(async {
            Err(SessionFailure::new(
                FailureKind::Credentials,
                "no SSH agent is available: SSH_AUTH_SOCK is not set",
            ))
        })
    }
}

async fn agent_run(server: &Server, agent: Arc<dyn AgentConnector>) -> Running {
    start_engine_with(
        server.port,
        SshAuth::Agent,
        Verifier::new(TrustOutcome::Trusted),
        Some(agent),
    )
}

async fn failure_of(run: &mut Running) -> SessionFailure {
    match run.until_status(|s| matches!(s, SessionStatus::Failed(_))).await {
        SessionStatus::Failed(failure) => failure,
        _ => unreachable!(),
    }
}

#[tokio::test]
async fn agent_with_the_authorized_key_connects() {
    let client_key = random_key();
    let server = start_server(random_key(), Some(client_key.public_key().clone())).await;
    let other = random_key();
    let agent = TestAgent::start((), &[(&other, false), (&client_key, false)]).await;
    let mut run = agent_run(&server, agent.clone()).await;
    run.until_status(|s| *s == SessionStatus::Connected).await;
    run.wait_for_text("welcome").await;
    // One agent connection per authentication; the unauthorized key is
    // refused at the probe and never signed.
    assert_eq!(agent.opened.load(Ordering::SeqCst), 1);
    assert_eq!(server.signed_attempts.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn agent_with_only_other_keys_fails_authentication() {
    let server = start_server(random_key(), Some(random_key().public_key().clone())).await;
    let (a, b) = (random_key(), random_key());
    let agent = TestAgent::start((), &[(&a, false), (&b, false)]).await;
    let mut run = agent_run(&server, agent).await;
    let failure = failure_of(&mut run).await;
    assert_eq!(failure.kind, FailureKind::Authentication);
    assert_eq!(server.signed_attempts.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn agent_offers_at_most_five_keys() {
    let server = start_server(random_key(), Some(random_key().public_key().clone())).await;
    let others: Vec<PrivateKey> = (0..MAX_AGENT_IDENTITIES + 2).map(|_| random_key()).collect();
    let keys: Vec<(&PrivateKey, bool)> = others.iter().map(|k| (k, false)).collect();
    let agent = TestAgent::start((), &keys).await;
    let mut run = agent_run(&server, agent).await;
    let failure = failure_of(&mut run).await;
    assert_eq!(failure.kind, FailureKind::Authentication);
    assert_eq!(server.offers.load(Ordering::SeqCst), MAX_AGENT_IDENTITIES);
}

#[tokio::test]
async fn server_closing_after_refused_agent_keys_fails_authentication() {
    // Like OpenSSH `MaxAuthTries 2`: the server disconnects at the third key.
    let server = start_server_limited(
        random_key(),
        vec![random_key().public_key().clone()],
        None,
        false,
        2,
    )
    .await;
    let others: Vec<PrivateKey> = (0..4).map(|_| random_key()).collect();
    let keys: Vec<(&PrivateKey, bool)> = others.iter().map(|k| (k, false)).collect();
    let agent = TestAgent::start((), &keys).await;
    let mut run = agent_run(&server, agent).await;
    let failure = failure_of(&mut run).await;
    assert_eq!(failure.kind, FailureKind::Authentication);
    assert!(failure.message.contains("closed the connection"));
}

#[tokio::test]
async fn empty_agent_is_a_credentials_failure() {
    let server = start_server(random_key(), Some(random_key().public_key().clone())).await;
    let agent = TestAgent::start((), &[]).await;
    let mut run = agent_run(&server, agent).await;
    let failure = failure_of(&mut run).await;
    assert_eq!(failure.kind, FailureKind::Credentials);
    assert!(failure.message.contains("no key"));
}

#[tokio::test]
async fn key_the_agent_refuses_to_sign_moves_on_to_the_next() {
    let (first, second) = (random_key(), random_key());
    let server = start_server_with(
        random_key(),
        vec![first.public_key().clone(), second.public_key().clone()],
        None,
    )
    .await;
    let asked = Arc::new(AtomicUsize::new(0));
    let agent = TestAgent::start(
        RefuseFirstConfirmation {
            asked: Arc::clone(&asked),
        },
        &[(&first, true), (&second, true)],
    )
    .await;
    let mut run = agent_run(&server, agent).await;
    run.until_status(|s| *s == SessionStatus::Connected).await;
    // The first key was refused by the agent, the second one signed.
    assert_eq!(asked.load(Ordering::SeqCst), 2);
    assert_eq!(server.offers.load(Ordering::SeqCst), 2);
    assert_eq!(server.signed_attempts.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn unreachable_agent_is_a_credentials_failure() {
    let server = start_server(random_key(), Some(random_key().public_key().clone())).await;
    let mut run = agent_run(&server, Arc::new(NoAgent)).await;
    let failure = failure_of(&mut run).await;
    assert_eq!(failure.kind, FailureKind::Credentials);
    assert!(failure.message.contains("SSH_AUTH_SOCK"));

    let mut run = agent_run(&server, Arc::new(DeadAgent)).await;
    let failure = failure_of(&mut run).await;
    assert_eq!(failure.kind, FailureKind::Credentials);
}

#[tokio::test]
async fn agent_forward_channel_from_the_server_is_rejected() {
    let (probe_tx, mut probe_rx) = mpsc::unbounded_channel();
    let server = start_server_with(random_key(), Vec::new(), Some(probe_tx)).await;
    let mut run = start_engine(
        server.port,
        password(PASSWORD),
        Verifier::new(TrustOutcome::Trusted),
    );
    run.until_status(|s| *s == SessionStatus::Connected).await;
    let accepted = tokio::time::timeout(WAIT, probe_rx.recv())
        .await
        .expect("probe in time")
        .expect("probe result");
    assert!(!accepted, "the client must refuse agent forwarding channels");
    // The session keeps working after the refusal.
    run.commands
        .send(EngineCommand::TerminalInput(b"still-here".to_vec()))
        .await
        .expect("send");
    run.wait_for_text("still-here").await;
}

// ----- files sessions (ADR 0021) ---------------------------------------------

struct FilesRun {
    events: mpsc::Receiver<EngineEvent>,
    commands: mpsc::Sender<EngineCommand>,
    cancel: CancellationToken,
    slot: Arc<FileSlot>,
    task: tokio::task::JoinHandle<()>,
}

impl FilesRun {
    async fn until_status(&mut self, pred: impl Fn(&SessionStatus) -> bool) -> SessionStatus {
        tokio::time::timeout(WAIT, async {
            loop {
                match self.events.recv().await {
                    Some(EngineEvent::Status(status)) if pred(&status) => return status,
                    Some(_) => {}
                    None => panic!("engine ended without the expected status"),
                }
            }
        })
        .await
        .expect("status in time")
    }
}

fn start_files_engine(
    port: u16,
    auth: SshAuth,
    verifier: Arc<dyn TrustVerifier>,
    agent: Option<Arc<dyn AgentConnector>>,
) -> FilesRun {
    let slot = FileSlot::new();
    let engine = SshEngine::files(
        SshConnectRequest {
            host: "127.0.0.1".into(),
            port,
            username: USER.into(),
            auth,
            connect_timeout: Duration::from_secs(5),
            keepalive_interval: None,
            term: "xterm-256color".into(),
        },
        verifier,
        Arc::clone(&slot),
    );
    let engine = match agent {
        Some(agent) => engine.with_agent_connector(agent),
        None => engine,
    };
    let (event_tx, event_rx) = mpsc::channel(64);
    let (cmd_tx, cmd_rx) = mpsc::channel(64);
    let cancel = CancellationToken::new();
    let ctx = EngineContext {
        session_id: SessionId::new(),
        events: event_tx,
        commands: cmd_rx,
        cancel: cancel.clone(),
    };
    let task = tokio::spawn(Box::new(engine).run(ctx));
    FilesRun {
        events: event_rx,
        commands: cmd_tx,
        cancel,
        slot,
        task,
    }
}

#[tokio::test]
async fn files_session_opens_sftp_without_a_shell_and_ends_with_the_server() {
    let server = start_server_full(random_key(), Vec::new(), None, true).await;
    let mut run = start_files_engine(
        server.port,
        password(PASSWORD),
        Verifier::new(TrustOutcome::Trusted),
        None,
    );
    assert!(run.slot.get().is_none());
    run.until_status(|s| *s == SessionStatus::Connected).await;
    let fs = run.slot.get().expect("published once connected");
    assert_eq!(fs.home().await.expect("home"), "/");
    let listing = fs.list("/").await.expect("list");
    assert_eq!(listing.entries.len(), 1);
    assert_eq!(listing.entries[0].name, "hello.txt");
    // No PTY and no shell were requested; terminal input is ignored.
    assert_eq!(server.shells.load(Ordering::SeqCst), 0);
    run.commands
        .send(EngineCommand::TerminalInput(b"ls".to_vec()))
        .await
        .expect("send");

    // The server ends the connection: the session is disconnected (never
    // reconnected) and the slot no longer hands out the dead client.
    server.kick.cancel();
    run.until_status(|s| *s == SessionStatus::Disconnected).await;
    assert!(run.slot.get().is_none());
    tokio::time::timeout(WAIT, run.task)
        .await
        .expect("engine stops")
        .expect("no panic");
    assert!(fs.home().await.is_err());
}

#[tokio::test]
async fn cancelling_a_files_session_clears_its_slot() {
    let server = start_server_full(random_key(), Vec::new(), None, true).await;
    let mut run = start_files_engine(
        server.port,
        password(PASSWORD),
        Verifier::new(TrustOutcome::Trusted),
        None,
    );
    run.until_status(|s| *s == SessionStatus::Connected).await;
    assert!(run.slot.is_connected());
    run.cancel.cancel();
    tokio::time::timeout(WAIT, run.task)
        .await
        .expect("engine stops")
        .expect("no panic");
    assert!(!run.slot.is_connected());
}

#[tokio::test]
async fn files_session_fails_when_sftp_is_refused() {
    let server = start_server(random_key(), None).await;
    let mut run = start_files_engine(
        server.port,
        password(PASSWORD),
        Verifier::new(TrustOutcome::Trusted),
        None,
    );
    let status = run.until_status(|s| matches!(s, SessionStatus::Failed(_))).await;
    assert!(
        matches!(&status, SessionStatus::Failed(f) if f.kind == FailureKind::Protocol && f.message.contains("sftp")),
        "{status:?}"
    );
    assert!(run.slot.get().is_none());
    assert_eq!(server.shells.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn files_session_checks_the_host_key_and_credentials() {
    let server = start_server_full(random_key(), Vec::new(), None, true).await;
    let verifier = Verifier::new(TrustOutcome::Rejected);
    let mut run = start_files_engine(server.port, password(PASSWORD), verifier.clone(), None);
    let status = run.until_status(|s| matches!(s, SessionStatus::Failed(_))).await;
    assert!(matches!(status, SessionStatus::Failed(f) if f.kind == FailureKind::HostKeyRejected));
    assert_eq!(verifier.seen.lock().expect("lock").len(), 1);
    assert!(run.slot.get().is_none());

    let mut run = start_files_engine(
        server.port,
        password("wrong"),
        Verifier::new(TrustOutcome::Trusted),
        None,
    );
    let status = run.until_status(|s| matches!(s, SessionStatus::Failed(_))).await;
    assert!(matches!(status, SessionStatus::Failed(f) if f.kind == FailureKind::Authentication));
    assert!(run.slot.get().is_none());
}

#[tokio::test]
async fn files_session_authenticates_with_the_agent() {
    let client_key = random_key();
    let server = start_server_full(random_key(), vec![client_key.public_key().clone()], None, true).await;
    let agent = TestAgent::start((), &[(&client_key, false)]).await;
    let mut run = start_files_engine(
        server.port,
        SshAuth::Agent,
        Verifier::new(TrustOutcome::Trusted),
        Some(agent),
    );
    run.until_status(|s| *s == SessionStatus::Connected).await;
    let fs = run.slot.get().expect("connected");
    assert_eq!(fs.home().await.expect("home"), "/");
    assert_eq!(server.signed_attempts.load(Ordering::SeqCst), 1);
}
