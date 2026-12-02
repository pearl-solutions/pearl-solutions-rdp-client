//! End-to-end tests of the SSH engine against an in-process russh server
//! listening on 127.0.0.1. No external host or real credential is used.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use domain::{FailureKind, SecretString, SessionId, SessionStatus};
use protocol_api::{
    BoxFuture, ChannelOpener, EngineCommand, EngineContext, EngineEvent, RdpCertificate, RenderSignal,
    SessionEngine, SshHostKey, TrustOutcome, TrustVerifier,
};
use russh::keys::ssh_key::LineEnding;
use russh::keys::{Algorithm, PrivateKey, PublicKey};
use russh::server::{Auth, Msg, Session};
use russh::{Channel, ChannelId};
use ssh_engine::{SshAuth, SshChannels, SshConnectRequest, SshEngine};
use terminal_engine::TerminalEmulator;
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

const USER: &str = "tester";
const PASSWORD: &str = "correct horse";
const WAIT: Duration = Duration::from_secs(10);

#[derive(Clone)]
struct TestServer {
    client_key: Option<PublicKey>,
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

    async fn auth_publickey(
        &mut self,
        user: &str,
        key: russh::server::VerifiedPublicKey<'_>,
    ) -> Result<Auth, Self::Error> {
        let expected = self.client_key.as_ref().map(PublicKey::key_data);
        if user == USER && expected == Some(key.public_key.key_data()) {
            Ok(Auth::Accept)
        } else {
            Ok(Auth::reject())
        }
    }

    async fn channel_open_session(
        &mut self,
        _channel: Channel<Msg>,
        reply: russh::server::ChannelOpenHandle,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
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
        session.channel_success(channel)?;
        Ok(())
    }

    async fn shell_request(&mut self, channel: ChannelId, session: &mut Session) -> Result<(), Self::Error> {
        session.channel_success(channel)?;
        session.data(channel, b"welcome\r\n".to_vec())?;
        Ok(())
    }

    async fn subsystem_request(
        &mut self,
        channel: ChannelId,
        _name: &str,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        session.channel_failure(channel)?;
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
        session.data(channel, data.to_vec())?;
        Ok(())
    }
}

struct Server {
    port: u16,
    host_key: PrivateKey,
}

async fn start_server(host_key: PrivateKey, client_key: Option<PublicKey>) -> Server {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let config = Arc::new(russh::server::Config {
        keys: vec![host_key.clone()],
        auth_rejection_time: Duration::from_millis(10),
        auth_rejection_time_initial: Some(Duration::ZERO),
        ..Default::default()
    });
    tokio::spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            let config = Arc::clone(&config);
            let handler = TestServer {
                client_key: client_key.clone(),
            };
            tokio::spawn(async move {
                if let Ok(session) = russh::server::run_stream(config, socket, handler).await {
                    let _ = session.await;
                }
            });
        }
    });
    Server { port, host_key }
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
