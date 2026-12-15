//! FTP connections and the [`RemoteFs`] of a files session.
//!
//! A session has two control connections to the same server address:
//! one for browsing, opened by the engine, and one for the transfer queue,
//! opened on the first transfer (FTP runs one data transfer per control
//! connection). Both log in with the same credentials and, with FTPS, the
//! same TLS configuration and certificate decision.

use std::future::Future;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use domain::{FailureKind, FtpOptions, SecretString, SessionFailure, SessionId};
use protocol_api::files::{
    FsError, Listing, PartFile, ProgressFn, RemoteEntry, RemoteFs, TransferProgress, check_remote_dir,
    entry_path, join_remote, new_entry_path, open_upload_source,
};
use protocol_api::{BoxFuture, TrustOutcome, TrustVerifier};
use suppaftp::list::ListParser;
use suppaftp::tokio::{AsyncRustlsConnector, AsyncRustlsFtpStream, AsyncRustlsStream, TransferStream};
use suppaftp::tokio_rustls::TlsConnector;
use suppaftp::types::FileType;
use suppaftp::{FtpError, Mode, Status};
use tokio::io::{AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

use crate::listing::{Entries, parse_pwd, read_listing};
use crate::tls::TlsSession;

type Stream = AsyncRustlsFtpStream;
type Transfer = TransferStream<AsyncRustlsStream>;

/// Time allowed for one browsing operation (commands and listing).
pub const OP_TIMEOUT: Duration = Duration::from_secs(60);
/// A transfer stops when no data moves for this long.
pub const IDLE_TIMEOUT: Duration = Duration::from_secs(60);
/// Transfer chunk size; memory use per transfer is bounded by it.
pub const CHUNK_SIZE: usize = 64 * 1024;
const QUIT_TIMEOUT: Duration = Duration::from_secs(5);

/// What a connection needs; kept for the life of the session (the
/// password is zeroized when the session ends).
pub(crate) struct Params {
    pub host: String,
    pub port: u16,
    pub username: String,
    pub password: SecretString,
    pub timeout: Duration,
    /// `None` for plain FTP.
    pub tls: Option<TlsSession>,
    pub start_dir: Option<String>,
}

/// Asks the user about a refused certificate (first connection only).
pub(crate) struct TrustCtx<'a> {
    pub verifier: &'a dyn TrustVerifier,
    pub session: SessionId,
}

fn fail(kind: FailureKind, message: &str) -> SessionFailure {
    SessionFailure::new(kind, message)
}

fn io_failure(err: &std::io::Error) -> SessionFailure {
    use std::io::ErrorKind;
    match err.kind() {
        ErrorKind::ConnectionRefused => fail(FailureKind::ConnectionRefused, ""),
        ErrorKind::TimedOut => fail(FailureKind::Timeout, ""),
        ErrorKind::ConnectionReset
        | ErrorKind::ConnectionAborted
        | ErrorKind::BrokenPipe
        | ErrorKind::UnexpectedEof => fail(FailureKind::Network, "the connection was closed by the server"),
        ErrorKind::HostUnreachable | ErrorKind::NetworkUnreachable => {
            fail(FailureKind::Network, "the host or network is unreachable")
        }
        _ => fail(FailureKind::Network, ""),
    }
}

/// Generic mapping of a connection-step error (server text never shown).
fn step_failure(err: &FtpError, refused: &str) -> SessionFailure {
    match err {
        FtpError::ConnectionError(io) => io_failure(io),
        FtpError::UnexpectedResponse(response) => fail(
            FailureKind::Protocol,
            &format!("{refused} (code {})", response.status.code()),
        ),
        FtpError::SecureError(_) => fail(FailureKind::Protocol, "the TLS handshake with the server failed"),
        _ => fail(FailureKind::Protocol, "the server sent an unexpected reply"),
    }
}

/// Resolves the host.
pub(crate) async fn resolve(
    host: &str,
    port: u16,
    timeout: Duration,
) -> Result<Vec<SocketAddr>, SessionFailure> {
    match tokio::time::timeout(timeout, tokio::net::lookup_host((host, port))).await {
        Ok(Ok(addrs)) => {
            let addrs: Vec<_> = addrs.collect();
            if addrs.is_empty() {
                Err(fail(FailureKind::Dns, ""))
            } else {
                Ok(addrs)
            }
        }
        Ok(Err(_)) => Err(fail(FailureKind::Dns, "")),
        Err(_) => Err(fail(FailureKind::Timeout, "name resolution timed out")),
    }
}

