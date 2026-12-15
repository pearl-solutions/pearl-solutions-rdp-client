//! FTP and FTPS (explicit TLS) files sessions (ADR 0022).
//!
//! * FTPS by default: `AUTH TLS` before the login, `PROT P` for data,
//!   rustls with the aws-lc-rs provider and the operating system's
//!   verifier. A certificate the system refuses goes to the trust service
//!   before the user name or password is sent; an `ExplicitTls` profile
//!   never falls back to plain FTP.
//! * Passive mode only: `EPSV`, then `PASV` whose announced address is
//!   replaced by the control connection's address.
//! * Listings (`MLSD` when announced, else `LIST`) are bounded and names go
//!   through the shared rules of `protocol_api::files`.
//! * Browsing uses the first control connection, transfers a second one
//!   opened on demand; a cancelled transfer drops that connection.
//!
//! Logs never contain host names, user names, paths or server replies.

mod client;
mod engine;
mod listing;
mod tls;

use std::time::Duration;

use domain::{FtpSecurity, SecretString};

pub use client::{CHUNK_SIZE, FtpFs, IDLE_TIMEOUT, OP_TIMEOUT};
pub use engine::{FtpEngine, KEEPALIVE_INTERVAL};
pub use listing::MAX_LISTING_BYTES;
pub use tls::{crypto_provider, platform_verifier};

/// What an FTP engine connects to. The password is zeroized on drop and
/// never printed.
pub struct FtpConnectRequest {
    /// Host name or address.
    pub host: String,
    /// Port.
    pub port: u16,
    /// User name (`anonymous` for anonymous servers).
    pub username: String,
    /// Password (no CR, LF or NUL).
    pub password: SecretString,
    /// FTPS (explicit TLS) or plain FTP.
    pub security: FtpSecurity,
    /// Timeout of each connection step (DNS, TCP, TLS, login).
    pub connect_timeout: Duration,
    /// Folder opened first, when set and it exists.
    pub start_dir: Option<String>,
}

impl std::fmt::Debug for FtpConnectRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FtpConnectRequest")
            .field("security", &self.security)
            .field("connect_timeout", &self.connect_timeout)
            .finish_non_exhaustive()
    }
}
