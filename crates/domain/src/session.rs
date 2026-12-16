//! Session state machine.
//!
//! ```text
//! Created -> Resolving -> Connecting -> Authenticating -> Connected
//! Connected -> Disconnected -> Reconnecting -> (Resolving | Connecting | ...) -> Connected
//! any non-terminal state -> Closing -> Closed
//! any active state -> Failed(kind); Failed -> Reconnecting (explicit user action)
//! ```
//!
//! Reconnection is never automatic: `Reconnecting` is only entered after an
//! explicit user command (see `docs/decisions/0008-reconnection-policy.md`).

use std::fmt;

use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

use crate::ids::{ProfileId, SessionId};
use crate::profile::Protocol;

/// Category of a session failure, used to give actionable messages.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureKind {
    /// Host name could not be resolved.
    Dns,
    /// The server refused the TCP connection.
    ConnectionRefused,
    /// A connection or authentication step timed out.
    Timeout,
    /// The network is unreachable or the connection was reset.
    Network,
    /// Authentication was rejected by the server.
    Authentication,
    /// The user rejected an unknown host key.
    HostKeyRejected,
    /// The host key differs from the stored one.
    HostKeyChanged,
    /// The RDP certificate was rejected or invalid.
    Certificate,
    /// Protocol error or incompatible server.
    Protocol,
    /// A local resource limit was reached.
    ResourceLimit,
    /// A required credential is missing or the credential store failed.
    Credentials,
    /// The RD Gateway's own credentials are missing or were refused
    /// (ADR 0024). Typing the session's credentials again cannot fix it:
    /// the connection's gateway settings must be edited.
    GatewayCredentials,
    /// The feature is not available in this build or platform.
    Unsupported,
    /// Internal error (bug or native engine crash).
    Internal,
}

impl FailureKind {
    /// Short human-readable title.
    pub const fn title(self) -> &'static str {
        match self {
            FailureKind::Dns => "Host name could not be resolved",
            FailureKind::ConnectionRefused => "Connection refused",
            FailureKind::Timeout => "Connection timed out",
            FailureKind::Network => "Network error",
            FailureKind::Authentication => "Authentication failed",
            FailureKind::HostKeyRejected => "Host key not trusted",
            FailureKind::HostKeyChanged => "Host key changed",
            FailureKind::Certificate => "Certificate not trusted",
            FailureKind::Protocol => "Protocol error",
            FailureKind::ResourceLimit => "Resource limit reached",
            FailureKind::Credentials => "Credentials unavailable",
            FailureKind::GatewayCredentials => "Gateway login failed",
            FailureKind::Unsupported => "Not supported",
            FailureKind::Internal => "Internal error",
        }
    }
}

/// A typed session failure. `message` must never contain secrets.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionFailure {
    /// Category.
    pub kind: FailureKind,
    /// Details safe to display and log.
    pub message: String,
}

impl SessionFailure {
    /// Maximum length of a failure message, in characters.
    pub const MAX_MESSAGE_CHARS: usize = 512;

    /// Creates a failure. The message is truncated and stripped of control
    /// characters because it may contain text received from a server.
    pub fn new(kind: FailureKind, message: impl Into<String>) -> Self {
        let message: String = message
            .into()
            .chars()
            .filter(|c| !c.is_control())
            .take(Self::MAX_MESSAGE_CHARS)
            .collect();
        Self { kind, message }
    }
}

impl fmt::Display for SessionFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.message.is_empty() {
            f.write_str(self.kind.title())
        } else {
            write!(f, "{}: {}", self.kind.title(), self.message)
        }
    }
}

/// Session lifecycle status.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", content = "failure", rename_all = "snake_case")]
pub enum SessionStatus {
    /// Session object created, engine not started.
    Created,
    /// Resolving the host name.
    Resolving,
    /// Opening the transport.
    Connecting,
    /// Authenticating.
    Authenticating,
    /// Session usable.
    Connected,
    /// Transport lost or closed by the server; may be reconnected explicitly.
    Disconnected,
    /// Explicit reconnection in progress.
    Reconnecting,
    /// Explicit close in progress.
    Closing,
    /// Terminal state: resources released.
    Closed,
    /// Session failed; may be reconnected explicitly or closed.
    Failed(SessionFailure),
}

