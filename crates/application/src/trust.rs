//! Trust decisions for SSH host keys and RDP and FTPS (TLS) certificates.
//!
//! * A known identity matching the stored fingerprint is trusted silently.
//! * An unknown identity requires an explicit user decision (accept once,
//!   accept and remember, or reject).
//! * A changed identity is blocked by default; the user may only replace
//!   it through an explicit, clearly-worded action.
//! * Unanswered prompts are rejected after a timeout.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use domain::{Protocol, SessionId};
use protocol_api::{BoxFuture, RdpCertificate, SshHostKey, TlsCertificate, TrustOutcome, TrustVerifier};
use storage::{KnownHost, Store};
use time::OffsetDateTime;
use tokio::sync::{mpsc, oneshot};
use tracing::{info, warn};

use crate::events::AppEvent;

/// Key type used for X.509 certificates (RDP and FTPS) in the known-hosts
/// table.
pub const RDP_KEY_TYPE: &str = "x509";

/// Identifies a pending prompt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PromptId(u64);

/// What the user is asked about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrustSubject {
    /// SSH host key.
    SshHostKey(SshHostKey),
    /// RDP certificate.
    RdpCertificate(RdpCertificate),
    /// TLS certificate refused by the system verifier (FTPS).
    TlsCertificate(TlsCertificate),
}

/// Why the prompt is shown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrustReason {
    /// Never seen before.
    Unknown {
        /// Keys of other types are known for this host.
        other_keys_known: bool,
    },
    /// Differs from the stored fingerprint: possible attack.
    Changed {
        /// Previously trusted fingerprint.
        previous_fingerprint: String,
    },
}

/// A trust prompt for the UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrustPrompt {
    /// Prompt identifier, used to answer.
    pub id: PromptId,
    /// Session that triggered it.
    pub session: SessionId,
    /// Identity presented by the server.
    pub subject: TrustSubject,
    /// Reason.
    pub reason: TrustReason,
}

/// The user's answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrustDecision {
    /// Do not connect.
    Reject,
    /// Connect this time only.
    AcceptOnce,
    /// Connect and remember (for a changed identity: replace the old one).
    AcceptAndRemember,
}

struct Identity {
    protocol: Protocol,
    host: String,
    port: u16,
    key_type: String,
    fingerprint: String,
}

/// Trust service: implements [`TrustVerifier`] for the engines.
pub struct TrustService {
    store: Arc<Mutex<Store>>,
    events: mpsc::Sender<AppEvent>,
    pending: Mutex<HashMap<PromptId, oneshot::Sender<TrustDecision>>>,
    next_id: AtomicU64,
    timeout: Duration,
}

impl TrustService {
    /// Creates the service.
    pub fn new(store: Arc<Mutex<Store>>, events: mpsc::Sender<AppEvent>, timeout: Duration) -> Arc<Self> {
        Arc::new(Self {
            store,
            events,
            pending: Mutex::new(HashMap::new()),
            next_id: AtomicU64::new(1),
            timeout,
        })
    }