/// Opens a TCP connection to the first address that answers.
pub(crate) async fn connect_any(
    addrs: &[SocketAddr],
    timeout: Duration,
) -> Result<TcpStream, SessionFailure> {
    let mut last = fail(FailureKind::Network, "");
    for addr in addrs {
        match tokio::time::timeout(timeout, TcpStream::connect(addr)).await {
            Ok(Ok(stream)) => {
                let _ = stream.set_nodelay(true);
                return Ok(stream);
            }
            Ok(Err(err)) => last = io_failure(&err),
            Err(_) => last = fail(FailureKind::Timeout, "TCP connection timed out"),
        }
    }
    Err(last)
}

/// Refuses credentials FTP cannot send on one command line.
pub(crate) fn check_credentials(username: &str, password: &str) -> Result<(), SessionFailure> {
    if username.is_empty() || username.contains(['\r', '\n', '\0']) {
        return Err(fail(
            FailureKind::Credentials,
            "the user name is empty or contains a line break",
        ));
    }
    if FtpOptions::validate_password(password).is_err() {
        return Err(fail(
            FailureKind::Credentials,
            "the password contains a line break, which FTP cannot send",
        ));
    }
    Ok(())
}

async fn quit(stream: &mut Stream) {
    let _ = tokio::time::timeout(QUIT_TIMEOUT, stream.quit()).await;
}

/// Passive data connections, with the connect timeout.
fn passive_builder(
    timeout: Duration,
) -> impl Fn(SocketAddr) -> std::pin::Pin<Box<dyn Future<Output = suppaftp::FtpResult<TcpStream>> + Send + Sync>>
+ Send
+ Sync
+ 'static {
    move |addr| {
        Box::pin(async move {
            match tokio::time::timeout(timeout, TcpStream::connect(addr)).await {
                Ok(result) => result.map_err(FtpError::ConnectionError),
                Err(_) => Err(FtpError::ConnectionError(std::io::ErrorKind::TimedOut.into())),
            }
        })
    }
}

/// Greeting, TLS (and the trust decision), login and session setup on a
/// new TCP connection. Nothing but `AUTH TLS`, `PBSZ 0`, `PROT P` and
/// `QUIT` is sent before the certificate is trusted.
pub(crate) async fn handshake(
    params: &Params,
    tcp: TcpStream,
    trust: Option<TrustCtx<'_>>,
) -> Result<Conn, SessionFailure> {
    check_credentials(&params.username, params.password.expose())?;
    let timeout = params.timeout;
    let greeting = match tokio::time::timeout(timeout, Stream::connect_with_stream(tcp)).await {
        Ok(Ok(stream)) => stream,
        Ok(Err(err)) => return Err(step_failure(&err, "the server refused the connection")),
        Err(_) => return Err(fail(FailureKind::Timeout, "the server did not greet in time")),
    };
    let mut stream = greeting.passive_stream_builder(passive_builder(timeout));
    if let Some(tls) = &params.tls {
        let connector = AsyncRustlsConnector::from(TlsConnector::from(Arc::clone(&tls.config)));
        stream = match tokio::time::timeout(timeout, stream.into_secure(connector, &params.host)).await {
            Ok(Ok(stream)) => stream,
            // Never falls back to plain FTP (ADR 0022).
            Ok(Err(FtpError::UnexpectedResponse(response))) => {
                return Err(fail(
                    FailureKind::Protocol,
                    &format!(
                        "the server refused FTPS (AUTH TLS, code {}); this profile never falls back to plain FTP",
                        response.status.code()
                    ),
                ));
            }
            Ok(Err(err)) => return Err(step_failure(&err, "the server refused FTPS")),
            Err(_) => return Err(fail(FailureKind::Timeout, "the TLS handshake timed out")),
        };
        if let Some(unverified) = tls.take_unverified() {
            let outcome = match &trust {
                Some(trust) => {
                    let certificate = unverified.describe(&params.host, params.port);
                    trust
                        .verifier
                        .verify_tls_certificate(trust.session, certificate)
                        .await
                }
                None => TrustOutcome::Rejected,
            };
            match outcome {
                TrustOutcome::Trusted => tls.pin(unverified.fingerprint),
                TrustOutcome::Rejected => {
                    quit(&mut stream).await;
                    return Err(fail(
                        FailureKind::Certificate,
                        "the server certificate was not trusted",
                    ));
                }
                TrustOutcome::Changed => {
                    quit(&mut stream).await;
                    return Err(fail(
                        FailureKind::HostKeyChanged,
                        "the server certificate differs from the trusted certificate; connection refused",
                    ));
                }
            }
        }
    }
    let setup = async {
        if let Err(err) = stream
            .login(params.username.as_str(), params.password.expose())
            .await
        {
            return Err(match err {
                FtpError::UnexpectedResponse(response)
                    if matches!(
                        response.status,
                        Status::NotLoggedIn | Status::InvalidCredentials | Status::LoginNeedAccount
                    ) =>
                {
                    fail(
                        FailureKind::Authentication,
                        "the server refused the user name or password",
                    )
                }
                other => step_failure(&other, "the server refused the login"),
            });
        }
        stream
            .transfer_type(FileType::Binary)
            .await
            .map_err(|err| step_failure(&err, "the server refused binary transfers"))?;
        // Active mode is never used: it would open a local listener. EPSV
        // is probed once here: a refused data command must not switch modes.
        let mode = match stream
            .custom_command("EPSV", &[Status::ExtendedPassiveMode])
            .await
        {
            Err(err) if not_supported(&err) => Mode::Passive,
            Ok(_) | Err(FtpError::UnexpectedResponse(_)) => Mode::ExtendedPassive,
            Err(err) => return Err(step_failure(&err, "the server refused EPSV")),
        };
        stream.set_mode(mode);
        // PASV: connect to the control address, never the announced one.
        stream.set_passive_nat_workaround(true);
        let mlsd = match stream.feat().await {
            Ok(features) => features.keys().any(|key| key.trim().eq_ignore_ascii_case("MLST")),
            Err(FtpError::UnexpectedResponse(_)) => false,
            Err(err) => return Err(step_failure(&err, "the server refused FEAT")),
        };
        let pwd = stream
            .pwd()
            .await
            .map_err(|err| step_failure(&err, "the server refused PWD"))?;
        Ok((mlsd, parse_pwd(&pwd)))
    };
    let (mlsd, initial_dir) = match tokio::time::timeout(timeout, setup).await {
        Ok(Ok(setup)) => setup,
        Ok(Err(failure)) => return Err(failure),
        Err(_) => return Err(fail(FailureKind::Timeout, "the login timed out")),
    };
    Ok(Conn {
        stream,
        mlsd,
        initial_dir,
    })
}

