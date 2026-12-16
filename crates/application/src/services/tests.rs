mod catalog;
mod connect;
mod files;
mod ftp;
mod local;
mod sftp_server;
mod ssh_server;

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use credentials::MemoryStore;
use domain::{FailureKind, RdpOptions, SshOptions};

use super::*;
use crate::trust::{TrustReason, TrustSubject};

const WAIT: Duration = Duration::from_secs(10);

fn services_with(credentials: Arc<dyn CredentialStore>) -> (Services, EventStreams, tempfile::TempDir) {
    let dir = tempfile::tempdir().expect("tempdir");
    let paths = AppPaths {
        freerdp_dir: dir.path().join("freerdp"),
        downloads_dir: dir.path().join("downloads"),
    };
    let (services, streams) = Services::new(
        &AppConfig::default(),
        Store::open_in_memory().expect("store"),
        credentials,
        paths,
        Handle::current(),
    );
    (services, streams, dir)
}

fn services() -> (Services, EventStreams, Arc<MemoryStore>, tempfile::TempDir) {
    let creds = Arc::new(MemoryStore::default());
    let (s, e, d) = services_with(Arc::clone(&creds) as Arc<dyn CredentialStore>);
    (s, e, creds, d)
}

fn ssh_draft(port: u16) -> ProfileDraft {
    ProfileDraft {
        name: "Local SSH".into(),
        host: "127.0.0.1".into(),
        port,
        username: "tester".into(),
        group_id: None,
        tags: vec![],
        options: ConnectionOptions::Ssh(SshOptions {
            connect_timeout_secs: 5,
            keepalive_interval_secs: 0,
            ..SshOptions::default()
        }),
    }
}

async fn next_status(
    events: &mut EventStreams,
    id: SessionId,
    pred: impl Fn(&SessionStatus) -> bool,
) -> SessionStatus {
    tokio::time::timeout(WAIT, async {
        loop {
            match events.sessions.recv().await {
                Some(SessionEvent::StatusChanged { id: got, status }) if got == id && pred(&status) => {
                    return status;
                }
                Some(_) => {}
                None => panic!("closed"),
            }
        }
    })
    .await
    .expect("status in time")
}

/// Answers the host key prompt of the first connection to a test server.
async fn trust_server(services: &Services, events: &mut EventStreams) {
    let event = tokio::time::timeout(WAIT, events.app.recv())
        .await
        .expect("prompt in time")
        .expect("event");
    let AppEvent::TrustPrompt(prompt) = event else {
        panic!("expected a trust prompt, got {event:?}");
    };
    services.resolve_prompt(prompt.id, TrustDecision::AcceptAndRemember);
}

async fn next_app_event(events: &mut EventStreams) -> AppEvent {
    tokio::time::timeout(WAIT, events.app.recv())
        .await
        .expect("event in time")
        .expect("event")
}

async fn next_failure(events: &mut EventStreams, id: SessionId) -> SessionFailure {
    match next_status(events, id, |s| matches!(s, SessionStatus::Failed(_))).await {
        SessionStatus::Failed(failure) => failure,
        _ => unreachable!(),
    }
}

fn typed(username: Option<&str>, secret: &str, remember: bool) -> ConnectCredentials {
    ConnectCredentials {
        username: username.map(str::to_owned),
        secret: Some(SecretString::from(secret)),
        remember,
    }
}

fn saved_password(creds: &MemoryStore, id: ProfileId) -> Option<String> {
    creds
        .get(CredentialKey::password(id))
        .expect("get")
        .map(|s| s.expose().to_owned())
}