/// Error returned when a transition is not allowed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("invalid session transition from {from} to {to}")]
pub struct InvalidTransition {
    /// Current state name.
    pub from: &'static str,
    /// Requested state name.
    pub to: &'static str,
}

impl SessionStatus {
    /// Stable state name.
    pub const fn name(&self) -> &'static str {
        match self {
            SessionStatus::Created => "created",
            SessionStatus::Resolving => "resolving",
            SessionStatus::Connecting => "connecting",
            SessionStatus::Authenticating => "authenticating",
            SessionStatus::Connected => "connected",
            SessionStatus::Disconnected => "disconnected",
            SessionStatus::Reconnecting => "reconnecting",
            SessionStatus::Closing => "closing",
            SessionStatus::Closed => "closed",
            SessionStatus::Failed(_) => "failed",
        }
    }

    /// `true` for `Closed`, the only terminal state.
    pub const fn is_terminal(&self) -> bool {
        matches!(self, SessionStatus::Closed)
    }

    /// `true` while an engine is (or should be) running.
    pub const fn is_active(&self) -> bool {
        matches!(
            self,
            SessionStatus::Resolving
                | SessionStatus::Connecting
                | SessionStatus::Authenticating
                | SessionStatus::Connected
                | SessionStatus::Reconnecting
        )
    }

    /// `true` when an explicit reconnection is allowed.
    pub const fn can_reconnect(&self) -> bool {
        matches!(self, SessionStatus::Disconnected | SessionStatus::Failed(_))
    }

    /// Returns whether `self -> next` is an allowed transition.
    pub fn can_transition_to(&self, next: &SessionStatus) -> bool {
        use SessionStatus as S;
        match (self, next) {
            // Closing is reachable from every non-terminal state except itself.
            (S::Closing | S::Closed, S::Closing) => false,
            (_, S::Closing) => true,
            (S::Closing, S::Closed) => true,
            // Failure is reachable from any active or initial state.
            (S::Created | S::Resolving | S::Connecting | S::Authenticating, S::Failed(_)) => true,
            (S::Connected | S::Reconnecting, S::Failed(_)) => true,

            (S::Created, S::Resolving | S::Connecting) => true,
            (S::Resolving, S::Connecting) => true,
            // Some engines (FreeRDP) perform transport and authentication in
            // a single native call and go straight to `Connected`.
            (S::Connecting, S::Authenticating | S::Connected) => true,
            (S::Authenticating, S::Connected) => true,
            (S::Connected, S::Disconnected) => true,
            // An engine may lose its transport during the handshake.
            (S::Resolving | S::Connecting | S::Authenticating, S::Disconnected) => true,
            (S::Disconnected | S::Failed(_), S::Reconnecting) => true,
            (
                S::Reconnecting,
                S::Resolving | S::Connecting | S::Authenticating | S::Connected | S::Disconnected,
            ) => true,
            _ => false,
        }
    }

    /// Performs the transition or returns an error describing why it is
    /// not allowed.
    pub fn transition(&self, next: SessionStatus) -> Result<SessionStatus, InvalidTransition> {
        if self.can_transition_to(&next) {
            Ok(next)
        } else {
            Err(InvalidTransition {
                from: self.name(),
                to: next.name(),
            })
        }
    }
}

impl fmt::Display for SessionStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SessionStatus::Failed(failure) => write!(f, "failed ({failure})"),
            other => f.write_str(other.name()),
        }
    }
}

/// What a session presents to the user, chosen when it is opened (ADR 0021).
///
/// The protocol says how the session connects; the kind says what it is
/// for. An SSH profile can have a terminal session and a files session at
/// the same time, both with protocol SSH.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SessionKind {
    /// An interactive terminal (SSH shell).
    Terminal,
    /// A remote desktop (RDP).
    Desktop,
    /// A file explorer (SFTP over SSH, or FTP).
    Files,
}

impl SessionKind {
    /// Stable lowercase name (for diagnostics, never shown translated).
    pub fn as_str(self) -> &'static str {
        match self {
            SessionKind::Terminal => "terminal",
            SessionKind::Desktop => "desktop",
            SessionKind::Files => "files",
        }
    }
}