/// A failed operation; `broken` when the connection state is unknown and
/// the connection must be dropped.
pub(crate) struct OpError {
    error: FsError,
    broken: bool,
}

impl From<FsError> for OpError {
    fn from(error: FsError) -> Self {
        Self { error, broken: false }
    }
}

fn broken(message: &str) -> OpError {
    OpError {
        error: FsError::Protocol(message.to_owned()),
        broken: true,
    }
}

fn ftp_err(err: FtpError) -> OpError {
    match err {
        FtpError::UnexpectedResponse(response) => {
            let code = response.status.code();
            let error = match response.status {
                Status::NotAvailable => {
                    return OpError {
                        error: FsError::NotConnected,
                        broken: true,
                    };
                }
                Status::FileUnavailable => FsError::NotFound,
                Status::NotLoggedIn | Status::StoringNeedAccount => FsError::PermissionDenied,
                Status::BadFilename => FsError::UnsafeName,
                Status::ExceededStorage | Status::RequestedActionNotTaken => {
                    FsError::Protocol("not enough space on the server".into())
                }
                _ => FsError::Protocol(format!("the server refused the command (code {code})")),
            };
            error.into()
        }
        // Refused by suppaftp before anything was sent (CR or LF).
        FtpError::ConnectionError(io) if io.kind() == std::io::ErrorKind::InvalidInput => {
            FsError::UnsafeName.into()
        }
        FtpError::ConnectionError(_) => broken("the connection to the server was lost"),
        FtpError::SecureError(_) => broken("TLS error on the connection to the server"),
        FtpError::BadResponse => broken("the server sent a malformed reply"),
        FtpError::InvalidAddress(_) => {
            FsError::Protocol("the server sent an invalid passive address".into()).into()
        }
        FtpError::DataConnectionAlreadyOpen => {
            FsError::Protocol("another transfer is running on this connection".into()).into()
        }
    }
}

/// Runs `fut` with a deadline; a timeout leaves the connection unusable.
async fn within<T>(limit: Duration, fut: impl Future<Output = Result<T, OpError>>) -> Result<T, OpError> {
    tokio::time::timeout(limit, fut)
        .await
        .unwrap_or_else(|_| Err(broken("the server did not answer in time")))
}

/// The server does not know the command (500, 501, 502 or 504).
fn not_supported(err: &FtpError) -> bool {
    matches!(
        err,
        FtpError::UnexpectedResponse(response) if matches!(
            response.status,
            Status::BadCommand | Status::BadArguments | Status::NotImplemented | Status::NotImplementedParameter
        )
    )
}

/// What `MLST` said about a path.
enum Lookup {
    Missing,
    Found(RemoteEntry),
    Unsupported,
}