    /// Delivers the user's answer. Unknown or expired prompts are ignored.
    pub fn resolve(&self, id: PromptId, decision: TrustDecision) {
        let sender = self
            .pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&id);
        if let Some(sender) = sender {
            let _ = sender.send(decision);
        }
    }

    /// Number of prompts waiting for an answer.
    pub fn pending_count(&self) -> usize {
        self.pending.lock().unwrap_or_else(PoisonError::into_inner).len()
    }

    async fn lookup(&self, protocol: Protocol, host: String, port: u16) -> Vec<KnownHost> {
        let store = Arc::clone(&self.store);
        let result = tokio::task::spawn_blocking(move || {
            store
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .known_hosts_for(protocol, &host, port)
        })
        .await;
        match result {
            Ok(Ok(hosts)) => hosts,
            _ => {
                warn!("known-hosts lookup failed; treating the identity as unknown");
                Vec::new()
            }
        }
    }

    async fn remember(&self, host: KnownHost) {
        let store = Arc::clone(&self.store);
        let result = tokio::task::spawn_blocking(move || {
            store
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .upsert_known_host(&host)
        })
        .await;
        if !matches!(result, Ok(Ok(()))) {
            warn!("could not store the trusted identity");
        }
    }

    async fn ask(&self, session: SessionId, subject: TrustSubject, reason: TrustReason) -> TrustDecision {
        let id = PromptId(self.next_id.fetch_add(1, Ordering::Relaxed));
        let (tx, rx) = oneshot::channel();
        self.pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(id, tx);
        let prompt = TrustPrompt {
            id,
            session,
            subject,
            reason,
        };
        if self.events.send(AppEvent::TrustPrompt(prompt)).await.is_err() {
            self.pending
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(&id);
            return TrustDecision::Reject;
        }
        let decision = match tokio::time::timeout(self.timeout, rx).await {
            Ok(Ok(decision)) => decision,
            _ => TrustDecision::Reject,
        };
        let removed = self
            .pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&id)
            .is_some();
        if removed {
            // Timed out: tell the UI to drop the dialog.
            let _ = self.events.send(AppEvent::TrustPromptExpired(id)).await;
        }
        decision
    }

    async fn verify(
        self: Arc<Self>,
        session: SessionId,
        identity: Identity,
        subject: TrustSubject,
    ) -> TrustOutcome {
        let Identity {
            protocol,
            host,
            port,
            key_type,
            fingerprint,
        } = identity;
        let known = self.lookup(protocol, host.clone(), port).await;
        let same_type = known.iter().find(|k| k.key_type == key_type);
        let reason = match same_type {
            Some(k) if k.fingerprint == fingerprint => return TrustOutcome::Trusted,
            Some(k) => TrustReason::Changed {
                previous_fingerprint: k.fingerprint.clone(),
            },
            None => TrustReason::Unknown {
                other_keys_known: !known.is_empty(),
            },
        };
        let changed = matches!(reason, TrustReason::Changed { .. });
        if changed {
            warn!(session = %session, protocol = %protocol, "server identity changed; asking the user");
        }
        match self.ask(session, subject, reason).await {
            TrustDecision::Reject => {
                info!(session = %session, "server identity rejected");
                if changed {
                    TrustOutcome::Changed
                } else {
                    TrustOutcome::Rejected
                }
            }
            TrustDecision::AcceptOnce => TrustOutcome::Trusted,
            TrustDecision::AcceptAndRemember => {
                self.remember(KnownHost {
                    protocol,
                    host,
                    port,
                    key_type,
                    fingerprint,
                    added_at: OffsetDateTime::now_utc(),
                })
                .await;
                TrustOutcome::Trusted
            }
        }
    }
}

/// [`TrustVerifier`] handle handed to the engines.
#[derive(Clone)]
pub struct TrustHandle(pub Arc<TrustService>);

