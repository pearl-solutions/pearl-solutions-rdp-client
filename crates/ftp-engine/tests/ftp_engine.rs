//! FTP engine tests against the in-process fake server (127.0.0.1 only;
//! certificates are generated for each run, no key material is stored).

mod fake_server;

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use domain::{FailureKind, FtpSecurity, SecretString, SessionId, SessionStatus};
use fake_server::{Config, Node, PASS, Server, USER};
use ftp_engine::{FtpConnectRequest, FtpEngine};
use protocol_api::files::{FsError, MAX_DIR_ENTRIES, RemoteFs, TransferProgress};
use protocol_api::{
    BoxFuture, EngineContext, EngineEvent, FileSlot, RdpCertificate, SessionEngine, SshHostKey,
    TlsCertificate, TlsCertificateProblem, TrustOutcome, TrustVerifier,
};
use rcgen::{BasicConstraints, CertificateParams, CertifiedIssuer, DnType, IsCa, KeyPair};
use rustls::client::WebPkiServerVerifier;
use rustls::client::danger::ServerCertVerifier;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use rustls::{RootCertStore, ServerConfig};
use suppaftp::tokio_rustls::rustls;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

// ----- certificates ----------------------------------------------------------

struct Authority {
    issuer: CertifiedIssuer<'static, KeyPair>,
}

impl Authority {
    fn new(name: &str) -> Self {
        let mut params = CertificateParams::new(Vec::<String>::new()).expect("params");
        params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        params.distinguished_name.push(DnType::CommonName, name);
        let key = KeyPair::generate().expect("key");
        Self {
            issuer: CertifiedIssuer::self_signed(params, key).expect("ca"),
        }
    }

    /// A server configuration with a fresh leaf for 127.0.0.1.
    fn server(&self, common_name: &str, resumption: bool) -> Arc<ServerConfig> {
        let mut params = CertificateParams::new(vec!["127.0.0.1".to_owned()]).expect("params");
        params.distinguished_name.push(DnType::CommonName, common_name);
        let key = KeyPair::generate().expect("key");
        let leaf = params.signed_by(&key, &self.issuer).expect("leaf");
        let mut config = ServerConfig::builder_with_provider(ftp_engine::crypto_provider())
            .with_protocol_versions(&[&rustls::version::TLS13, &rustls::version::TLS12])
            .expect("versions")
            .with_no_client_auth()
            .with_single_cert(
                vec![leaf.der().clone()],
                PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key.serialize_der())),
            )
            .expect("server config");
        if !resumption {
            // Every data handshake then shows the certificate again.
            config.session_storage = Arc::new(rustls::server::NoServerSessionStorage {});
            config.send_tls13_tickets = 0;
        }
        Arc::new(config)
    }

    fn verifier(&self) -> Arc<dyn ServerCertVerifier> {
        let mut roots = RootCertStore::empty();
        roots
            .add(CertificateDer::from(self.issuer.der().to_vec()))
            .expect("root");
        WebPkiServerVerifier::builder_with_provider(Arc::new(roots), ftp_engine::crypto_provider())
            .build()
            .expect("verifier")
    }
}

// ----- trust ------------------------------------------------------------------

/// Answers TLS prompts with `outcome`, recording the server's command log
/// at the moment of the question.
struct Trust {
    outcome: TrustOutcome,
    log: Arc<Mutex<Vec<String>>>,
    asked: Mutex<Vec<(TlsCertificate, Vec<String>)>>,
}

impl Trust {
    fn new(outcome: TrustOutcome, server: &Server) -> Arc<Self> {
        Arc::new(Self {
            outcome,
            log: Arc::clone(&server.log),
            asked: Mutex::default(),
        })
    }

    fn asked(&self) -> Vec<(TlsCertificate, Vec<String>)> {
        self.asked.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }
}

impl TrustVerifier for Trust {
    fn verify_ssh_host_key(&self, _: SessionId, _: SshHostKey) -> BoxFuture<'static, TrustOutcome> {
        Box::pin(async { TrustOutcome::Rejected })
    }

    fn verify_rdp_certificate(&self, _: SessionId, _: RdpCertificate) -> BoxFuture<'static, TrustOutcome> {
        Box::pin(async { TrustOutcome::Rejected })
    }

    fn verify_tls_certificate(
        &self,
        _: SessionId,
        certificate: TlsCertificate,
    ) -> BoxFuture<'static, TrustOutcome> {
        let log = self.log.lock().unwrap_or_else(PoisonError::into_inner).clone();
        self.asked
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push((certificate, log));
        let outcome = self.outcome;
        Box::pin(async move { outcome })
    }
}