/// A logged-in control connection.
pub(crate) struct Conn {
    stream: Stream,
    /// The server announced `MLST` (so `MLSD` and `MLST` are used).
    mlsd: bool,
    /// Directory after login (`None` if `PWD` was unusable).
    initial_dir: Option<String>,
}

impl Conn {
    async fn cwd(&mut self, path: &str) -> Result<(), OpError> {
        self.stream.cwd(path).await.map_err(ftp_err)
    }

    async fn pwd(&mut self) -> Result<String, OpError> {
        let raw = self.stream.pwd().await.map_err(ftp_err)?;
        parse_pwd(&raw).ok_or_else(|| {
            FsError::Protocol("the server reported a folder in an unsupported format".into()).into()
        })
    }

    /// Lists the current directory (bounded) and always finishes the
    /// data stream; the control reply decides whether the listing is whole.
    async fn read_current(&mut self) -> Result<Entries, OpError> {
        let command = if self.mlsd { "MLSD" } else { "LIST" };
        let (_, transfer): (_, Transfer) = self
            .stream
            .custom_data_command(command, &[Status::AboutToSend, Status::AlreadyOpen])
            .await
            .map_err(ftp_err)?;
        let mut reader = BufReader::new(transfer);
        let read = read_listing(&mut reader, self.mlsd).await;
        match (read, reader.into_inner().finish().await) {
            (Ok(entries), Ok(())) => Ok(entries),
            // Stopped early: the server may report the cut transfer.
            (Ok(entries), Err(FtpError::UnexpectedResponse(_))) if entries.truncated => Ok(entries),
            (_, Err(err)) => Err(ftp_err(err)),
            // The control connection is still in step: only this listing failed.
            (Err(_), Ok(())) => Err(FsError::Protocol("the listing could not be read".into()).into()),
        }
    }

    async fn read_dir(&mut self, path: &str) -> Result<Entries, OpError> {
        self.cwd(path).await?;
        self.read_current().await
    }

    async fn mlst(&mut self, path: &str) -> Result<Lookup, OpError> {
        match self.stream.mlst(Some(path)).await {
            Ok(line) => {
                let entry = ListParser::parse_mlst(&line).ok();
                Ok(Lookup::Found(RemoteEntry {
                    name: String::new(),
                    is_dir: entry.as_ref().is_some_and(|f| f.is_directory()),
                    is_symlink: entry.as_ref().is_some_and(|f| f.is_symlink()),
                    size: entry
                        .as_ref()
                        .map_or(0, |f| u64::try_from(f.size()).unwrap_or(u64::MAX)),
                    modified: None,
                }))
            }
            Err(FtpError::UnexpectedResponse(response)) if response.status == Status::FileUnavailable => {
                Ok(Lookup::Missing)
            }
            Err(err) if not_supported(&err) => Ok(Lookup::Unsupported),
            Err(err) => Err(ftp_err(err)),
        }
    }

    /// The entry `name` of `dir`, if it exists.
    async fn lookup(&mut self, dir: &str, name: &str) -> Result<Option<RemoteEntry>, OpError> {
        let path = join_remote(dir, name)?;
        if self.mlsd {
            match self.mlst(&path).await? {
                Lookup::Missing => return Ok(None),
                Lookup::Found(entry) => return Ok(Some(entry)),
                Lookup::Unsupported => {}
            }
        }
        let entries = self.read_dir(dir).await?;
        let truncated = entries.truncated;
        match entries.entries.into_iter().find(|e| e.name == name) {
            Some(entry) => Ok(Some(entry)),
            None if truncated => Err(FsError::Protocol(
                "the folder is too large to check whether the name is free".into(),
            )
            .into()),
            None => Ok(None),
        }
    }

    /// Refuses `name` in `dir` when it exists. Without `MLST` absence from
    /// the listing proves nothing (`LIST` often hides dot-files and skips
    /// lines it cannot parse), so the exact path is probed: `SIZE` and
    /// `MDTM` for a file, `CWD` for a folder. An unsure answer refuses.
    async fn ensure_free(&mut self, dir: &str, name: &str) -> Result<(), OpError> {
        let path = join_remote(dir, name)?;
        if self.mlsd {
            match self.mlst(&path).await? {
                Lookup::Missing => return Ok(()),
                Lookup::Found(_) => return Err(FsError::AlreadyExists.into()),
                Lookup::Unsupported => {}
            }
        }
        let listed = match self.lookup(dir, name).await {
            Ok(entry) => entry.is_some(),
            Err(err) if err.broken => return Err(err),
            Err(_) => false,
        };
        let size = self.probe(&format!("SIZE {path}"), Status::File).await?;
        let mdtm = self.probe(&format!("MDTM {path}"), Status::File).await?;
        let folder = self
            .probe(&format!("CWD {path}"), Status::RequestedFileActionOk)
            .await?;
        if folder == Some(true) {
            self.cwd(dir).await?;
        }
        if listed || [size, mdtm, folder].contains(&Some(true)) {
            return Err(FsError::AlreadyExists.into());
        }
        if folder == Some(false) && (size == Some(false) || mdtm == Some(false)) {
            return Ok(());
        }
        Err(FsError::Protocol("the server cannot confirm that the name is free".into()).into())
    }