impl TrustVerifier for TrustHandle {
    fn verify_ssh_host_key(&self, session: SessionId, key: SshHostKey) -> BoxFuture<'static, TrustOutcome> {
        let this = Arc::clone(&self.0);
        let identity = Identity {
            protocol: Protocol::Ssh,
            host: key.host.clone(),
            port: key.port,
            key_type: key.algorithm.clone(),
            fingerprint: key.fingerprint.clone(),
        };
        Box::pin(this.verify(session, identity, TrustSubject::SshHostKey(key)))
    }

    fn verify_rdp_certificate(
        &self,
        session: SessionId,
        certificate: RdpCertificate,
    ) -> BoxFuture<'static, TrustOutcome> {
        let this = Arc::clone(&self.0);
        let identity = Identity {
            protocol: Protocol::Rdp,
            host: certificate.host.clone(),
            port: certificate.port,
            key_type: RDP_KEY_TYPE.to_owned(),
            fingerprint: certificate.fingerprint.clone(),
        };
        Box::pin(this.verify(session, identity, TrustSubject::RdpCertificate(certificate)))
    }

    fn verify_tls_certificate(
        &self,
        session: SessionId,
        certificate: TlsCertificate,
    ) -> BoxFuture<'static, TrustOutcome> {
        let this = Arc::clone(&self.0);
        let identity = Identity {
            protocol: certificate.protocol,
            host: certificate.host.clone(),
            port: certificate.port,
            key_type: RDP_KEY_TYPE.to_owned(),
            fingerprint: certificate.fingerprint.clone(),
        };
        Box::pin(this.verify(session, identity, TrustSubject::TlsCertificate(certificate)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(fp: &str) -> SshHostKey {
        SshHostKey {
            host: "h.example.test".into(),
            port: 22,
            algorithm: "ssh-ed25519".into(),
            fingerprint: fp.into(),
        }
    }

    fn setup(timeout: Duration) -> (Arc<TrustService>, mpsc::Receiver<AppEvent>, Arc<Mutex<Store>>) {
        let store = Arc::new(Mutex::new(Store::open_in_memory().expect("store")));
        let (tx, rx) = mpsc::channel(16);
        (TrustService::new(Arc::clone(&store), tx, timeout), rx, store)
    }

    async fn answer(
        rx: &mut mpsc::Receiver<AppEvent>,
        service: &TrustService,
        decision: TrustDecision,
    ) -> TrustPrompt {
        let Some(AppEvent::TrustPrompt(prompt)) = rx.recv().await else {
            panic!("expected a prompt");
        };
        service.resolve(prompt.id, decision);
        prompt
    }

    #[tokio::test]
    async fn unknown_key_requires_a_decision_and_can_be_remembered() {
        let (service, mut rx, _store) = setup(Duration::from_secs(5));
        let verifier: Arc<dyn TrustVerifier> = Arc::new(TrustHandle(Arc::clone(&service)));
        let fut = verifier.verify_ssh_host_key(SessionId::new(), key("SHA256:a"));
        let task = tokio::spawn(fut);
        let prompt = answer(&mut rx, &service, TrustDecision::AcceptAndRemember).await;
        assert_eq!(
            prompt.reason,
            TrustReason::Unknown {
                other_keys_known: false
            }
        );
        assert_eq!(task.await.expect("join"), TrustOutcome::Trusted);

        // Now known: no prompt.
        let outcome = verifier
            .verify_ssh_host_key(SessionId::new(), key("SHA256:a"))
            .await;
        assert_eq!(outcome, TrustOutcome::Trusted);
        assert!(rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn accept_once_does_not_remember() {
        let (service, mut rx, store) = setup(Duration::from_secs(5));
        let verifier: Arc<dyn TrustVerifier> = Arc::new(TrustHandle(Arc::clone(&service)));
        let task = tokio::spawn(verifier.verify_ssh_host_key(SessionId::new(), key("SHA256:a")));
        answer(&mut rx, &service, TrustDecision::AcceptOnce).await;
        assert_eq!(task.await.expect("join"), TrustOutcome::Trusted);
        assert!(
            store
                .lock()
                .expect("lock")
                .list_known_hosts()
                .expect("list")
                .is_empty()
        );
    }

    #[tokio::test]
    async fn rejected_unknown_key() {
        let (service, mut rx, _store) = setup(Duration::from_secs(5));
        let verifier: Arc<dyn TrustVerifier> = Arc::new(TrustHandle(Arc::clone(&service)));
        let task = tokio::spawn(verifier.verify_ssh_host_key(SessionId::new(), key("SHA256:a")));
        answer(&mut rx, &service, TrustDecision::Reject).await;
        assert_eq!(task.await.expect("join"), TrustOutcome::Rejected);
    }

    #[tokio::test]
    async fn changed_key_is_blocked_unless_explicitly_replaced() {
        let (service, mut rx, store) = setup(Duration::from_secs(5));
        store
            .lock()
            .expect("lock")
            .upsert_known_host(&KnownHost {
                protocol: Protocol::Ssh,
                host: "h.example.test".into(),
                port: 22,
                key_type: "ssh-ed25519".into(),
                fingerprint: "SHA256:old".into(),
                added_at: OffsetDateTime::UNIX_EPOCH,
            })
            .expect("seed");
        let verifier: Arc<dyn TrustVerifier> = Arc::new(TrustHandle(Arc::clone(&service)));

        let task = tokio::spawn(verifier.verify_ssh_host_key(SessionId::new(), key("SHA256:new")));
        let prompt = answer(&mut rx, &service, TrustDecision::Reject).await;
        assert_eq!(
            prompt.reason,
            TrustReason::Changed {
                previous_fingerprint: "SHA256:old".into()
            }
        );
        assert_eq!(task.await.expect("join"), TrustOutcome::Changed);

        let task = tokio::spawn(verifier.verify_ssh_host_key(SessionId::new(), key("SHA256:new")));
        answer(&mut rx, &service, TrustDecision::AcceptAndRemember).await;
        assert_eq!(task.await.expect("join"), TrustOutcome::Trusted);
        let stored = store
            .lock()
            .expect("lock")
            .known_hosts_for(Protocol::Ssh, "h.example.test", 22)
            .expect("lookup");
        assert_eq!(stored.len(), 1);
        assert_eq!(stored[0].fingerprint, "SHA256:new");
    }

    #[tokio::test]
    async fn unanswered_prompt_times_out_as_rejection() {
        let (service, mut rx, _store) = setup(Duration::from_millis(50));
        let verifier: Arc<dyn TrustVerifier> = Arc::new(TrustHandle(Arc::clone(&service)));
        let outcome = verifier
            .verify_rdp_certificate(
                SessionId::new(),
                RdpCertificate {
                    host: "r.example.test".into(),
                    port: 3389,
                    gateway: false,
                    common_name: "r".into(),
                    subject: "CN=r".into(),
                    issuer: "CN=r".into(),
                    fingerprint: "sha256:aa".into(),
                    name_mismatch: false,
                },
            )
            .await;
        assert_eq!(outcome, TrustOutcome::Rejected);
        assert!(matches!(rx.recv().await, Some(AppEvent::TrustPrompt(_))));
        assert!(matches!(rx.recv().await, Some(AppEvent::TrustPromptExpired(_))));
        assert_eq!(service.pending_count(), 0);
    }

    fn tls(fp: &str) -> TlsCertificate {
        TlsCertificate {
            host: "f.example.test".into(),
            port: 21,
            protocol: Protocol::Ftp,
            common_name: "f".into(),
            subject: "CN=f".into(),
            issuer: "CN=f".into(),
            fingerprint: fp.into(),
            problem: protocol_api::TlsCertificateProblem::UnknownIssuer,
            name_mismatch: false,
        }
    }

    #[tokio::test]
    async fn unknown_tls_certificate_is_remembered_as_ftp_x509() {
        let (service, mut rx, store) = setup(Duration::from_secs(5));
        // An RDP certificate for the same host and port is a different identity.
        store
            .lock()
            .expect("lock")
            .upsert_known_host(&KnownHost {
                protocol: Protocol::Rdp,
                host: "f.example.test".into(),
                port: 21,
                key_type: RDP_KEY_TYPE.into(),
                fingerprint: "SHA256:aa".into(),
                added_at: OffsetDateTime::UNIX_EPOCH,
            })
            .expect("seed");
        let verifier: Arc<dyn TrustVerifier> = Arc::new(TrustHandle(Arc::clone(&service)));
        let task = tokio::spawn(verifier.verify_tls_certificate(SessionId::new(), tls("SHA256:aa")));
        let prompt = answer(&mut rx, &service, TrustDecision::AcceptAndRemember).await;
        assert_eq!(prompt.subject, TrustSubject::TlsCertificate(tls("SHA256:aa")));
        assert_eq!(
            prompt.reason,
            TrustReason::Unknown {
                other_keys_known: false
            }
        );
        assert_eq!(task.await.expect("join"), TrustOutcome::Trusted);
        let stored = store
            .lock()
            .expect("lock")
            .known_hosts_for(Protocol::Ftp, "f.example.test", 21)
            .expect("lookup");
        assert_eq!(stored.len(), 1);
        assert_eq!(stored[0].key_type, "x509");
        assert_eq!(stored[0].fingerprint, "SHA256:aa");

        // Now known: trusted without a prompt.
        let outcome = verifier
            .verify_tls_certificate(SessionId::new(), tls("SHA256:aa"))
            .await;
        assert_eq!(outcome, TrustOutcome::Trusted);
        assert!(rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn tls_accept_once_and_reject_do_not_remember() {
        let (service, mut rx, store) = setup(Duration::from_secs(5));
        let verifier: Arc<dyn TrustVerifier> = Arc::new(TrustHandle(Arc::clone(&service)));
        let task = tokio::spawn(verifier.verify_tls_certificate(SessionId::new(), tls("SHA256:aa")));
        answer(&mut rx, &service, TrustDecision::AcceptOnce).await;
        assert_eq!(task.await.expect("join"), TrustOutcome::Trusted);
        let task = tokio::spawn(verifier.verify_tls_certificate(SessionId::new(), tls("SHA256:aa")));
        answer(&mut rx, &service, TrustDecision::Reject).await;
        assert_eq!(task.await.expect("join"), TrustOutcome::Rejected);
        assert!(
            store
                .lock()
                .expect("lock")
                .list_known_hosts()
                .expect("list")
                .is_empty()
        );
    }

    #[tokio::test]
    async fn changed_tls_certificate_is_blocked_unless_replaced() {
        let (service, mut rx, store) = setup(Duration::from_secs(5));
        store
            .lock()
            .expect("lock")
            .upsert_known_host(&KnownHost {
                protocol: Protocol::Ftp,
                host: "f.example.test".into(),
                port: 21,
                key_type: RDP_KEY_TYPE.into(),
                fingerprint: "SHA256:old".into(),
                added_at: OffsetDateTime::UNIX_EPOCH,
            })
            .expect("seed");
        let verifier: Arc<dyn TrustVerifier> = Arc::new(TrustHandle(Arc::clone(&service)));

        let task = tokio::spawn(verifier.verify_tls_certificate(SessionId::new(), tls("SHA256:new")));
        let prompt = answer(&mut rx, &service, TrustDecision::Reject).await;
        assert_eq!(
            prompt.reason,
            TrustReason::Changed {
                previous_fingerprint: "SHA256:old".into()
            }
        );
        assert_eq!(task.await.expect("join"), TrustOutcome::Changed);

        let task = tokio::spawn(verifier.verify_tls_certificate(SessionId::new(), tls("SHA256:new")));
        answer(&mut rx, &service, TrustDecision::AcceptAndRemember).await;
        assert_eq!(task.await.expect("join"), TrustOutcome::Trusted);
        let stored = store
            .lock()
            .expect("lock")
            .known_hosts_for(Protocol::Ftp, "f.example.test", 21)
            .expect("lookup");
        assert_eq!(stored.len(), 1);
        assert_eq!(stored[0].fingerprint, "SHA256:new");
    }

    #[tokio::test]
    async fn other_key_types_are_reported() {
        let (service, mut rx, store) = setup(Duration::from_secs(5));
        store
            .lock()
            .expect("lock")
            .upsert_known_host(&KnownHost {
                protocol: Protocol::Ssh,
                host: "h.example.test".into(),
                port: 22,
                key_type: "ecdsa-sha2-nistp256".into(),
                fingerprint: "SHA256:x".into(),
                added_at: OffsetDateTime::UNIX_EPOCH,
            })
            .expect("seed");
        let verifier: Arc<dyn TrustVerifier> = Arc::new(TrustHandle(Arc::clone(&service)));
        let task = tokio::spawn(verifier.verify_ssh_host_key(SessionId::new(), key("SHA256:a")));
        let prompt = answer(&mut rx, &service, TrustDecision::Reject).await;
        assert_eq!(
            prompt.reason,
            TrustReason::Unknown {
                other_keys_known: true
            }
        );
        assert_eq!(task.await.expect("join"), TrustOutcome::Rejected);
    }
}