impl fmt::Display for SessionKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Immutable view of a session for the UI. Contains no secret, socket or
/// native handle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionSnapshot {
    /// Session identifier.
    pub id: SessionId,
    /// Profile the session was opened from.
    pub profile_id: ProfileId,
    /// Display title (profile name).
    pub title: String,
    /// Protocol.
    pub protocol: Protocol,
    /// What the session is for (terminal, desktop or files).
    pub kind: SessionKind,
    /// Current status.
    pub status: SessionStatus,
    /// Time of the last successful connection.
    pub started_at: Option<OffsetDateTime>,
    /// Time of the last protocol activity reported by the engine.
    pub last_activity: Option<OffsetDateTime>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn failed() -> SessionStatus {
        SessionStatus::Failed(SessionFailure::new(FailureKind::Network, "reset"))
    }

    fn all_states() -> Vec<SessionStatus> {
        vec![
            SessionStatus::Created,
            SessionStatus::Resolving,
            SessionStatus::Connecting,
            SessionStatus::Authenticating,
            SessionStatus::Connected,
            SessionStatus::Disconnected,
            SessionStatus::Reconnecting,
            SessionStatus::Closing,
            SessionStatus::Closed,
            failed(),
        ]
    }

    #[test]
    fn nominal_path_is_valid() {
        let path = [
            SessionStatus::Created,
            SessionStatus::Resolving,
            SessionStatus::Connecting,
            SessionStatus::Authenticating,
            SessionStatus::Connected,
            SessionStatus::Disconnected,
            SessionStatus::Reconnecting,
            SessionStatus::Connecting,
            SessionStatus::Authenticating,
            SessionStatus::Connected,
            SessionStatus::Closing,
            SessionStatus::Closed,
        ];
        for pair in path.windows(2) {
            assert!(
                pair[0].can_transition_to(&pair[1]),
                "{} -> {} should be valid",
                pair[0],
                pair[1]
            );
        }
    }

    #[test]
    fn closed_is_terminal() {
        for next in all_states() {
            assert!(
                !SessionStatus::Closed.can_transition_to(&next),
                "closed -> {next} must be invalid"
            );
        }
    }

    #[test]
    fn closing_only_leads_to_closed() {
        for next in all_states() {
            let expected = next == SessionStatus::Closed;
            assert_eq!(
                SessionStatus::Closing.can_transition_to(&next),
                expected,
                "closing -> {next}"
            );
        }
    }

    #[test]
    fn every_non_terminal_state_can_close() {
        for state in all_states() {
            if matches!(state, SessionStatus::Closing | SessionStatus::Closed) {
                continue;
            }
            assert!(
                state.can_transition_to(&SessionStatus::Closing),
                "{state} -> closing"
            );
        }
    }

    #[test]
    fn invalid_transitions_are_rejected() {
        let invalid = [
            (SessionStatus::Created, SessionStatus::Connected),
            (SessionStatus::Created, SessionStatus::Closed),
            (SessionStatus::Connected, SessionStatus::Connecting),
            (SessionStatus::Connected, SessionStatus::Reconnecting),
            (SessionStatus::Disconnected, SessionStatus::Connected),
            (SessionStatus::Disconnected, failed()),
            (failed(), SessionStatus::Connected),
            (failed(), failed()),
            (SessionStatus::Authenticating, SessionStatus::Resolving),
            (SessionStatus::Connected, SessionStatus::Closed),
        ];
        for (from, to) in invalid {
            let err = from.transition(to.clone()).expect_err("must be invalid");
            assert_eq!(err.from, from.name());
            assert_eq!(err.to, to.name());
        }
    }

    #[test]
    fn reconnect_only_from_disconnected_or_failed() {
        for state in all_states() {
            let expected = matches!(state, SessionStatus::Disconnected | SessionStatus::Failed(_));
            assert_eq!(
                state.can_transition_to(&SessionStatus::Reconnecting),
                expected,
                "{state}"
            );
            assert_eq!(state.can_reconnect(), expected);
        }
    }

    #[test]
    fn failure_message_is_sanitized() {
        let long = "x".repeat(2000);
        let failure = SessionFailure::new(FailureKind::Protocol, format!("bad\u{1b}[31m{long}"));
        assert!(!failure.message.contains('\u{1b}'));
        assert_eq!(failure.message.chars().count(), SessionFailure::MAX_MESSAGE_CHARS);
    }

    #[test]
    fn session_kinds_have_stable_names() {
        assert_eq!(SessionKind::Terminal.to_string(), "terminal");
        assert_eq!(SessionKind::Desktop.to_string(), "desktop");
        assert_eq!(SessionKind::Files.as_str(), "files");
    }
}
