//! Engine factories: build SSH/RDP/FTP/local terminal engines for a
//! session, resolving secrets at creation time.
//!
//! Secrets typed by the user for a session (not saved in the keychain) are
//! kept in memory, zeroized on drop, for the lifetime of the session so an
//! explicit reconnect does not ask again. `Services::reconnect_with`
//! replaces them when the server refused them. Saved secrets are read from
//! the credential store each time an engine is created; typed ones win.

use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use credentials::{CredentialKey, CredentialStore};
use domain::{
    FailureKind, FtpOptions, ProfileId, RdpOptions, SecretString, SessionFailure, SshAuthMethod, SshOptions,
};
use ftp_engine::{FtpConnectRequest, FtpEngine};
use local_engine::{LocalEngine, LocalLaunch};
use protocol_api::{
    BoxFuture, EngineFactory, FileSlot, RenderSignal, SessionEngine, SharedFrame, SharedTerminal,
    TrustVerifier,
};
use rdp_engine::{RdpChannelOptions, RdpConnectRequest, RdpEngine, RdpGatewayRequest};
use ssh_engine::{AgentConnector, SshAuth, SshChannels, SshConnectRequest, SshEngine};
use tokio::runtime::Handle;

/// Secrets typed by the user for one session.
#[derive(Default)]
pub(crate) struct TypedSecrets {
    pub username: Option<String>,
    pub secret: Option<SecretString>,
}

async fn saved_secret(
    store: &Arc<dyn CredentialStore>,
    key: CredentialKey,
) -> Result<Option<SecretString>, SessionFailure> {
    let store = Arc::clone(store);
    tokio::task::spawn_blocking(move || store.get(key))
        .await
        .map_err(|_| SessionFailure::new(FailureKind::Internal, "credential task failed"))?
        .map_err(|err| SessionFailure::new(FailureKind::Credentials, err.to_string()))
}

/// The saved password of a profile's RD Gateway (ADR 0024). Its failures
/// are [`FailureKind::GatewayCredentials`]: the session's credential prompt
/// cannot fix them.
async fn gateway_password(
    store: &Arc<dyn CredentialStore>,
    profile: ProfileId,
) -> Result<SecretString, SessionFailure> {
    saved_secret(store, CredentialKey::gateway_password(profile))
        .await
        .map_err(|failure| SessionFailure::new(FailureKind::GatewayCredentials, failure.message))?
        .ok_or_else(|| {
            SessionFailure::new(
                FailureKind::GatewayCredentials,
                "no gateway password is saved: enter it in the gateway settings of the connection",
            )
        })
}

/// What an SSH session shows: a terminal, or a file explorer (ADR 0021).
pub(crate) enum SshSurface {
    /// PTY shell.
    Terminal {
        terminal: SharedTerminal,
        signal: Arc<RenderSignal>,
        channels: Arc<SshChannels>,
    },
    /// SFTP only, no shell.
    Files { slot: Arc<FileSlot> },
}

impl SshSurface {
    fn engine(&self, request: SshConnectRequest, verifier: Arc<dyn TrustVerifier>) -> SshEngine {
        match self {
            SshSurface::Terminal {
                terminal,
                signal,
                channels,
            } => SshEngine::new(
                request,
                Arc::clone(terminal),
                Arc::clone(signal),
                verifier,
                Arc::clone(channels),
            ),
            SshSurface::Files { slot } => SshEngine::files(request, verifier, Arc::clone(slot)),
        }
    }
}

/// SSH engine factory.
pub(crate) struct SshFactory {
    pub profile_id: ProfileId,
    pub host: String,
    pub port: u16,
    pub username: String,
    pub options: SshOptions,
    pub use_saved_secret: bool,
    pub typed: Arc<Mutex<TypedSecrets>>,
    pub credentials: Arc<dyn CredentialStore>,
    pub surface: Arc<SshSurface>,
    pub verifier: Arc<dyn TrustVerifier>,
    /// Agent used by agent profiles (the session's agent outside tests).
    pub agent: Arc<dyn AgentConnector>,
}

