//! The FTP session engine: one files session (ADR 0021, ADR 0022).

use std::sync::Arc;
use std::time::Duration;

use domain::{FailureKind, FtpSecurity, SessionFailure, SessionStatus};
use protocol_api::{BoxFuture, EngineContext, FileSlot, SessionEngine, TrustVerifier};
use suppaftp::tokio_rustls::rustls::client::danger::ServerCertVerifier;
use tokio_util::sync::CancellationToken;
use tracing::{debug, info};

use crate::FtpConnectRequest;
use crate::client::{FtpFs, Params, TrustCtx, check_credentials, connect_any, handshake, resolve};
use crate::tls::{TlsSession, platform_verifier};

/// Interval of `NOOP` on the idle browsing connection: detects a closed
/// control connection.
pub const KEEPALIVE_INTERVAL: Duration = Duration::from_secs(30);

/// The FTP engine for one connection attempt (never reconnects by itself).
pub struct FtpEngine {
    request: FtpConnectRequest,
    verifier: Arc<dyn TrustVerifier>,
    slot: Arc<FileSlot>,
    server_verifier: Option<Arc<dyn ServerCertVerifier>>,
    keepalive: Duration,
}

impl FtpEngine {
    /// Creates the engine. Once logged in it publishes the file system in
    /// `slot` and reports `Connected`; it reports `Disconnected` when the
    /// control connection is lost and clears the slot whenever it stops.
    pub fn new(request: FtpConnectRequest, verifier: Arc<dyn TrustVerifier>, slot: Arc<FileSlot>) -> Self {
        Self {
            request,
            verifier,
            slot,
            server_verifier: None,
            keepalive: KEEPALIVE_INTERVAL,
        }
    }

    /// Replaces the operating system's certificate verifier (tests use a
    /// verifier with their own test authority). Refused certificates still
    /// go through the trust service.
    #[must_use]
    pub fn with_server_verifier(mut self, verifier: Arc<dyn ServerCertVerifier>) -> Self {
        self.server_verifier = Some(verifier);
        self
    }

    /// Changes the keepalive interval (tests).
    #[must_use]
    pub fn with_keepalive(mut self, interval: Duration) -> Self {
        self.keepalive = interval;
        self
    }
}

impl SessionEngine for FtpEngine {
    fn run(self: Box<Self>, mut ctx: EngineContext) -> BoxFuture<'static, ()> {
        Box::pin(async move {
            let slot = Arc::clone(&self.slot);
            let cancel = ctx.cancel.clone();
            tokio::select! {
                () = cancel.cancelled() => debug!(session = %ctx.session_id, "ftp engine cancelled"),
                () = run_session(*self, &mut ctx) => {}
            }
            slot.clear();
        })
    }
}

fn failed(failure: SessionFailure) -> SessionStatus {
    SessionStatus::Failed(failure)
}

async fn run_session(engine: FtpEngine, ctx: &mut EngineContext) {
    let FtpEngine {
        request,
        verifier,
        slot,
        server_verifier,
        keepalive,
    } = engine;
    if let Err(failure) = check_credentials(&request.username, request.password.expose()) {
        ctx.status(failed(failure)).await;
        return;
    }
    let timeout = request.connect_timeout;

    if !ctx.status(SessionStatus::Resolving).await {
        return;
    }
    let addrs = match resolve(&request.host, request.port, timeout).await {
        Ok(addrs) => addrs,
        Err(failure) => {
            ctx.status(failed(failure)).await;
            return;
        }
    };
    if !ctx.status(SessionStatus::Connecting).await {
        return;
    }
    let tcp = match connect_any(&addrs, timeout).await {
        Ok(tcp) => tcp,
        Err(failure) => {
            ctx.status(failed(failure)).await;
            return;
        }
    };
    let Ok(peer) = tcp.peer_addr() else {
        ctx.status(failed(SessionFailure::new(FailureKind::Network, "")))
            .await;
        return;
    };
    if !ctx.status(SessionStatus::Authenticating).await {
        return;
    }

    let tls = match request.security {
        FtpSecurity::Plain => None,
        FtpSecurity::ExplicitTls => {
            let inner = match server_verifier {
                Some(inner) => Ok(inner),
                // Reads certificate files on some platforms.
                None => tokio::task::spawn_blocking(platform_verifier)
                    .await
                    .unwrap_or_else(|_| Err(suppaftp::tokio_rustls::rustls::Error::General(String::new()))),
            };
            match inner.and_then(TlsSession::new) {
                Ok(tls) => Some(tls),
                Err(_) => {
                    ctx.status(failed(SessionFailure::new(
                        FailureKind::Internal,
                        "the system certificate verifier is not available",
                    )))
                    .await;
                    return;
                }
            }
        }
    };
    let params = Arc::new(Params {
        host: request.host,
        port: request.port,
        username: request.username,
        password: request.password,
        timeout,
        tls,
        start_dir: request.start_dir,
    });
    let trust = TrustCtx {
        verifier: verifier.as_ref(),
        session: ctx.session_id,
    };
    let conn = match handshake(&params, tcp, Some(trust)).await {
        Ok(conn) => conn,
        Err(failure) => {
            ctx.status(failed(failure)).await;
            return;
        }
    };

    let closed = CancellationToken::new();
    let fs = Arc::new(FtpFs::new(params, peer, conn, closed.clone()));
    slot.set(Arc::clone(&fs) as Arc<dyn protocol_api::RemoteFs>);
    if !ctx.status(SessionStatus::Connected).await {
        slot.clear();
        return;
    }
    info!(session = %ctx.session_id, "ftp files session connected");

    // No engine command applies to files sessions: they are drained so
    // that senders never wait.
    let mut ticks = tokio::time::interval_at(tokio::time::Instant::now() + keepalive, keepalive);
    ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut commands_open = true;
    loop {
        tokio::select! {
            () = closed.cancelled() => break,
            _ = ticks.tick() => fs.keepalive().await,
            command = ctx.commands.recv(), if commands_open => {
                if command.is_none() {
                    commands_open = false;
                }
            }
        }
    }
    slot.clear();
    debug!(session = %ctx.session_id, "ftp files session ended by the remote side");
    ctx.status(SessionStatus::Disconnected).await;
}
