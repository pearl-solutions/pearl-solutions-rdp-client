//! End-to-end tests against a local FreeRDP shadow server.
//!
//! They are skipped unless `RM_RDP_TEST_PORT`, `RM_RDP_TEST_USER` and
//! `RM_RDP_TEST_PASSWORD` point at a test server on 127.0.0.1. Run them
//! with `scripts/rdp-shadow-test.sh`, which starts a throw-away FreeRDP
//! shadow server. Never point them at a real host.

#![cfg(feature = "freerdp")]

mod soak;

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use domain::{FailureKind, RdpSecurityMode, SecretString, SessionId, SessionStatus};
use protocol_api::{
    BoxFuture, ClipboardText, EngineCommand, EngineContext, EngineEvent, FileNotice, FrameBuffer,
    RdpCertificate, RdpInput, RenderSignal, SessionEngine, SshHostKey, TlsCertificate, TrustOutcome,
    TrustVerifier,
};
use rdp_engine::{RdpChannelOptions, RdpConnectRequest, RdpEngine};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

const WAIT: Duration = Duration::from_secs(30);

struct Env {
    port: u16,
    user: String,
    password: String,
}

fn env() -> Option<Env> {
    let read = || -> Option<Env> {
        Some(Env {
            port: std::env::var("RM_RDP_TEST_PORT").ok()?.parse().ok()?,
            user: std::env::var("RM_RDP_TEST_USER").ok()?,
            password: std::env::var("RM_RDP_TEST_PASSWORD").ok()?,
        })
    };
    let env = read();
    // In CI the script sets RM_RDP_TEST_REQUIRED so a misconfiguration
    // fails instead of silently skipping.
    assert!(
        env.is_some() || std::env::var_os("RM_RDP_TEST_REQUIRED").is_none(),
        "RM_RDP_TEST_REQUIRED is set but RM_RDP_TEST_* variables are missing"
    );
    env
}

struct Verifier {
    accept: bool,
    seen: Mutex<Vec<RdpCertificate>>,
}

impl TrustVerifier for Verifier {
    fn verify_ssh_host_key(&self, _: SessionId, _: SshHostKey) -> BoxFuture<'static, TrustOutcome> {
        Box::pin(async { TrustOutcome::Rejected })
    }

    fn verify_rdp_certificate(&self, _: SessionId, cert: RdpCertificate) -> BoxFuture<'static, TrustOutcome> {
        self.seen.lock().expect("lock").push(cert);
        let outcome = if self.accept {
            TrustOutcome::Trusted
        } else {
            TrustOutcome::Rejected
        };
        Box::pin(async move { outcome })
    }

    fn verify_tls_certificate(&self, _: SessionId, _: TlsCertificate) -> BoxFuture<'static, TrustOutcome> {
        Box::pin(async { TrustOutcome::Rejected })
    }
}

struct Running {
    events: mpsc::Receiver<EngineEvent>,
    commands: mpsc::Sender<EngineCommand>,
    cancel: CancellationToken,
    frame: Arc<Mutex<FrameBuffer>>,
    signal: Arc<RenderSignal>,
    task: tokio::task::JoinHandle<()>,
    _dir: tempfile::TempDir,
}

fn start(env: &Env, password: &str, verifier: Arc<Verifier>) -> Running {
    start_with(env, password, verifier, RdpChannelOptions::default())
}