impl EngineFactory for SshFactory {
    fn create(&self) -> BoxFuture<'static, Result<Box<dyn SessionEngine>, SessionFailure>> {
        let (typed_user, typed_secret) = {
            let typed = self.typed.lock().unwrap_or_else(PoisonError::into_inner);
            (typed.username.clone(), typed.secret.clone())
        };
        let username = typed_user.unwrap_or_else(|| self.username.clone());
        let options = self.options.clone();
        let use_saved = self.use_saved_secret;
        let credentials = Arc::clone(&self.credentials);
        let profile_id = self.profile_id;
        let host = self.host.clone();
        let port = self.port;
        let surface = Arc::clone(&self.surface);
        let verifier = Arc::clone(&self.verifier);
        let agent = Arc::clone(&self.agent);
        Box::pin(async move {
            let auth = match &options.auth {
                SshAuthMethod::Password => {
                    let password = match typed_secret {
                        Some(secret) => Some(secret),
                        None if use_saved => {
                            saved_secret(&credentials, CredentialKey::password(profile_id)).await?
                        }
                        None => None,
                    };
                    let password = password.ok_or_else(|| {
                        SessionFailure::new(FailureKind::Credentials, "a password is required")
                    })?;
                    SshAuth::Password(password)
                }
                SshAuthMethod::PublicKey { key_path } => {
                    let passphrase = match typed_secret {
                        Some(secret) => Some(secret),
                        None if use_saved => {
                            saved_secret(&credentials, CredentialKey::key_passphrase(profile_id)).await?
                        }
                        None => None,
                    };
                    SshAuth::PrivateKey {
                        path: key_path.clone(),
                        passphrase,
                    }
                }
                // The agent signs: no secret is read, typed or stored.
                SshAuthMethod::Agent => SshAuth::Agent,
            };
            let keepalive = (options.keepalive_interval_secs > 0)
                .then(|| Duration::from_secs(u64::from(options.keepalive_interval_secs)));
            let request = SshConnectRequest {
                host,
                port,
                username,
                auth,
                connect_timeout: Duration::from_secs(u64::from(options.connect_timeout_secs)),
                keepalive_interval: keepalive,
                term: options.term.clone(),
            };
            let engine = surface.engine(request, verifier).with_agent_connector(agent);
            Ok(Box::new(engine) as Box<dyn SessionEngine>)
        })
    }
}

/// RDP engine factory.
pub(crate) struct RdpFactory {
    pub profile_id: ProfileId,
    pub host: String,
    pub port: u16,
    pub username: String,
    pub options: RdpOptions,
    pub use_saved_secret: bool,
    pub typed: Arc<Mutex<TypedSecrets>>,
    pub credentials: Arc<dyn CredentialStore>,
    pub frame: SharedFrame,
    pub signal: Arc<RenderSignal>,
    pub verifier: Arc<dyn TrustVerifier>,
    pub runtime: Handle,
    pub config_dir: PathBuf,
}

impl EngineFactory for RdpFactory {
    fn create(&self) -> BoxFuture<'static, Result<Box<dyn SessionEngine>, SessionFailure>> {
        let (typed_user, typed_secret) = {
            let typed = self.typed.lock().unwrap_or_else(PoisonError::into_inner);
            (typed.username.clone(), typed.secret.clone())
        };
        let username = typed_user.unwrap_or_else(|| self.username.clone());
        let options = self.options.clone();
        let use_saved = self.use_saved_secret;
        let credentials = Arc::clone(&self.credentials);
        let profile_id = self.profile_id;
        let host = self.host.clone();
        let port = self.port;
        let frame = Arc::clone(&self.frame);
        let signal = Arc::clone(&self.signal);
        let verifier = Arc::clone(&self.verifier);
        let runtime = self.runtime.clone();
        let config_dir = self.config_dir.clone();
        Box::pin(async move {
            if !rdp_engine::is_supported() {
                return Err(SessionFailure::new(
                    FailureKind::Unsupported,
                    "this build does not include the RDP engine",
                ));
            }
            let password = match typed_secret {
                Some(secret) => Some(secret),
                None if use_saved => saved_secret(&credentials, CredentialKey::password(profile_id)).await?,
                None => None,
            };
            let password = password
                .ok_or_else(|| SessionFailure::new(FailureKind::Credentials, "a password is required"))?;
            if username.trim().is_empty() {
                return Err(SessionFailure::new(
                    FailureKind::Credentials,
                    "a user name is required",
                ));
            }
            let gateway = match &options.gateway {
                Some(gateway) => Some(RdpGatewayRequest {
                    host: gateway.host.clone(),
                    port: gateway.port,
                    own_credentials: if gateway.use_session_credentials {
                        None
                    } else {
                        Some((
                            gateway.username.clone(),
                            gateway_password(&credentials, profile_id).await?,
                        ))
                    },
                }),
                None => None,
            };
            let request = RdpConnectRequest {
                host,
                port,
                username,
                password,
                domain: options.domain.clone().unwrap_or_default(),
                width: options.width,
                height: options.height,
                security: options.security,
                connect_timeout: Duration::from_secs(u64::from(options.connect_timeout_secs)),
                config_dir,
                // Optional channels exactly as stored in the profile
                // (ADR 0012, defaults of new profiles in ADR 0017).
                channels: RdpChannelOptions::from(&options),
                gateway,
            };
            let engine = RdpEngine::new(request, frame, signal, verifier, runtime);
            Ok(Box::new(engine) as Box<dyn SessionEngine>)
        })
    }
}

