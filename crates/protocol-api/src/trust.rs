//! Server identity verification (SSH host keys, RDP certificates).
//!
//! Engines never decide on their own whether to trust a server: they ask a
//! [`TrustVerifier`], implemented by the application layer, which checks
//! the known-hosts store and, if needed, asks the user explicitly.

use domain::SessionId;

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

/// An RDP server certificate that FreeRDP could not validate on its own
/// (self-signed, unknown CA or name mismatch).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RdpCertificate {
    /// Host as configured in the profile.
    pub host: String,
    /// Port.
    pub port: u16,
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
}
