//! TLS for FTPS (ADR 0022).
//!
//! The configuration is built per session with the aws-lc-rs provider
//! passed explicitly (two providers are compiled into the application, so
//! `ClientConfig::builder()` would panic) and TLS 1.2 or 1.3 only.
//!
//! [`FtpsVerifier`] wraps the operating system verifier:
//!
//! * during the first control handshake, a certificate the system refuses
//!   is recorded ([`Unverified`]) and accepted provisionally, so that the
//!   engine can ask the user **before** sending the user name or password;
//! * once the engine pinned the decision, later handshakes (data
//!   connections, the transfer connection) accept a refused certificate
//!   only if it is exactly the accepted one;
//! * handshake signatures are always checked by the inner verifier, so the
//!   server proves it holds the certificate's key.

use std::sync::{Arc, Mutex, PoisonError};

use protocol_api::{TlsCertificate, TlsCertificateProblem};
use sha2::{Digest, Sha256};
use suppaftp::tokio_rustls::rustls;
use x509_cert::der::Decode;

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::CryptoProvider;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{CertificateError, ClientConfig, DigitallySignedStruct, DistinguishedName, SignatureScheme};

/// Longest certificate name shown in a prompt, in characters.
const MAX_SHOWN_NAME: usize = 256;

/// The crypto provider used for FTPS (the same as the updater and SSH).
pub fn crypto_provider() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::aws_lc_rs::default_provider())
}

/// The operating system's certificate verifier.
///
/// Reads certificate files on some platforms: call it from a blocking task,
/// never from the UI thread.
pub fn platform_verifier() -> Result<Arc<dyn ServerCertVerifier>, rustls::Error> {
    let verifier = rustls_platform_verifier::Verifier::new(crypto_provider())?;
    Ok(Arc::new(verifier))
}

/// A certificate the inner verifier refused during the first handshake.
#[derive(Clone)]
pub(crate) struct Unverified {
    der: Vec<u8>,
    pub fingerprint: String,
    problem: TlsCertificateProblem,
    name_mismatch: bool,
}

impl Unverified {
    /// The certificate as shown to the trust service.
    pub fn describe(&self, host: &str, port: u16) -> TlsCertificate {
        let (common_name, subject, issuer) = names(&self.der);
        TlsCertificate {
            host: host.to_owned(),
            port,
            protocol: domain::Protocol::Ftp,
            common_name,
            subject,
            issuer,
            fingerprint: self.fingerprint.clone(),
            problem: self.problem,
            name_mismatch: self.name_mismatch,
        }
    }
}

enum Phase {
    /// The first control handshake has not happened yet.
    FirstControl,
    /// A refused certificate waits for the user's decision: no other
    /// handshake is accepted meanwhile.
    AwaitingDecision,
    /// Decided: the system verifier, or exactly this certificate.
    Pinned(Option<String>),
}

struct State {
    phase: Phase,
    unverified: Option<Unverified>,
}

/// The TLS configuration of one FTPS session (never shared between
/// sessions, so neither are its resumable TLS sessions).
pub(crate) struct TlsSession {
    pub config: Arc<ClientConfig>,
    state: Arc<Mutex<State>>,
}

