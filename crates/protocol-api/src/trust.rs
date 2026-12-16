//! Server identity verification (SSH host keys, RDP and TLS certificates).
//!
//! Engines never decide on their own whether to trust a server: they ask a
//! [`TrustVerifier`], implemented by the application layer, which checks
//! the known-hosts store and, if needed, asks the user explicitly.

use domain::{Protocol, SessionId};

use crate::BoxFuture;

/// An SSH server host key presented during key exchange.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SshHostKey {
    /// Host as configured in the profile.
    pub host: String,
    /// Port.
    pub port: u16,
    /// Key algorithm (e.g. `ssh-ed25519`).
    pub algorithm: String,
    /// OpenSSH-style SHA-256 fingerprint (`SHA256:...`).
    pub fingerprint: String,
}

/// An RDP server or RD Gateway certificate that FreeRDP could not validate
/// on its own (self-signed, unknown CA or name mismatch).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RdpCertificate {
    /// Host as configured in the profile (the gateway's for a gateway
    /// certificate).
    pub host: String,
    /// Port (the gateway's for a gateway certificate).
    pub port: u16,
    /// Certificate of the profile's RD Gateway rather than of the RDP
    /// server (ADR 0024).
    pub gateway: bool,
    /// Certificate common name.
    pub common_name: String,
    /// Subject.
    pub subject: String,
    /// Issuer.
    pub issuer: String,
    /// Certificate fingerprint as reported by FreeRDP.
    pub fingerprint: String,
    /// The certificate name does not match the host.
    pub name_mismatch: bool,
}

/// Why the operating system refused a TLS certificate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TlsCertificateProblem {
    /// Not issued by a trusted authority (self-signed, private CA...).
    UnknownIssuer,
    /// Past its validity period.
    Expired,
    /// Not yet valid.
    NotYetValid,
    /// Revoked by its issuer.
    Revoked,
    /// Issued for another name than the configured host.
    NotValidForName,
    /// Any other validation failure.
    Other,
}

impl TlsCertificateProblem {
    /// Short English description for prompts.
    pub fn describe(self) -> &'static str {
        match self {
            Self::UnknownIssuer => "issued by an unknown or untrusted authority",
            Self::Expired => "expired",
            Self::NotYetValid => "not valid yet",
            Self::Revoked => "revoked by its issuer",
            Self::NotValidForName => "issued for a different name",
            Self::Other => "refused by the system for another reason",
        }
    }
}

/// A TLS server certificate (FTPS) that the operating system verifier
/// refused. Nothing is sent to the server until the user decides.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TlsCertificate {
    /// Host as configured in the profile.
    pub host: String,
    /// Port.
    pub port: u16,
    /// Protocol the certificate is remembered under (e.g. FTP).
    pub protocol: Protocol,
    /// Certificate common name (empty if absent).
    pub common_name: String,
    /// Subject.
    pub subject: String,
    /// Issuer.
    pub issuer: String,
    /// SHA-256 of the leaf certificate DER, as `SHA256:<hex>`.
    pub fingerprint: String,
    /// Why the system refused it.
    pub problem: TlsCertificateProblem,
    /// The certificate name does not match the host.
    pub name_mismatch: bool,
}

/// Outcome of a trust decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrustOutcome {
    /// The server identity is trusted (known, or accepted by the user).
    Trusted,
    /// The user rejected an unknown identity, or the prompt timed out.
    Rejected,
    /// The identity differs from the stored one and the user did not
    /// explicitly replace it.
    Changed,
}

/// Decides whether a server identity is trusted.
pub trait TrustVerifier: Send + Sync + 'static {
    /// Verifies an SSH host key.
    fn verify_ssh_host_key(&self, session: SessionId, key: SshHostKey) -> BoxFuture<'static, TrustOutcome>;

    /// Verifies an RDP certificate.
    fn verify_rdp_certificate(
        &self,
        session: SessionId,
        certificate: RdpCertificate,
    ) -> BoxFuture<'static, TrustOutcome>;

    /// Verifies a TLS certificate the system verifier refused (FTPS).
    fn verify_tls_certificate(
        &self,
        session: SessionId,
        certificate: TlsCertificate,
    ) -> BoxFuture<'static, TrustOutcome>;
}
