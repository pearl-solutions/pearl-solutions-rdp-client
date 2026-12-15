//! SSH agent authentication (ADR 0020).
//!
//! The local agent signs the authentication challenge; no key passes
//! through the application. One agent connection is opened per
//! authentication and dropped right after it. The agent is never forwarded
//! to the server.
//!
//! Everything the agent returns (key comments, key blobs) and the socket or
//! pipe path are agent or user data: they never go into logs or failure
//! messages.

use std::time::Duration;

use domain::{FailureKind, SessionFailure, SessionStatus};
use protocol_api::BoxFuture;
use russh::AgentAuthError;
use russh::keys::agent::AgentIdentity;
use russh::keys::agent::client::{AgentClient, AgentStream};
use tokio::io::{AsyncRead, AsyncWrite};
use tracing::debug;

use crate::{ClientHandle, failure, map_russh_error};

/// Most identities offered to the server. Every refused key counts against
/// the server's `MaxAuthTries` (OpenSSH default 6).
pub const MAX_AGENT_IDENTITIES: usize = 5;

/// Minimum time given to agent authentication (listing, the server's
/// answers and signing), so a confirmation prompt (`ssh-add -c`, a FIDO
/// touch, a GUI agent) has time to be answered.
pub const AGENT_MIN_BUDGET: Duration = Duration::from_secs(60);

/// A byte stream speaking the SSH agent protocol.
pub type AgentConnection = Box<dyn AgentStream + Send + Unpin + 'static>;

/// Opens connections to an SSH agent.
///
/// The engine calls [`AgentConnector::connect`] once per authentication and
/// drops the connection when authentication ends. Failures must not carry
/// socket paths or other agent data in their message.
pub trait AgentConnector: Send + Sync {
    /// Opens one connection to the agent.
    fn connect(&self) -> BoxFuture<'static, Result<AgentConnection, SessionFailure>>;
}

/// The agent of the user's session.
///
/// * Unix: the socket named by `SSH_AUTH_SOCK`.
/// * Windows: the named pipe in `SSH_AUTH_SOCK` if set, otherwise the
///   Windows OpenSSH agent pipe `\\.\pipe\openssh-ssh-agent`, otherwise
///   Pageant.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemAgent;

impl AgentConnector for SystemAgent {
    fn connect(&self) -> BoxFuture<'static, Result<AgentConnection, SessionFailure>> {
        Box::pin(connect_system_agent())
    }
}

fn unavailable(message: &str) -> SessionFailure {
    SessionFailure::new(FailureKind::Credentials, message)
}

#[cfg(unix)]
async fn connect_system_agent() -> Result<AgentConnection, SessionFailure> {
    connect_unix(std::env::var_os("SSH_AUTH_SOCK")).await
}

/// Connects to the Unix socket `path` (the value of `SSH_AUTH_SOCK`).
#[cfg(unix)]
pub(crate) async fn connect_unix(
    path: Option<std::ffi::OsString>,
) -> Result<AgentConnection, SessionFailure> {
    let Some(path) = path.filter(|path| !path.is_empty()) else {
        return Err(unavailable(
            "no SSH agent is available: SSH_AUTH_SOCK is not set (an application started from \
             the desktop may not inherit it)",
        ));
    };
    match tokio::net::UnixStream::connect(&path).await {
        Ok(stream) => Ok(Box::new(stream)),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Err(unavailable(
            "the SSH agent socket named by SSH_AUTH_SOCK does not exist",
        )),
        Err(_) => Err(unavailable("the SSH agent could not be reached")),
    }
}

#[cfg(windows)]
async fn connect_system_agent() -> Result<AgentConnection, SessionFailure> {
    use tokio::net::windows::named_pipe::NamedPipeClient;

    /// Pipe of the Windows OpenSSH agent service.
    const OPENSSH_AGENT_PIPE: &str = r"\\.\pipe\openssh-ssh-agent";

    // `connect_named_pipe` waits while a pipe is busy; the caller's time
    // budget bounds that wait.
    if let Some(path) = std::env::var_os("SSH_AUTH_SOCK").filter(|path| !path.is_empty()) {
        match AgentClient::<NamedPipeClient>::connect_named_pipe(&path).await {
            Ok(agent) => return Ok(agent.into_inner()),
            Err(_) => debug!("the SSH_AUTH_SOCK agent pipe could not be opened; trying the OpenSSH agent"),
        }
    }
    match AgentClient::<NamedPipeClient>::connect_named_pipe(OPENSSH_AGENT_PIPE).await {
        Ok(agent) => return Ok(agent.into_inner()),
        Err(_) => debug!("the OpenSSH agent pipe could not be opened; trying Pageant"),
    }
    match AgentClient::connect_pageant().await {
        Ok(agent) => Ok(agent.into_inner()),
        Err(_) => Err(unavailable(
            "no SSH agent is running (Windows OpenSSH agent service or Pageant)",
        )),
    }
}