    /// `Some(true)` when `command` gets `positive`, `Some(false)` on 550
    /// (no such file), `None` for any other reply.
    async fn probe(&mut self, command: &str, positive: Status) -> Result<Option<bool>, OpError> {
        match self.stream.custom_command(command, &[positive]).await {
            Ok(_) => Ok(Some(true)),
            Err(FtpError::UnexpectedResponse(response)) => {
                Ok((response.status == Status::FileUnavailable).then_some(false))
            }
            Err(err) => Err(ftp_err(err)),
        }
    }

    /// Size of a file, when the server tells it.
    async fn size(&mut self, path: &str) -> Result<Option<u64>, OpError> {
        match self.stream.size(path).await {
            Ok(size) => Ok(u64::try_from(size).ok()),
            Err(FtpError::UnexpectedResponse(_) | FtpError::BadResponse) => Ok(None),
            Err(err) => Err(ftp_err(err)),
        }
    }

    async fn retr(&mut self, path: &str) -> Result<Transfer, OpError> {
        self.stream.retr_as_stream(path).await.map_err(ftp_err)
    }

    async fn stor(&mut self, path: &str) -> Result<Transfer, OpError> {
        self.stream.put_with_stream(path).await.map_err(ftp_err)
    }
}

/// The FTP file system of a connected files session.
pub struct FtpFs {
    params: Arc<Params>,
    peer: SocketAddr,
    initial_dir: Option<String>,
    /// Shared with the cleanup task of a failed upload.
    browse: Arc<Mutex<Conn>>,
    transfer: Mutex<Option<Conn>>,
    /// Cancelled when the browsing connection is lost.
    closed: CancellationToken,
}

impl std::fmt::Debug for FtpFs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FtpFs").finish_non_exhaustive()
    }
}

fn transfer_failure(failure: &SessionFailure) -> FsError {
    FsError::Protocol(format!("the transfer connection failed: {failure}"))
}

impl FtpFs {
    pub(crate) fn new(
        params: Arc<Params>,
        peer: SocketAddr,
        mut conn: Conn,
        closed: CancellationToken,
    ) -> Self {
        let initial_dir = conn.initial_dir.take();
        Self {
            params,
            peer,
            initial_dir,
            browse: Arc::new(Mutex::new(conn)),
            transfer: Mutex::new(None),
            closed,
        }
    }

    fn check_open(&self) -> Result<(), FsError> {
        if self.closed.is_cancelled() {
            Err(FsError::NotConnected)
        } else {
            Ok(())
        }
    }

    /// Ends the session when the browsing connection broke.
    fn settle<T>(&self, result: Result<T, OpError>) -> Result<T, FsError> {
        result.map_err(|err| {
            if err.broken {
                self.closed.cancel();
            }
            err.error
        })
    }

    /// Sends `NOOP` when the browsing connection is idle; a failure ends
    /// the session.
    pub(crate) async fn keepalive(&self) {
        let Ok(mut conn) = self.browse.try_lock() else {
            return;
        };
        let alive = matches!(
            tokio::time::timeout(OP_TIMEOUT, conn.stream.noop()).await,
            Ok(Ok(()))
        );
        if !alive {
            self.closed.cancel();
        }
    }

    async fn home_impl(&self) -> Result<String, FsError> {
        self.check_open()?;
        let mut conn = self.browse.lock().await;
        if let Some(start) = &self.params.start_dir {
            let result = within(OP_TIMEOUT, async {
                conn.cwd(start).await?;
                conn.pwd().await
            })
            .await;
            match result {
                Ok(path) => return Ok(path),
                Err(err) if err.broken => return self.settle(Err(err)),
                // A missing start folder falls back to the login folder.
                Err(_) => {}
            }
        }
        match &self.initial_dir {
            Some(dir) => Ok(dir.clone()),
            None => Err(FsError::Protocol(
                "the server reported a folder in an unsupported format".into(),
            )),
        }
    }

