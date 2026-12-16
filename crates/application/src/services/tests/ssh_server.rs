//! An in-process SSH server for the tests: it records the credentials it
//! receives and can serve SFTP.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use russh::keys::{Algorithm, PrivateKey};
use russh::server::{Auth, Msg, Session};
use russh::{Channel, ChannelId};
use tokio::net::TcpListener;

/// User names and passwords received, in order.
pub type Attempts = Arc<Mutex<Vec<(String, String)>>>;

struct Handler {
    attempts: Attempts,
    /// Serve the `sftp` subsystem from this in-memory tree.
    sftp: Option<super::sftp_server::Tree>,
    channels: HashMap<ChannelId, Channel<Msg>>,
}

impl russh::server::Handler for Handler {
    type Error = russh::Error;

    async fn auth_password(&mut self, user: &str, password: &str) -> Result<Auth, Self::Error> {
        if let Ok(mut attempts) = self.attempts.lock() {
            attempts.push((user.to_owned(), password.to_owned()));
        }
        Ok(if user == "tester" && password == "pw" {
            Auth::Accept
        } else {
            Auth::reject()
        })
    }

    async fn channel_open_session(
        &mut self,
        channel: Channel<Msg>,
        reply: russh::server::ChannelOpenHandle,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        if self.sftp.is_some() {
            self.channels.insert(channel.id(), channel);
        }
        reply.accept().await;
        Ok(())
    }

    async fn pty_request(
        &mut self,
        channel: ChannelId,
        _term: &str,
        _c: u32,
        _r: u32,
        _pw: u32,
        _ph: u32,
        _modes: &[(russh::Pty, u32)],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        session.channel_success(channel)?;
        Ok(())
    }

    async fn shell_request(&mut self, channel: ChannelId, session: &mut Session) -> Result<(), Self::Error> {
        session.channel_success(channel)?;
        session.data(channel, b"ready\r\n".to_vec())?;
        Ok(())
    }

    async fn subsystem_request(
        &mut self,
        channel: ChannelId,
        name: &str,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        match (self.channels.remove(&channel), &self.sftp) {
            (Some(stream), Some(tree)) if name == "sftp" => {
                session.channel_success(channel)?;
                russh_sftp::server::run(stream.into_stream(), super::sftp_server::Server::new(tree)).await;
            }
            _ => session.channel_failure(channel)?,
        }
        Ok(())
    }
}

pub async fn start() -> u16 {
    start_recording().await.0
}

/// Starts a server and returns its port and the attempts it records.
pub async fn start_recording() -> (u16, Attempts) {
    start_full(None).await
}

/// Starts a server that also serves SFTP from `tree`.
pub async fn start_with_sftp(tree: super::sftp_server::Tree) -> u16 {
    start_full(Some(tree)).await.0
}

async fn start_full(sftp: Option<super::sftp_server::Tree>) -> (u16, Attempts) {
    let attempts = Attempts::default();
    let recorded = Arc::clone(&attempts);
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let config = Arc::new(russh::server::Config {
        keys: vec![PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519).expect("key")],
        auth_rejection_time: std::time::Duration::from_millis(10),
        auth_rejection_time_initial: Some(std::time::Duration::ZERO),
        ..Default::default()
    });
    tokio::spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            let config = Arc::clone(&config);
            let handler = Handler {
                attempts: Arc::clone(&recorded),
                sftp: sftp.clone(),
                channels: HashMap::new(),
            };
            tokio::spawn(async move {
                if let Ok(session) = russh::server::run_stream(config, socket, handler).await {
                    let _ = session.await;
                }
            });
        }
    });
    (port, attempts)
}