// ----- engine harness ----------------------------------------------------------

struct Run {
    events: mpsc::Receiver<EngineEvent>,
    slot: Arc<FileSlot>,
    cancel: CancellationToken,
    _commands: mpsc::Sender<protocol_api::EngineCommand>,
}

impl Run {
    /// Next final status (Connected, Failed or Disconnected).
    async fn status(&mut self) -> SessionStatus {
        loop {
            let event = tokio::time::timeout(Duration::from_secs(20), self.events.recv())
                .await
                .expect("engine event in time")
                .expect("engine alive");
            if let EngineEvent::Status(
                status @ (SessionStatus::Connected | SessionStatus::Failed(_) | SessionStatus::Disconnected),
            ) = event
            {
                return status;
            }
        }
    }

    async fn connected(&mut self) -> Arc<dyn RemoteFs> {
        let status = self.status().await;
        assert_eq!(status, SessionStatus::Connected);
        self.slot.get().expect("file system published")
    }

    async fn failure(&mut self) -> domain::SessionFailure {
        match self.status().await {
            SessionStatus::Failed(failure) => failure,
            other => panic!("expected a failure, got {other:?}"),
        }
    }
}

impl Drop for Run {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

fn request(server: &Server, security: FtpSecurity, password: &str) -> FtpConnectRequest {
    FtpConnectRequest {
        host: "127.0.0.1".into(),
        port: server.addr.port(),
        username: USER.into(),
        password: SecretString::from(password),
        security,
        connect_timeout: Duration::from_secs(5),
        start_dir: None,
    }
}

fn start(
    request: FtpConnectRequest,
    trust: Arc<dyn TrustVerifier>,
    roots: Option<Arc<dyn ServerCertVerifier>>,
) -> Run {
    start_engine(request, trust, roots, None)
}

fn start_engine(
    request: FtpConnectRequest,
    trust: Arc<dyn TrustVerifier>,
    roots: Option<Arc<dyn ServerCertVerifier>>,
    keepalive: Option<Duration>,
) -> Run {
    let slot = FileSlot::new();
    let mut engine = FtpEngine::new(request, trust, Arc::clone(&slot));
    if let Some(roots) = roots {
        engine = engine.with_server_verifier(roots);
    }
    if let Some(keepalive) = keepalive {
        engine = engine.with_keepalive(keepalive);
    }
    let (events_tx, events) = mpsc::channel(64);
    let (commands, commands_rx) = mpsc::channel(64);
    let cancel = CancellationToken::new();
    let ctx = EngineContext {
        session_id: SessionId::new(),
        events: events_tx,
        commands: commands_rx,
        cancel: cancel.clone(),
    };
    tokio::spawn(Box::new(engine).run(ctx));
    Run {
        events,
        slot,
        cancel,
        _commands: commands,
    }
}

fn plain_trust(server: &Server) -> Arc<Trust> {
    Trust::new(TrustOutcome::Rejected, server)
}

/// Bytes that a text-mode transfer would alter.
fn binary_payload(len: usize) -> Vec<u8> {
    let mut state = 0x2545_f491_u32;
    (0..len)
        .map(|i| {
            if i % 97 == 0 {
                return b'\r';
            }
            if i % 89 == 0 {
                return b'\n';
            }
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            state.to_le_bytes()[0]
        })
        .collect()
}

async fn round_trip(fs: &dyn RemoteFs, server: &Server) {
    let dir = tempfile::tempdir().expect("tempdir");
    let payload = binary_payload(300_000);
    let local = dir.path().join("upload.bin");
    std::fs::write(&local, &payload).expect("write");
    let cancel = CancellationToken::new();
    let mut last = None;
    let mut progress = |p: TransferProgress| last = Some(p);
    let remote = fs
        .upload(&local, "/", &cancel, &mut progress)
        .await
        .expect("upload");
    assert_eq!(remote, "/upload.bin");
    assert_eq!(last.map(|p| p.done), Some(payload.len() as u64));
    match server.get("/upload.bin") {
        Some(Node::File(data)) => assert!(data == payload, "uploaded bytes differ"),
        _ => panic!("file not uploaded"),
    }
    // Never overwritten.
    let mut noop = |_: TransferProgress| {};
    assert_eq!(
        fs.upload(&local, "/", &cancel, &mut noop).await,
        Err(FsError::AlreadyExists)
    );

    let downloads = tempfile::tempdir().expect("tempdir");
    let path = fs
        .download("/", "upload.bin", downloads.path(), &cancel, &mut noop)
        .await
        .expect("download");
    assert!(
        std::fs::read(&path).expect("read") == payload,
        "downloaded bytes differ"
    );
    // A second download picks a free name.
    let again = fs
        .download("/", "upload.bin", downloads.path(), &cancel, &mut noop)
        .await
        .expect("download");
    assert_ne!(again, path);
    assert!(server.received("TYPE I"), "binary mode");
}

// ----- tests ------------------------------------------------------------------

#[tokio::test]
async fn plain_ftp_lists_and_transfers_binary_files() {
    let server = fake_server::start(Config::default()).await;
    server.put("/docs", Node::Dir);
    server.put("/readme.txt", Node::File(b"hello".to_vec()));
    let mut run = start(
        request(&server, FtpSecurity::Plain, PASS),
        plain_trust(&server),
        None,
    );
    let fs = run.connected().await;

    assert_eq!(fs.home().await.expect("home"), "/");
    let listing = fs.list("/").await.expect("list");
    let names: Vec<_> = listing
        .entries
        .iter()
        .map(|e| (e.name.as_str(), e.is_dir))
        .collect();
    assert_eq!(names, [("docs", true), ("readme.txt", false)]);
    assert_eq!(listing.entries[1].size, 5);
    assert!(listing.entries[1].modified.is_some());
    assert!(server.received("MLSD"), "MLSD used when MLST is announced");
    assert!(server.received("EPSV"));
    assert!(!server.received("PASV"));
    assert!(!server.received("AUTH"));

    round_trip(fs.as_ref(), &server).await;
    // Browsing and transfers use two control connections.
    assert_eq!(server.connections(), 2);
}

#[tokio::test]
async fn list_is_parsed_and_hostile_names_are_dropped() {
    let hostile = [
        "-rw-r--r-- 1 owner group 1 Jan 02 03:04 ..",
        "-rw-r--r-- 1 owner group 1 Jan 02 03:04 a\\b",
        "-rw-r--r-- 1 owner group 1 Jan 02 03:04 c:d",
        "-rw-r--r-- 1 owner group 1 Jan 02 03:04 bad\u{1b}[2Jname",
        "this is not a listing line",
        "01-02-20  03:04PM                  42 dos-file.txt",
    ];
    let server = fake_server::start(Config {
        mlst: false,
        extra_lines: hostile.iter().map(|s| (*s).to_owned()).collect(),
        ..Config::default()
    })
    .await;
    server.put("/kept.txt", Node::File(vec![1, 2, 3]));
    let mut run = start(
        request(&server, FtpSecurity::Plain, PASS),
        plain_trust(&server),
        None,
    );
    let fs = run.connected().await;
    let listing = fs.list("/").await.expect("list");
    let names: Vec<_> = listing.entries.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(names, ["dos-file.txt", "kept.txt"]);
    assert!(server.received("LIST"));
    assert!(!server.received("MLSD"));
}

#[tokio::test]
async fn mlsd_hostile_names_are_dropped() {
    let hostile = [
        "type=file;size=1; ../evil",
        "type=file;size=1; a/b",
        "type=file;size=1; .",
        "type=file;size=1; line\u{7}bell",
        "type=pdir; ..",
        "type=file;size=1; fine.bin",
    ];
    let server = fake_server::start(Config {
        extra_lines: hostile.iter().map(|s| (*s).to_owned()).collect(),
        ..Config::default()
    })
    .await;
    let mut run = start(
        request(&server, FtpSecurity::Plain, PASS),
        plain_trust(&server),
        None,
    );
    let fs = run.connected().await;
    let listing = fs.list("/").await.expect("list");
    let names: Vec<_> = listing.entries.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(names, ["fine.bin"]);
}

#[tokio::test]
async fn oversized_listings_are_cut() {
    let many: Vec<String> = (0..MAX_DIR_ENTRIES + 50)
        .map(|i| format!("type=file;size=1; f{i:05}"))
        .collect();
    let server = fake_server::start(Config {
        extra_lines: many,
        ..Config::default()
    })
    .await;
    let mut run = start(
        request(&server, FtpSecurity::Plain, PASS),
        plain_trust(&server),
        None,
    );
    let fs = run.connected().await;
    let listing = fs.list("/").await.expect("list");
    assert!(listing.truncated);
    assert_eq!(listing.entries.len(), MAX_DIR_ENTRIES);
    // The connection is still in sync afterwards.
    assert_eq!(fs.home().await.expect("home"), "/");
    drop(run);

    let long = "x".repeat(250);
    let big: Vec<String> = (0..5_000)
        .map(|i| format!("type=file;size=1; {i:05}{long}"))
        .collect();
    let server = fake_server::start(Config {
        extra_lines: big,
        ..Config::default()
    })
    .await;
    let mut run = start(
        request(&server, FtpSecurity::Plain, PASS),
        plain_trust(&server),
        None,
    );
    let fs = run.connected().await;
    let listing = fs.list("/").await.expect("list");
    assert!(listing.truncated, "cut at 1 MiB");
    assert!(listing.entries.len() < 5_000);
    assert!(listing.entries.len() * 270 <= ftp_engine::MAX_LISTING_BYTES);
}

#[tokio::test]
async fn folders_are_created_renamed_and_removed() {
    let server = fake_server::start(Config::default()).await;
    server.put("/full", Node::Dir);
    server.put("/full/inside.txt", Node::File(vec![0]));
    server.put("/file.txt", Node::File(vec![0]));
    let mut run = start(
        request(&server, FtpSecurity::Plain, PASS),
        plain_trust(&server),
        None,
    );
    let fs = run.connected().await;

    assert_eq!(fs.create_dir("/", "new").await.expect("mkdir"), "/new");
    assert!(matches!(server.get("/new"), Some(Node::Dir)));
    assert_eq!(fs.create_dir("/", "new").await, Err(FsError::AlreadyExists));
    assert!(matches!(
        fs.create_dir("/", "a/b").await,
        Err(FsError::InvalidName(_))
    ));

    assert_eq!(
        fs.rename("/", "new", "renamed").await.expect("rename"),
        "/renamed"
    );
    assert!(server.get("/new").is_none());
    assert_eq!(
        fs.rename("/", "renamed", "file.txt").await,
        Err(FsError::AlreadyExists)
    );
    assert_eq!(fs.rename("/", "missing", "other").await, Err(FsError::NotFound));

    assert_eq!(fs.remove_empty_dir("/", "full").await, Err(FsError::NotEmpty));
    assert_eq!(fs.remove_file("/", "full").await, Err(FsError::WrongType));
    assert_eq!(
        fs.remove_empty_dir("/", "file.txt").await,
        Err(FsError::WrongType)
    );
    fs.remove_file("/", "file.txt").await.expect("dele");
    assert!(server.get("/file.txt").is_none());
    fs.remove_empty_dir("/", "renamed").await.expect("rmd");
    assert!(server.get("/renamed").is_none());
    assert!(server.get("/full/inside.txt").is_some());
}

#[tokio::test]
async fn pasv_is_used_when_epsv_is_refused_and_its_address_ignored() {
    let server = fake_server::start(Config {
        epsv: false,
        mlst: false,
        ..Config::default()
    })
    .await;
    server.put("/a.txt", Node::File(vec![7; 10]));
    let mut run = start(
        request(&server, FtpSecurity::Plain, PASS),
        plain_trust(&server),
        None,
    );
    let fs = run.connected().await;
    // The server announces 10.255.255.1: only the control address works.
    let listing = fs.list("/").await.expect("list");
    assert_eq!(listing.entries.len(), 1);
    assert!(server.received("EPSV"));
    assert!(server.received("PASV"));
    round_trip(fs.as_ref(), &server).await;
    // EPSV is probed once per control connection, never per data command.
    let epsv = server.log().iter().filter(|l| l.starts_with("EPSV")).count();
    assert_eq!(epsv, server.connections());
}

#[tokio::test]
async fn names_hidden_from_list_are_never_overwritten() {
    let server = fake_server::start(Config {
        mlst: false,
        hide_dot_files: true,
        ..Config::default()
    })
    .await;
    server.put("/.htaccess", Node::File(b"keep".to_vec()));
    server.put("/.git", Node::Dir);
    server.put("/a.txt", Node::File(vec![1]));
    let mut run = start(
        request(&server, FtpSecurity::Plain, PASS),
        plain_trust(&server),
        None,
    );
    let fs = run.connected().await;
    let names: Vec<_> = fs
        .list("/")
        .await
        .expect("list")
        .entries
        .into_iter()
        .map(|e| e.name)
        .collect();
    assert_eq!(names, ["a.txt"], "LIST hides dot-files");

    let dir = tempfile::tempdir().expect("tempdir");
    let local = dir.path().join(".htaccess");
    std::fs::write(&local, b"new").expect("write");
    let cancel = CancellationToken::new();
    let mut noop = |_: TransferProgress| {};
    assert_eq!(
        fs.upload(&local, "/", &cancel, &mut noop).await,
        Err(FsError::AlreadyExists)
    );
    assert_eq!(
        fs.rename("/", "a.txt", ".htaccess").await,
        Err(FsError::AlreadyExists)
    );
    assert_eq!(fs.rename("/", "a.txt", ".git").await, Err(FsError::AlreadyExists));
    assert_eq!(fs.create_dir("/", ".git").await, Err(FsError::AlreadyExists));
    assert!(matches!(server.get("/.htaccess"), Some(Node::File(data)) if data == b"keep"));
    assert!(!server.received("STOR") && !server.received("RNTO"));
    // A free hidden name is still usable.
    let fresh = dir.path().join(".env");
    std::fs::write(&fresh, b"x").expect("write");
    assert_eq!(
        fs.upload(&fresh, "/", &cancel, &mut noop).await.expect("upload"),
        "/.env"
    );
    drop(run);

    // Without SIZE (or MDTM) the server cannot prove a name free: refused.
    let server = fake_server::start(Config {
        mlst: false,
        size: false,
        ..Config::default()
    })
    .await;
    let mut run = start(
        request(&server, FtpSecurity::Plain, PASS),
        plain_trust(&server),
        None,
    );
    let fs = run.connected().await;
    assert!(matches!(
        fs.upload(&fresh, "/", &cancel, &mut noop).await,
        Err(FsError::Protocol(_))
    ));
    assert!(!server.received("STOR"));
}

#[tokio::test]
async fn data_channels_closed_without_close_notify_keep_the_session() {
    let ca = Authority::new("Test CA");
    let server = fake_server::start(Config {
        tls: Some(ca.server("test-server", true)),
        unclean_data_close: true,
        ..Config::default()
    })
    .await;
    server.put("/a.txt", Node::File(vec![1]));
    let mut run = start(
        request(&server, FtpSecurity::ExplicitTls, PASS),
        plain_trust(&server),
        Some(ca.verifier()),
    );
    let fs = run.connected().await;
    // The 226 reply on the control connection confirms the data.
    assert_eq!(fs.list("/").await.expect("list").entries.len(), 1);
    round_trip(fs.as_ref(), &server).await;
    assert_eq!(fs.home().await.expect("home"), "/");
}

#[tokio::test]
async fn a_dropped_transfer_leaves_no_used_connection_behind() {
    let server = fake_server::start(Config::default()).await;
    let payload = binary_payload(20_000_000);
    server.put("/big.bin", Node::File(payload.clone()));
    let mut run = start(
        request(&server, FtpSecurity::Plain, PASS),
        plain_trust(&server),
        None,
    );
    let fs = run.connected().await;
    let downloads = tempfile::tempdir().expect("tempdir");
    let cancel = CancellationToken::new();
    let (started, mut on_start) = mpsc::channel(1);
    let mut progress = |_: TransferProgress| {
        let _ = started.try_send(());
    };
    tokio::select! {
        _ = fs.download("/", "big.bin", downloads.path(), &cancel, &mut progress) => {
            panic!("the download should still be running");
        }
        _ = on_start.recv() => {}
    }
    // The next transfer opens a new connection instead of reusing the one
    // left mid-RETR (no NOOP sent to find out).
    let mut noop = |_: TransferProgress| {};
    let path = fs
        .download("/", "big.bin", downloads.path(), &cancel, &mut noop)
        .await
        .expect("download");
    assert!(std::fs::read(path).expect("read") == payload);
    assert_eq!(server.connections(), 3);
    assert!(!server.received("NOOP"));
}

#[tokio::test]
async fn trusted_certificate_needs_no_prompt() {
    let ca = Authority::new("Test CA");
    let server = fake_server::start(Config {
        tls: Some(ca.server("test-server", true)),
        ..Config::default()
    })
    .await;
    server.put("/a.txt", Node::File(vec![1]));
    let trust = Trust::new(TrustOutcome::Rejected, &server);
    let mut run = start(
        request(&server, FtpSecurity::ExplicitTls, PASS),
        Arc::clone(&trust) as Arc<dyn TrustVerifier>,
        Some(ca.verifier()),
    );
    let fs = run.connected().await;
    assert!(trust.asked().is_empty());
    assert_eq!(fs.list("/").await.expect("list").entries.len(), 1);
    let log = server.log();
    assert_eq!(log[0], "AUTH TLS");
    assert!(server.received("PROT P"));
    round_trip(fs.as_ref(), &server).await;
}

#[tokio::test]
async fn unknown_certificate_is_asked_before_the_login_and_pinned() {
    let unknown = Authority::new("Private CA");
    let other = Authority::new("Other CA");
    let server = fake_server::start(Config {
        // No resumption: every data handshake shows the certificate.
        tls: Some(unknown.server("ftp-test-server", false)),
        ..Config::default()
    })
    .await;
    server.put("/a.txt", Node::File(vec![1]));
    let trust = Trust::new(TrustOutcome::Trusted, &server);
    let mut run = start(
        request(&server, FtpSecurity::ExplicitTls, PASS),
        Arc::clone(&trust) as Arc<dyn TrustVerifier>,
        Some(other.verifier()),
    );
    let fs = run.connected().await;
    let asked = trust.asked();
    assert_eq!(asked.len(), 1);
    let (certificate, log_then) = &asked[0];
    assert_eq!(certificate.common_name, "ftp-test-server");
    assert_eq!(certificate.protocol, domain::Protocol::Ftp);
    assert_eq!(certificate.problem, TlsCertificateProblem::UnknownIssuer);
    assert!(!certificate.name_mismatch);
    assert!(certificate.fingerprint.starts_with("SHA256:"));
    assert!(
        certificate.issuer.contains("Private CA"),
        "{}",
        certificate.issuer
    );
    assert!(
        !log_then
            .iter()
            .any(|l| l.starts_with("USER") || l.starts_with("PASS")),
        "credentials were sent before the decision: {log_then:?}"
    );
    assert!(server.received("USER"));

    // Data connections and the transfer connection accept the pinned
    // certificate without asking again.
    assert_eq!(fs.list("/").await.expect("list").entries.len(), 1);
    round_trip(fs.as_ref(), &server).await;
    assert_eq!(trust.asked().len(), 1);
}

#[tokio::test]
async fn data_connections_only_accept_the_pinned_certificate() {
    let unknown = Authority::new("Private CA");
    let other = Authority::new("Other CA");
    let server = fake_server::start(Config {
        tls: Some(unknown.server("control", false)),
        data_tls: Some(unknown.server("data", false)),
        ..Config::default()
    })
    .await;
    let trust = Trust::new(TrustOutcome::Trusted, &server);
    let mut run = start(
        request(&server, FtpSecurity::ExplicitTls, PASS),
        Arc::clone(&trust) as Arc<dyn TrustVerifier>,
        Some(other.verifier()),
    );
    let fs = run.connected().await;
    assert!(
        fs.list("/").await.is_err(),
        "another certificate on the data connection"
    );
}

#[tokio::test]
async fn rejected_certificate_sends_no_credentials() {
    for (outcome, kind) in [
        (TrustOutcome::Rejected, FailureKind::Certificate),
        (TrustOutcome::Changed, FailureKind::HostKeyChanged),
    ] {
        let unknown = Authority::new("Private CA");
        let other = Authority::new("Other CA");
        let server = fake_server::start(Config {
            tls: Some(unknown.server("ftp-test-server", true)),
            ..Config::default()
        })
        .await;
        let trust = Trust::new(outcome, &server);
        let mut run = start(
            request(&server, FtpSecurity::ExplicitTls, PASS),
            Arc::clone(&trust) as Arc<dyn TrustVerifier>,
            Some(other.verifier()),
        );
        assert_eq!(run.failure().await.kind, kind);
        assert_eq!(trust.asked().len(), 1);
        tokio::time::sleep(Duration::from_millis(100)).await;
        let log = server.log();
        assert!(
            !log.iter().any(|l| l.starts_with("USER") || l.starts_with("PASS")),
            "{log:?}"
        );
    }
}

#[tokio::test]
async fn refused_auth_tls_never_falls_back_to_plain() {
    let server = fake_server::start(Config::default()).await;
    let mut run = start(
        request(&server, FtpSecurity::ExplicitTls, PASS),
        plain_trust(&server),
        Some(Authority::new("Any CA").verifier()),
    );
    let failure = run.failure().await;
    assert_eq!(failure.kind, FailureKind::Protocol);
    assert!(
        failure.message.contains("never falls back"),
        "{}",
        failure.message
    );
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(server.log(), ["AUTH TLS"]);
}

#[tokio::test]
async fn line_breaks_in_the_password_are_refused_before_connecting() {
    let server = fake_server::start(Config::default()).await;
    let mut run = start(
        request(&server, FtpSecurity::Plain, "secret\r\nDELE x"),
        plain_trust(&server),
        None,
    );
    let failure = run.failure().await;
    assert_eq!(failure.kind, FailureKind::Credentials);
    assert!(!failure.message.contains("secret"));
    assert_eq!(server.connections(), 0);
}

#[tokio::test]
async fn wrong_password_is_an_authentication_failure() {
    let server = fake_server::start(Config::default()).await;
    let mut run = start(
        request(&server, FtpSecurity::Plain, "wrong"),
        plain_trust(&server),
        None,
    );
    assert_eq!(run.failure().await.kind, FailureKind::Authentication);
}

#[tokio::test]
async fn cancelled_upload_drops_the_transfer_connection_and_the_partial_file() {
    let server = fake_server::start(Config::default()).await;
    let mut run = start(
        request(&server, FtpSecurity::Plain, PASS),
        plain_trust(&server),
        None,
    );
    let fs = run.connected().await;
    let dir = tempfile::tempdir().expect("tempdir");
    let local = dir.path().join("big.bin");
    std::fs::write(&local, binary_payload(100_000)).expect("write");
    let cancelled = CancellationToken::new();
    cancelled.cancel();
    let mut noop = |_: TransferProgress| {};
    assert_eq!(
        fs.upload(&local, "/", &cancelled, &mut noop).await,
        Err(FsError::Cancelled)
    );
    assert!(server.get("/big.bin").is_none(), "partial file removed");
    assert_eq!(server.connections(), 2);
    // The next transfer opens a new transfer connection.
    let cancel = CancellationToken::new();
    fs.upload(&local, "/", &cancel, &mut noop).await.expect("upload");
    assert_eq!(server.connections(), 3);
}

#[tokio::test]
async fn a_closed_control_connection_ends_the_session() {
    let server = fake_server::start(Config::default()).await;
    let mut run = start_engine(
        request(&server, FtpSecurity::Plain, PASS),
        plain_trust(&server),
        None,
        Some(Duration::from_millis(100)),
    );
    let _fs = run.connected().await;
    server.kill.cancel();
    assert_eq!(run.status().await, SessionStatus::Disconnected);
    assert!(run.slot.get().is_none());
}

#[tokio::test]
async fn start_folder_is_the_home() {
    let server = fake_server::start(Config::default()).await;
    server.put("/pub", Node::Dir);
    let mut req = request(&server, FtpSecurity::Plain, PASS);
    req.start_dir = Some("/pub".into());
    let mut run = start(req, plain_trust(&server), None);
    let fs = run.connected().await;
    assert_eq!(fs.home().await.expect("home"), "/pub");
    drop(run);

    let mut req = request(&server, FtpSecurity::Plain, PASS);
    req.start_dir = Some("/missing".into());
    let mut run = start(req, plain_trust(&server), None);
    let fs = run.connected().await;
    assert_eq!(
        fs.home().await.expect("home"),
        "/",
        "falls back to the login folder"
    );
}