    async fn list_impl(&self, path: &str) -> Result<Listing, FsError> {
        self.check_open()?;
        check_remote_dir(path)?;
        let mut conn = self.browse.lock().await;
        let result = within(OP_TIMEOUT, async {
            conn.cwd(path).await?;
            let canonical = conn.pwd().await?;
            let entries = conn.read_current().await?;
            Ok(Listing {
                path: canonical,
                entries: entries.entries,
                truncated: entries.truncated,
            })
        })
        .await;
        self.settle(result)
    }

    async fn create_dir_impl(&self, dir: &str, name: &str) -> Result<String, FsError> {
        self.check_open()?;
        let path = new_entry_path(dir, name)?;
        let mut conn = self.browse.lock().await;
        let result = within(OP_TIMEOUT, async {
            conn.ensure_free(dir, name).await?;
            match conn.stream.mkdir(&path).await {
                Ok(()) => Ok(path.clone()),
                Err(err) => {
                    let err = ftp_err(err);
                    if !err.broken && conn.lookup(dir, name).await?.is_some() {
                        return Err(FsError::AlreadyExists.into());
                    }
                    Err(err)
                }
            }
        })
        .await;
        self.settle(result)
    }

    async fn rename_impl(&self, dir: &str, from: &str, to: &str) -> Result<String, FsError> {
        self.check_open()?;
        let target = new_entry_path(dir, to)?;
        let source = entry_path(dir, from)?;
        if source == target {
            return Ok(target);
        }
        let mut conn = self.browse.lock().await;
        let result = within(OP_TIMEOUT, async {
            if conn.lookup(dir, from).await?.is_none() {
                return Err(FsError::NotFound.into());
            }
            conn.ensure_free(dir, to).await?;
            conn.stream.rename(&source, &target).await.map_err(ftp_err)?;
            Ok(target.clone())
        })
        .await;
        self.settle(result)
    }

    async fn remove_file_impl(&self, dir: &str, name: &str) -> Result<(), FsError> {
        self.check_open()?;
        let path = entry_path(dir, name)?;
        let mut conn = self.browse.lock().await;
        let result = within(OP_TIMEOUT, async {
            match conn.lookup(dir, name).await? {
                None => Err(FsError::NotFound.into()),
                Some(entry) if entry.is_dir && !entry.is_symlink => Err(FsError::WrongType.into()),
                Some(_) => conn.stream.rm(&path).await.map_err(ftp_err),
            }
        })
        .await;
        self.settle(result)
    }

    async fn remove_empty_dir_impl(&self, dir: &str, name: &str) -> Result<(), FsError> {
        self.check_open()?;
        let path = entry_path(dir, name)?;
        let mut conn = self.browse.lock().await;
        let result = within(OP_TIMEOUT, async {
            match conn.lookup(dir, name).await? {
                None => return Err(FsError::NotFound.into()),
                Some(entry) if !entry.is_dir || entry.is_symlink => return Err(FsError::WrongType.into()),
                Some(_) => {}
            }
            let entries = conn.read_dir(&path).await?;
            if entries.truncated || !entries.entries.is_empty() {
                return Err(FsError::NotEmpty.into());
            }
            // Some servers refuse to remove the working directory.
            conn.cwd(dir).await?;
            match conn.stream.rmdir(&path).await {
                Ok(()) => Ok(()),
                Err(err) => {
                    let err = ftp_err(err);
                    if !err.broken {
                        let entries = conn.read_dir(&path).await?;
                        if entries.truncated || !entries.entries.is_empty() {
                            return Err(FsError::NotEmpty.into());
                        }
                    }
                    Err(err)
                }
            }
        })
        .await;
        self.settle(result)
    }

    /// A live transfer connection: `idle` when it still answers, otherwise
    /// a new one. The caller owns it during the transfer and puts it back
    /// only when it is in step, so a dropped transfer leaves no half-used
    /// connection behind.
    async fn ready_transfer(&self, idle: Option<Conn>) -> Result<Conn, FsError> {
        if let Some(mut conn) = idle
            && matches!(
                tokio::time::timeout(OP_TIMEOUT, conn.stream.noop()).await,
                Ok(Ok(()))
            )
        {
            return Ok(conn);
        }
        let tcp = connect_any(&[self.peer], self.params.timeout)
            .await
            .map_err(|f| transfer_failure(&f))?;
        handshake(&self.params, tcp, None)
            .await
            .map_err(|f| transfer_failure(&f))
    }

    async fn download_impl(
        &self,
        remote_dir: &str,
        name: &str,
        local_dir: &Path,
        cancel: &CancellationToken,
        progress: ProgressFn<'_>,
    ) -> Result<PathBuf, FsError> {
        self.check_open()?;
        let remote = entry_path(remote_dir, name)?;
        let mut slot = self.transfer.lock().await;
        let mut conn = self.ready_transfer(slot.take()).await?;
        let result = download_on(&mut conn, &remote, name, local_dir, cancel, progress).await;
        if !result.as_ref().is_err_and(|err| err.broken) {
            *slot = Some(conn);
        }
        result.map_err(|err| err.error)
    }