fn start_with(env: &Env, password: &str, verifier: Arc<Verifier>, channels: RdpChannelOptions) -> Running {
    let dir = tempfile::tempdir().expect("tempdir");
    let frame = Arc::new(Mutex::new(FrameBuffer::default()));
    let signal = Arc::new(RenderSignal::default());
    let engine = RdpEngine::new(
        RdpConnectRequest {
            host: "127.0.0.1".into(),
            port: env.port,
            username: env.user.clone(),
            password: SecretString::from(password),
            domain: String::new(),
            width: 800,
            height: 600,
            security: RdpSecurityMode::Negotiate,
            connect_timeout: Duration::from_secs(10),
            config_dir: PathBuf::from(dir.path()),
            channels,
            gateway: None,
        },
        Arc::clone(&frame),
        Arc::clone(&signal),
        verifier,
        tokio::runtime::Handle::current(),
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
    Running {
        events: event_rx,
        commands: cmd_tx,
        cancel,
        frame,
        signal,
        task: tokio::spawn(Box::new(engine).run(ctx)),
        _dir: dir,
    }
}

impl Running {
    async fn until_status(&mut self, pred: impl Fn(&SessionStatus) -> bool) -> SessionStatus {
        tokio::time::timeout(WAIT, async {
            loop {
                match self.events.recv().await {
                    Some(EngineEvent::Status(status)) if pred(&status) => return status,
                    Some(_) => {}
                    None => panic!("engine ended"),
                }
            }
        })
        .await
        .expect("status in time")
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn connects_renders_and_stops() {
    let Some(env) = env() else {
        eprintln!("skipped: RM_RDP_TEST_* not set");
        return;
    };
    let verifier = Arc::new(Verifier {
        accept: true,
        seen: Mutex::new(Vec::new()),
    });
    let mut run = start(&env, &env.password, Arc::clone(&verifier));
    run.until_status(|s| *s == SessionStatus::Connected).await;
    // The self-signed test certificate was submitted to the verifier.
    assert!(!verifier.seen.lock().expect("lock").is_empty());

    // Wait for pixels. The consumer clears the signal before reading the
    // frame, then waits for the next notification.
    tokio::time::timeout(WAIT, async {
        loop {
            run.signal.clear();
            {
                let frame = run.frame.lock().expect("lock");
                if frame.width() > 0 && frame.generation() > 2 {
                    return;
                }
            }
            match run.events.recv().await {
                Some(_) => {}
                None => panic!("engine ended"),
            }
        }
    })
    .await
    .expect("frames");
    {
        let frame = run.frame.lock().expect("lock");
        eprintln!("frame {}x{}", frame.width(), frame.height());
        assert_eq!(frame.data().len(), (frame.width() * frame.height() * 4) as usize);
    }

    for input in [
        RdpInput::MouseMove { x: 10, y: 10 },
        RdpInput::Key {
            scancode: 0x1E,
            extended: false,
            down: true,
        },
        RdpInput::Key {
            scancode: 0x1E,
            extended: false,
            down: false,
        },
        RdpInput::ReleaseAll,
    ] {
        run.commands.send(EngineCommand::Rdp(input)).await.expect("send");
    }
    tokio::time::sleep(Duration::from_millis(300)).await;

    run.cancel.cancel();
    tokio::time::timeout(WAIT, run.task)
        .await
        .expect("stops")
        .expect("no panic");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn connects_with_every_optional_channel() {
    let Some(env) = env() else {
        eprintln!("skipped: RM_RDP_TEST_* not set");
        return;
    };
    let verifier = Arc::new(Verifier {
        accept: true,
        seen: Mutex::new(Vec::new()),
    });
    let channels = RdpChannelOptions {
        graphics_pipeline: true,
        audio: true,
        clipboard: true,
        clipboard_files: true,
    };
    let mut run = start_with(&env, &env.password, verifier, channels);
    run.until_status(|s| *s == SessionStatus::Connected).await;
    // Pixels arrive whether the server uses the graphics pipeline or not.
    tokio::time::timeout(WAIT, async {
        loop {
            run.signal.clear();
            {
                let frame = run.frame.lock().expect("lock");
                if frame.width() > 0 && frame.generation() > 2 {
                    return;
                }
            }
            match run.events.recv().await {
                Some(_) => {}
                None => panic!("engine ended"),
            }
        }
    })
    .await
    .expect("frames");
    let text = ClipboardText::new("pearl-solutions-remote-client e2e").expect("text");
    run.commands
        .send(EngineCommand::Rdp(RdpInput::LocalClipboard(text)))
        .await
        .expect("send");
    // Files are expanded off the engine thread and announced on the
    // clipboard channel (the shadow server never pastes them).
    let dir = tempfile::tempdir().expect("tempdir");
    let file = dir.path().join("tool.exe");
    std::fs::write(&file, b"MZ").expect("write");
    run.commands
        .send(EngineCommand::Rdp(RdpInput::LocalFiles(vec![file])))
        .await
        .expect("send");
    tokio::time::timeout(WAIT, async {
        loop {
            match run.events.recv().await {
                Some(EngineEvent::FileNotice(FileNotice::Offered { files: 1, bytes: 2 })) => return,
                Some(EngineEvent::FileNotice(other)) => panic!("unexpected notice: {other:?}"),
                Some(_) => {}
                None => panic!("engine ended"),
            }
        }
    })
    .await
    .expect("files offered");
    // Saving with nothing on the server's clipboard fails cleanly.
    run.commands
        .send(EngineCommand::Rdp(RdpInput::SaveRemoteFiles(
            dir.path().join("out"),
        )))
        .await
        .expect("send");
    tokio::time::timeout(WAIT, async {
        loop {
            match run.events.recv().await {
                Some(EngineEvent::FileNotice(FileNotice::SaveFailed { saved, .. })) => {
                    assert!(saved.is_empty());
                    return;
                }
                Some(_) => {}
                None => panic!("engine ended"),
            }
        }
    })
    .await
    .expect("save refused");
    tokio::time::sleep(Duration::from_millis(300)).await;
    run.cancel.cancel();
    tokio::time::timeout(WAIT, run.task)
        .await
        .expect("stops")
        .expect("no panic");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rejected_certificate_fails_with_certificate_error() {
    let Some(env) = env() else {
        eprintln!("skipped: RM_RDP_TEST_* not set");
        return;
    };
    let verifier = Arc::new(Verifier {
        accept: false,
        seen: Mutex::new(Vec::new()),
    });
    let mut run = start(&env, &env.password, verifier);
    let status = run.until_status(|s| matches!(s, SessionStatus::Failed(_))).await;
    assert!(
        matches!(&status, SessionStatus::Failed(f) if f.kind == FailureKind::Certificate),
        "{status:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn wrong_password_fails_authentication() {
    let Some(env) = env() else {
        eprintln!("skipped: RM_RDP_TEST_* not set");
        return;
    };
    let verifier = Arc::new(Verifier {
        accept: true,
        seen: Mutex::new(Vec::new()),
    });
    let mut run = start(&env, "definitely-wrong", verifier);
    let status = run.until_status(|s| matches!(s, SessionStatus::Failed(_))).await;
    assert!(
        matches!(&status, SessionStatus::Failed(f) if f.kind == FailureKind::Authentication),
        "{status:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancel_during_connect_releases_resources() {
    let Some(env) = env() else {
        eprintln!("skipped: RM_RDP_TEST_* not set");
        return;
    };
    // A verifier that never answers keeps the connection inside the
    // certificate callback; cancellation must still stop the engine.
    struct Hanging;
    impl TrustVerifier for Hanging {
        fn verify_ssh_host_key(&self, _: SessionId, _: SshHostKey) -> BoxFuture<'static, TrustOutcome> {
            Box::pin(std::future::pending())
        }
        fn verify_rdp_certificate(
            &self,
            _: SessionId,
            _: RdpCertificate,
        ) -> BoxFuture<'static, TrustOutcome> {
            Box::pin(std::future::pending())
        }
        fn verify_tls_certificate(
            &self,
            _: SessionId,
            _: TlsCertificate,
        ) -> BoxFuture<'static, TrustOutcome> {
            Box::pin(std::future::pending())
        }
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let engine = RdpEngine::new(
        RdpConnectRequest {
            host: "127.0.0.1".into(),
            port: env.port,
            username: env.user.clone(),
            password: SecretString::from(env.password.as_str()),
            domain: String::new(),
            width: 800,
            height: 600,
            security: RdpSecurityMode::Negotiate,
            connect_timeout: Duration::from_secs(10),
            config_dir: PathBuf::from(dir.path()),
            channels: RdpChannelOptions::default(),
            gateway: None,
        },
        Arc::new(Mutex::new(FrameBuffer::default())),
        Arc::new(RenderSignal::default()),
        Arc::new(Hanging),
        tokio::runtime::Handle::current(),
    );
    let (event_tx, _event_rx) = mpsc::channel(64);
    let (_cmd_tx, cmd_rx) = mpsc::channel(64);
    let cancel = CancellationToken::new();
    let task = tokio::spawn(Box::new(engine).run(EngineContext {
        session_id: SessionId::new(),
        events: event_tx,
        commands: cmd_rx,
        cancel: cancel.clone(),
    }));
    tokio::time::sleep(Duration::from_millis(1500)).await;
    cancel.cancel();
    tokio::time::timeout(WAIT, task)
        .await
        .expect("stops")
        .expect("no panic");
}