impl TlsSession {
    /// Builds the configuration around `inner` (the system verifier, or a
    /// test verifier with its own roots).
    pub fn new(inner: Arc<dyn ServerCertVerifier>) -> Result<Self, rustls::Error> {
        let state = Arc::new(Mutex::new(State {
            phase: Phase::FirstControl,
            unverified: None,
        }));
        let verifier = Arc::new(FtpsVerifier {
            inner,
            state: Arc::clone(&state),
        });
        let config = ClientConfig::builder_with_provider(crypto_provider())
            .with_protocol_versions(&[&rustls::version::TLS13, &rustls::version::TLS12])?
            .dangerous()
            .with_custom_certificate_verifier(verifier)
            .with_no_client_auth();
        Ok(Self {
            config: Arc::new(config),
            state,
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The certificate refused during the first handshake, if any.
    pub fn take_unverified(&self) -> Option<Unverified> {
        self.lock().unverified.take()
    }

    /// Records the user's acceptance of `fingerprint`: later handshakes
    /// accept exactly this certificate.
    pub fn pin(&self, fingerprint: String) {
        self.lock().phase = Phase::Pinned(Some(fingerprint));
    }
}

struct FtpsVerifier {
    inner: Arc<dyn ServerCertVerifier>,
    state: Arc<Mutex<State>>,
}

impl std::fmt::Debug for FtpsVerifier {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("FtpsVerifier")
    }
}

impl ServerCertVerifier for FtpsVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let result =
            self.inner
                .verify_server_cert(end_entity, intermediates, server_name, ocsp_response, now);
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        match (result, &state.phase) {
            (_, Phase::AwaitingDecision) => Err(rustls::Error::General(
                "the certificate decision is pending".into(),
            )),
            (Ok(verified), Phase::FirstControl) => {
                state.phase = Phase::Pinned(None);
                Ok(verified)
            }
            (Ok(verified), Phase::Pinned(_)) => Ok(verified),
            (Err(rustls::Error::InvalidCertificate(error)), Phase::FirstControl) => {
                state.unverified = Some(Unverified {
                    der: end_entity.to_vec(),
                    fingerprint: fingerprint(end_entity),
                    problem: problem_of(&error),
                    name_mismatch: name_mismatch(&error, end_entity, server_name),
                });
                state.phase = Phase::AwaitingDecision;
                Ok(ServerCertVerified::assertion())
            }
            (Err(rustls::Error::InvalidCertificate(_)), Phase::Pinned(Some(pin)))
                if *pin == fingerprint(end_entity) =>
            {
                Ok(ServerCertVerified::assertion())
            }
            (Err(error), _) => Err(error),
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.inner.supported_verify_schemes()
    }

    fn requires_raw_public_keys(&self) -> bool {
        self.inner.requires_raw_public_keys()
    }

    fn root_hint_subjects(&self) -> Option<&[DistinguishedName]> {
        self.inner.root_hint_subjects()
    }
}

/// `SHA256:<hex>` of the leaf certificate DER (the known-hosts format).
pub(crate) fn fingerprint(der: &[u8]) -> String {
    let digest = Sha256::digest(der);
    let mut out = String::with_capacity(7 + digest.len() * 2);
    out.push_str("SHA256:");
    for byte in digest {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

fn problem_of(error: &CertificateError) -> TlsCertificateProblem {
    match error {
        CertificateError::UnknownIssuer | CertificateError::BadSignature => {
            TlsCertificateProblem::UnknownIssuer
        }
        CertificateError::Expired | CertificateError::ExpiredContext { .. } => TlsCertificateProblem::Expired,
        CertificateError::NotValidYet | CertificateError::NotValidYetContext { .. } => {
            TlsCertificateProblem::NotYetValid
        }
        CertificateError::Revoked => TlsCertificateProblem::Revoked,
        CertificateError::NotValidForName | CertificateError::NotValidForNameContext { .. } => {
            TlsCertificateProblem::NotValidForName
        }
        _ => TlsCertificateProblem::Other,
    }
}

/// Whether the certificate is not valid for the host, even when the
/// system reported another problem first.
fn name_mismatch(error: &CertificateError, der: &CertificateDer<'_>, server_name: &ServerName<'_>) -> bool {
    if matches!(
        error,
        CertificateError::NotValidForName | CertificateError::NotValidForNameContext { .. }
    ) {
        return true;
    }
    rustls::server::ParsedCertificate::try_from(der)
        .map(|parsed| rustls::client::verify_server_name(&parsed, server_name).is_err())
        .unwrap_or(false)
}

/// Common name, subject and issuer, cleaned for display (server data).
fn names(der: &[u8]) -> (String, String, String) {
    let Ok(cert) = x509_cert::Certificate::from_der(der) else {
        return (String::new(), String::new(), String::new());
    };
    let tbs = cert.tbs_certificate();
    let common_name = tbs
        .subject()
        .common_name()
        .ok()
        .flatten()
        .map(|cn| clean(&cn.value()))
        .unwrap_or_default();
    (
        common_name,
        clean(&tbs.subject().to_string()),
        clean(&tbs.issuer().to_string()),
    )
}

/// Drops control characters and bounds the length.
fn clean(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_control())
        .take(MAX_SHOWN_NAME)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fingerprint_format() {
        let fp = fingerprint(b"abc");
        assert_eq!(
            fp,
            "SHA256:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn problems_are_mapped() {
        assert_eq!(
            problem_of(&CertificateError::UnknownIssuer),
            TlsCertificateProblem::UnknownIssuer
        );
        assert_eq!(
            problem_of(&CertificateError::Expired),
            TlsCertificateProblem::Expired
        );
        assert_eq!(
            problem_of(&CertificateError::NotValidYet),
            TlsCertificateProblem::NotYetValid
        );
        assert_eq!(
            problem_of(&CertificateError::Revoked),
            TlsCertificateProblem::Revoked
        );
        assert_eq!(
            problem_of(&CertificateError::NotValidForName),
            TlsCertificateProblem::NotValidForName
        );
        assert_eq!(
            problem_of(&CertificateError::BadEncoding),
            TlsCertificateProblem::Other
        );
    }

    #[test]
    fn shown_names_are_cleaned_and_bounded() {
        assert_eq!(clean("a\u{1b}[31mb\r\n"), "a[31mb");
        assert_eq!(clean(&"x".repeat(1000)).len(), MAX_SHOWN_NAME);
        assert_eq!(
            names(b"not a certificate"),
            (String::new(), String::new(), String::new())
        );
    }
}