    async fn upload_impl(
        &self,
        local: &Path,
        remote_dir: &str,
        cancel: &CancellationToken,
        progress: ProgressFn<'_>,
    ) -> Result<String, FsError> {
        self.check_open()?;
        let (name, remote, mut file, size) = open_upload_source(local, remote_dir).await?;
        let mut slot = self.transfer.lock().await;
        let mut conn = self.ready_transfer(slot.take()).await?;
        let total = Some(size);
        let mut stored = false;
        let result = upload_on(
            &mut conn,
            &mut file,
            remote_dir,
            name,
            &remote,
            total,
            cancel,
            progress,
            &mut stored,
        )
        .await;
        if !result.as_ref().is_err_and(|err| err.broken) {
            *slot = Some(conn);
        }
        drop(slot);
        let Err(err) = result else {
            return Ok(remote);
        };
        if stored {
            // Removes the partial file this upload created, in its own task:
            // it still runs when the queue drops this future.
            let browse = Arc::clone(&self.browse);
            let closed = self.closed.clone();
            let _ = tokio::spawn(async move {
                let Ok(mut conn) = tokio::time::timeout(OP_TIMEOUT, browse.lock()).await else {
                    return;
                };
                let removed = within(OP_TIMEOUT, async {
                    conn.stream.rm(&remote).await.map_err(ftp_err)
                })
                .await;
                if removed.is_err_and(|err| err.broken) {
                    closed.cancel();
                }
            })
            .await;
        }
        Err(err.error)
    }
}

async fn download_on(
    conn: &mut Conn,
    remote: &str,
    name: &str,
    local_dir: &Path,
    cancel: &CancellationToken,
    progress: ProgressFn<'_>,
) -> Result<PathBuf, OpError> {
    let total = within(OP_TIMEOUT, async {
        if conn.mlsd {
            match conn.mlst(remote).await? {
                Lookup::Missing => return Err(FsError::NotFound.into()),
                Lookup::Found(entry) if entry.is_dir => return Err(FsError::WrongType.into()),
                Lookup::Found(entry) => return Ok(Some(entry.size)),
                Lookup::Unsupported => {}
            }
        }
        conn.size(remote).await
    })
    .await?;
    // Claims the final name now; dropped without commit, it leaves no file.
    let (part, local) = PartFile::create(local_dir, name)?;
    let mut local = tokio::fs::File::from_std(local);
    let result = async {
        let mut transfer = within(OP_TIMEOUT, conn.retr(remote)).await?;
        let copied = async {
            let mut buf = vec![0u8; CHUNK_SIZE];
            let mut done = 0u64;
            loop {
                let read = tokio::select! {
                    () = cancel.cancelled() => return Err(FsError::Cancelled),
                    read = tokio::time::timeout(IDLE_TIMEOUT, transfer.read(&mut buf)) => read,
                };
                let n = match read {
                    Ok(Ok(n)) => n,
                    // A TLS data stream closed without close_notify: the
                    // control reply (`finish`) decides whether it is whole.
                    Ok(Err(err)) if err.kind() == std::io::ErrorKind::UnexpectedEof => 0,
                    Ok(Err(_)) => {
                        return Err(FsError::Protocol("the connection to the server was lost".into()));
                    }
                    Err(_) => return Err(FsError::Protocol("the server stopped sending data".into())),
                };
                if n == 0 {
                    return Ok(());
                }
                local.write_all(&buf[..n]).await.map_err(|e| FsError::local(&e))?;
                done += n as u64;
                progress(TransferProgress { done, total });
            }
        }
        .await;
        if let Err(error) = copied {
            // The data stream is abandoned: the connection is dropped.
            return Err(OpError { error, broken: true });
        }
        within(OP_TIMEOUT, async { transfer.finish().await.map_err(ftp_err) }).await?;
        local.flush().await.map_err(|e| FsError::local(&e))?;
        local.sync_all().await.map_err(|e| FsError::local(&e))?;
        Ok(())
    }
    .await;
    drop(local);
    result?;
    Ok(part.commit()?)
}

