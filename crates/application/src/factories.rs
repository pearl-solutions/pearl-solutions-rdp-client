//! Engine factories: build SSH/RDP engines for a session, resolving
//! secrets at creation time.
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
use domain::{FailureKind, ProfileId, RdpOptions, SecretString, SessionFailure, SshAuthMethod, SshOptions};
use protocol_api::{
    BoxFuture, EngineFactory, RenderSignal, SessionEngine, SharedFrame, SharedTerminal, TrustVerifier,
};
use rdp_engine::{RdpChannelOptions, RdpConnectRequest, RdpEngine};
use ssh_engine::{SshAuth, SshChannels, SshConnectRequest, SshEngine};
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
    pub terminal: SharedTerminal,
    pub signal: Arc<RenderSignal>,
    pub verifier: Arc<dyn TrustVerifier>,
    pub channels: Arc<SshChannels>,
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
        let terminal = Arc::clone(&self.terminal);
        let signal = Arc::clone(&self.signal);
        let verifier = Arc::clone(&self.verifier);
        let channels = Arc::clone(&self.channels);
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
            let engine = SshEngine::new(request, terminal, signal, verifier, channels);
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
            };
            let engine = RdpEngine::new(request, frame, signal, verifier, runtime);
            Ok(Box::new(engine) as Box<dyn SessionEngine>)
        })
    }
}