/// FTP engine factory (files sessions only, ADR 0022).
pub(crate) struct FtpFactory {
    pub profile_id: ProfileId,
    pub host: String,
    pub port: u16,
    pub username: String,
    pub options: FtpOptions,
    pub use_saved_secret: bool,
    pub typed: Arc<Mutex<TypedSecrets>>,
    pub credentials: Arc<dyn CredentialStore>,
    pub slot: Arc<FileSlot>,
    pub verifier: Arc<dyn TrustVerifier>,
}

impl EngineFactory for FtpFactory {
    fn create(&self) -> BoxFuture<'static, Result<Box<dyn SessionEngine>, SessionFailure>> {
        let (typed_user, typed_secret) = {
            let typed = self.typed.lock().unwrap_or_else(PoisonError::into_inner);
            (typed.username.clone(), typed.secret.clone())
        };
        let username = typed_user.unwrap_or_else(|| self.username.clone());
        let options = self.options.clone();
        let use_saved = self.use_saved_secret;
        let credentials = Arc::clone(&self.credentials);
        let profile_id = self.profile_id;
        let host = self.host.clone();
        let port = self.port;
        let slot = Arc::clone(&self.slot);
        let verifier = Arc::clone(&self.verifier);
        Box::pin(async move {
            let password = match typed_secret {
                Some(secret) => Some(secret),
                None if use_saved => saved_secret(&credentials, CredentialKey::password(profile_id)).await?,
                None => None,
            };
            let password = password
                .ok_or_else(|| SessionFailure::new(FailureKind::Credentials, "a password is required"))?;
            // A secret saved for another protocol may contain a line break.
            if FtpOptions::validate_password(password.expose()).is_err() {
                return Err(SessionFailure::new(
                    FailureKind::Credentials,
                    "the saved password contains a line break, which FTP cannot send",
                ));
            }
            let request = FtpConnectRequest {
                host,
                port,
                username,
                password,
                security: options.security,
                connect_timeout: Duration::from_secs(u64::from(options.connect_timeout_secs)),
                start_dir: options.start_dir.clone(),
            };
            Ok(Box::new(FtpEngine::new(request, verifier, slot)) as Box<dyn SessionEngine>)
        })
    }
}

/// Local terminal factory (ADR 0025): no secret, no network. Each engine
/// (the first one and each explicit reconnection) starts the program again.
pub(crate) struct LocalFactory {
    pub launch: LocalLaunch,
    pub terminal: SharedTerminal,
    pub signal: Arc<RenderSignal>,
}

impl EngineFactory for LocalFactory {
    fn create(&self) -> BoxFuture<'static, Result<Box<dyn SessionEngine>, SessionFailure>> {
        let engine = LocalEngine::new(
            self.launch.clone(),
            Arc::clone(&self.terminal),
            Arc::clone(&self.signal),
        );
        Box::pin(async move { Ok(Box::new(engine) as Box<dyn SessionEngine>) })
    }
}