#[allow(clippy::too_many_arguments)] // one call site; the arguments are the transfer itself
async fn upload_on(
    conn: &mut Conn,
    file: &mut tokio::fs::File,
    remote_dir: &str,
    name: &str,
    remote: &str,
    total: Option<u64>,
    cancel: &CancellationToken,
    progress: ProgressFn<'_>,
    stored: &mut bool,
) -> Result<(), OpError> {
    // FTP has no exclusive create: checked first, so an existing file is
    // never overwritten (a file created meanwhile by someone else can be).
    within(OP_TIMEOUT, conn.ensure_free(remote_dir, name)).await?;
    let mut transfer = within(OP_TIMEOUT, conn.stor(remote)).await?;
    *stored = true;
    let copied = async {
        let mut buf = vec![0u8; CHUNK_SIZE];
        let mut done = 0u64;
        loop {
            if cancel.is_cancelled() {
                return Err(FsError::Cancelled);
            }
            let n = file.read(&mut buf).await.map_err(|e| FsError::local(&e))?;
            if n == 0 {
                return Ok(());
            }
            let written = tokio::select! {
                () = cancel.cancelled() => return Err(FsError::Cancelled),
                written = tokio::time::timeout(IDLE_TIMEOUT, transfer.write_all(&buf[..n])) => written,
            };
            match written {
                Ok(Ok(())) => {}
                Ok(Err(_)) => return Err(FsError::Protocol("the connection to the server was lost".into())),
                Err(_) => return Err(FsError::Protocol("the server stopped receiving data".into())),
            }
            done += n as u64;
            progress(TransferProgress { done, total });
        }
    }
    .await;
    if let Err(error) = copied {
        return Err(OpError { error, broken: true });
    }
    within(OP_TIMEOUT, async { transfer.finish().await.map_err(ftp_err) }).await
}

impl RemoteFs for FtpFs {
    fn home(&self) -> BoxFuture<'_, Result<String, FsError>> {
        Box::pin(self.home_impl())
    }

    fn list<'a>(&'a self, path: &'a str) -> BoxFuture<'a, Result<Listing, FsError>> {
        Box::pin(self.list_impl(path))
    }

    fn download<'a>(
        &'a self,
        remote_dir: &'a str,
        name: &'a str,
        local_dir: &'a Path,
        cancel: &'a CancellationToken,
        progress: ProgressFn<'a>,
    ) -> BoxFuture<'a, Result<PathBuf, FsError>> {
        Box::pin(self.download_impl(remote_dir, name, local_dir, cancel, progress))
    }

    fn upload<'a>(
        &'a self,
        local: &'a Path,
        remote_dir: &'a str,
        cancel: &'a CancellationToken,
        progress: ProgressFn<'a>,
    ) -> BoxFuture<'a, Result<String, FsError>> {
        Box::pin(self.upload_impl(local, remote_dir, cancel, progress))
    }

    fn create_dir<'a>(&'a self, dir: &'a str, name: &'a str) -> BoxFuture<'a, Result<String, FsError>> {
        Box::pin(self.create_dir_impl(dir, name))
    }

    fn rename<'a>(
        &'a self,
        dir: &'a str,
        from: &'a str,
        to: &'a str,
    ) -> BoxFuture<'a, Result<String, FsError>> {
        Box::pin(self.rename_impl(dir, from, to))
    }

    fn remove_file<'a>(&'a self, dir: &'a str, name: &'a str) -> BoxFuture<'a, Result<(), FsError>> {
        Box::pin(self.remove_file_impl(dir, name))
    }

    fn remove_empty_dir<'a>(&'a self, dir: &'a str, name: &'a str) -> BoxFuture<'a, Result<(), FsError>> {
        Box::pin(self.remove_empty_dir_impl(dir, name))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn credentials_with_line_breaks_are_refused() {
        assert!(check_credentials("user", "secret").is_ok());
        for (user, pass) in [
            ("user", "a\r\nPASS b"),
            ("user", "a\n"),
            ("us\r\ner", "x"),
            ("", "x"),
        ] {
            let failure = check_credentials(user, pass).expect_err("refused");
            assert_eq!(failure.kind, FailureKind::Credentials);
            assert!(!failure.message.contains(pass) || pass.is_empty());
        }
    }

    #[test]
    fn server_replies_never_reach_messages() {
        let response = suppaftp::types::Response {
            status: Status::FileUnavailable,
            body: b"550 /secret/path: no such file".to_vec(),
        };
        let err = ftp_err(FtpError::UnexpectedResponse(response));
        assert_eq!(err.error, FsError::NotFound);
        let response = suppaftp::types::Response {
            status: Status::BadSequence,
            body: b"503 /secret/path".to_vec(),
        };
        let err = ftp_err(FtpError::UnexpectedResponse(response));
        assert!(!err.error.to_string().contains("secret"));
        assert!(!err.broken);
        assert!(ftp_err(FtpError::BadResponse).broken);
    }
}
