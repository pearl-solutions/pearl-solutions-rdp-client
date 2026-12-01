//! Mapping of transport errors to typed, displayable session failures.
//! Messages never include host names, user names or secrets.

use std::io::ErrorKind;

use domain::{FailureKind, SessionFailure};

/// Maps an I/O error from the TCP connection.
pub(crate) fn map_io_error(err: &std::io::Error) -> SessionFailure {
    match err.kind() {
        ErrorKind::ConnectionRefused => SessionFailure::new(FailureKind::ConnectionRefused, ""),
        ErrorKind::TimedOut => SessionFailure::new(FailureKind::Timeout, ""),
        ErrorKind::ConnectionReset | ErrorKind::ConnectionAborted | ErrorKind::BrokenPipe => {
            SessionFailure::new(FailureKind::Network, "the connection was reset")
        }
        ErrorKind::HostUnreachable | ErrorKind::NetworkUnreachable => {
            SessionFailure::new(FailureKind::Network, "the host or network is unreachable")
        }
        ErrorKind::AddrNotAvailable => {
            SessionFailure::new(FailureKind::Network, "the address is not available")
        }
        _ => SessionFailure::new(FailureKind::Network, ""),
    }
}

/// Maps a russh error.
pub fn map_russh_error(err: &russh::Error) -> SessionFailure {
    use russh::Error as E;
    match err {
        E::NoCommonAlgo { .. } | E::UnknownAlgo => SessionFailure::new(
            FailureKind::Protocol,
            "no common algorithm with the server (weak algorithms are disabled)",
        ),
        E::Version => SessionFailure::new(FailureKind::Protocol, "the server is not an SSH server"),
        E::UnknownKey => SessionFailure::new(FailureKind::HostKeyRejected, ""),
        E::WrongServerSig => SessionFailure::new(FailureKind::Protocol, "the server signature is invalid"),
        E::NotAuthenticated | E::NoAuthMethod | E::UnsupportedAuthMethod => SessionFailure::new(
            FailureKind::Authentication,
            "no supported authentication method was accepted",
        ),
        E::ConnectionTimeout | E::KeepaliveTimeout | E::InactivityTimeout | E::Elapsed(_) => {
            SessionFailure::new(FailureKind::Timeout, "")
        }
        E::Disconnect | E::HUP | E::SendError | E::RecvError => {
            SessionFailure::new(FailureKind::Network, "the connection was closed")
        }
        E::IO(io) => map_io_error(io),
        E::ChannelOpenFailure(_) | E::RequestDenied => {
            SessionFailure::new(FailureKind::Protocol, "the server refused to open a channel")
        }
        E::Keys(_) | E::SshKey(_) => {
            SessionFailure::new(FailureKind::Credentials, "the private key could not be used")
        }
        E::StrictKeyExchangeViolation { .. } | E::Kex | E::KexInit | E::Inconsistent => {
            SessionFailure::new(FailureKind::Protocol, "key exchange failed")
        }
        E::DecryptionError | E::PacketAuth => {
            SessionFailure::new(FailureKind::Protocol, "packet integrity check failed")
        }
        _ => SessionFailure::new(FailureKind::Protocol, ""),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn io_errors_are_categorized() {
        let refused = std::io::Error::from(ErrorKind::ConnectionRefused);
        assert_eq!(map_io_error(&refused).kind, FailureKind::ConnectionRefused);
        let reset = std::io::Error::from(ErrorKind::ConnectionReset);
        assert_eq!(map_io_error(&reset).kind, FailureKind::Network);
    }

    #[test]
    fn russh_errors_are_categorized() {
        assert_eq!(
            map_russh_error(&russh::Error::UnknownKey).kind,
            FailureKind::HostKeyRejected
        );
        assert_eq!(
            map_russh_error(&russh::Error::KeepaliveTimeout).kind,
            FailureKind::Timeout
        );
        assert_eq!(
            map_russh_error(&russh::Error::Version).kind,
            FailureKind::Protocol
        );
    }
}