/// Authenticates `user` with the keys of the agent reached through
/// `connector`. The agent connection is dropped on return.
pub(crate) async fn authenticate_with_connector(
    handle: &mut ClientHandle,
    user: &str,
    connector: &dyn AgentConnector,
) -> Result<(), SessionStatus> {
    let stream = connector.connect().await.map_err(SessionStatus::Failed)?;
    let mut agent = AgentClient::connect(stream);
    authenticate_with_agent(handle, user, &mut agent).await
}

/// Offers the agent's identities, in its order and at most
/// [`MAX_AGENT_IDENTITIES`], until the server accepts one.
async fn authenticate_with_agent<S>(
    handle: &mut ClientHandle,
    user: &str,
    agent: &mut AgentClient<S>,
) -> Result<(), SessionStatus>
where
    S: AsyncRead + AsyncWrite + Send + Unpin,
{
    // OpenSSH agents need the session binding before they use
    // destination-constrained keys. Other agents answer FAILURE: ignore it.
    if let Some(binding) = handle.agent_session_binding().cloned()
        && agent.bind_session(&binding, false).await.is_err()
    {
        debug!("the SSH agent did not accept the session binding");
    }
    let identities = agent
        .request_identities()
        .await
        .map_err(|_| failure(FailureKind::Credentials, "the SSH agent did not list its keys"))?;
    if identities.is_empty() {
        return Err(failure(FailureKind::Credentials, "the SSH agent holds no key"));
    }
    // Waits up to a second for the server's extension info: ask once.
    let rsa_hash = handle
        .best_supported_rsa_hash()
        .await
        .map_err(|e| SessionStatus::Failed(map_russh_error(&e)))?
        .flatten();
    let mut refused = false;
    for identity in identities.into_iter().take(MAX_AGENT_IDENTITIES) {
        let attempt = match identity {
            AgentIdentity::PublicKey { key, .. } => {
                handle
                    .authenticate_publickey_with(user, key, rsa_hash, agent)
                    .await
            }
            AgentIdentity::Certificate { certificate, .. } => {
                handle
                    .authenticate_certificate_with(user, certificate, rsa_hash, agent)
                    .await
            }
        };
        match attempt {
            Ok(result) if result.success() => return Ok(()),
            // A server that limits attempts (OpenSSH `MaxAuthTries`)
            // disconnects instead of refusing one more key.
            Ok(_) if handle.is_closed() && refused => {
                return Err(failure(
                    FailureKind::Authentication,
                    "the server closed the connection after refusing the SSH agent's keys",
                ));
            }
            Ok(_) if handle.is_closed() => {
                return Err(failure(FailureKind::Network, "the connection was closed"));
            }
            // The server refused this key: try the next one.
            Ok(_) => refused = true,
            // The agent declined to sign (refused confirmation, locked
            // agent, removed key): try the next one.
            Err(AgentAuthError::Key(russh::keys::Error::AgentFailure)) => {
                debug!("the SSH agent declined to sign; trying the next key");
            }
            Err(AgentAuthError::Send(_)) => {
                return Err(failure(FailureKind::Network, "the connection was closed"));
            }
            Err(AgentAuthError::Key(_)) => {
                return Err(failure(
                    FailureKind::Credentials,
                    "the SSH agent stopped answering",
                ));
            }
        }
    }
    Err(failure(
        FailureKind::Authentication,
        "the server accepted none of the SSH agent's keys",
    ))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[tokio::test]
    async fn unset_auth_sock_is_a_credentials_failure() {
        for value in [None, Some(std::ffi::OsString::new())] {
            let err = connect_unix(value).await.err().expect("no agent");
            assert_eq!(err.kind, FailureKind::Credentials);
            assert!(err.message.contains("SSH_AUTH_SOCK is not set"));
        }
    }

    #[tokio::test]
    async fn missing_socket_is_a_credentials_failure_without_the_path() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("agent.sock");
        let err = connect_unix(Some(path.clone().into_os_string()))
            .await
            .err()
            .expect("no socket");
        assert_eq!(err.kind, FailureKind::Credentials);
        assert!(!err.message.contains(&*path.to_string_lossy()));
        assert!(!err.message.contains("agent.sock"));
    }

    #[tokio::test]
    async fn path_that_is_not_a_socket_is_a_credentials_failure() {
        let dir = tempfile::tempdir().expect("tempdir");
        let err = connect_unix(Some(dir.path().as_os_str().to_owned()))
            .await
            .err()
            .expect("not a socket");
        assert_eq!(err.kind, FailureKind::Credentials);
    }

    #[tokio::test]
    async fn listening_socket_is_reached() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("agent.sock");
        let _listener = tokio::net::UnixListener::bind(&path).expect("bind");
        assert!(connect_unix(Some(path.into_os_string())).await.is_ok());
    }
}
