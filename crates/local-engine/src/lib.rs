//! Local terminal sessions (ADR 0025): a program run on this computer in a
//! pseudo-terminal (`openpty` on Unix, ConPTY on Windows, both through
//! `alacritty_terminal::tty`), shown by the terminal engine like an SSH
//! shell.
//!
//! Each session has one dedicated thread that owns the PTY: it starts the
//! program, reads its output into the shared terminal, writes the input and
//! applies resizes. The engine task and the thread only exchange a small
//! [`Mailbox`]: output is never queued (it goes straight into the bounded
//! terminal state and the UI is told through the coalescing
//! [`RenderSignal`]), and input waiting for the PTY is bounded by
//! [`MAX_PENDING_INPUT`].
//!
//! The end of the program is a normal end of session (`Disconnected`); its
//! exit code is written in the terminal. An explicit close hangs the
//! program up: on Unix `SIGHUP` to its process group, then `SIGKILL` after
//! [`CLOSE_GRACE`]; on Windows the pseudo console is closed, which ends its
//! processes. The program is reaped and the thread ends before the engine
//! returns. Terminal contents and program arguments are never logged.

pub mod detect;

use std::collections::HashMap;
use std::io::{ErrorKind, Read, Write};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use alacritty_terminal::event::WindowSize;
use alacritty_terminal::tty::{self, ChildEvent, EventedPty, EventedReadWrite};
use domain::{FailureKind, LocalShell, SessionFailure, SessionStatus};
use polling::{Event, Events, PollMode, Poller};
use protocol_api::{
    BoxFuture, EngineCommand, EngineContext, EngineEvent, RenderSignal, SessionEngine, SharedTerminal,
};
use tokio::sync::{Notify, oneshot};
use tracing::{debug, info, warn};

/// Largest amount of input waiting for the PTY, in bytes. Input beyond it
/// is dropped (as for SSH when its write queue is full).
pub const MAX_PENDING_INPUT: usize = 1024 * 1024;
/// How long a closed program may take to exit after `SIGHUP` before it is
/// killed (Unix).
pub const CLOSE_GRACE: Duration = Duration::from_secs(1);
/// Longest wait for the PTY thread after a close. Closing a pseudo console
/// can block on Windows before 11 24H2; the thread is then left to end on
/// its own rather than hanging the close.
const ENDED_WAIT: Duration = Duration::from_secs(5);
/// Bytes read per read call.
const READ_CHUNK: usize = 64 * 1024;
/// Bytes read before the thread looks at its mailbox again.
const MAX_READ_PER_WAKE: usize = 1024 * 1024;
/// Poller key of child events (`PTY_CHILD_EVENT_TOKEN` of
/// `alacritty_terminal`, 1 on every platform; it sets the PTY's own key).
const CHILD_KEY: usize = 1;

/// What to run in a local terminal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalLaunch {
    /// Program.
    pub shell: LocalShell,
    /// Folder it starts in; the user's home folder when `None` (the
    /// application's if that is unknown).
    pub working_dir: Option<PathBuf>,
}

/// Local terminal engine: one program, started when the engine runs.
pub struct LocalEngine {
    launch: LocalLaunch,
    terminal: SharedTerminal,
    signal: Arc<RenderSignal>,
}

impl LocalEngine {
    /// Creates an engine that runs `launch` in `terminal`.
    pub fn new(launch: LocalLaunch, terminal: SharedTerminal, signal: Arc<RenderSignal>) -> Self {
        Self {
            launch,
            terminal,
            signal,
        }
    }
}

/// Requests and notices exchanged by the engine task and the PTY thread.
#[derive(Default)]
struct Mailbox {
    /// Input for the program (engine to thread).
    input: Vec<u8>,
    /// New size in cells (engine to thread, latest wins).
    size: Option<(u16, u16)>,
    /// Stop the program (engine to thread).
    close: bool,
    /// New title (thread to engine).
    title: Option<String>,
    /// The bell rang (thread to engine).
    bell: bool,
    /// New output to announce (thread to engine).
    output: bool,
}

struct Shared {
    mailbox: Mutex<Mailbox>,
    /// Wakes the thread.
    poller: Arc<Poller>,
    /// Wakes the engine task.
    engine: Notify,
}

impl Shared {
    fn mailbox(&self) -> MutexGuard<'_, Mailbox> {
        self.mailbox.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn wake_thread(&self) {
        if let Err(err) = self.poller.notify() {
            warn!(%err, "could not wake the local terminal thread");
        }
    }

    fn close(&self) {
        self.mailbox().close = true;
        self.wake_thread();
    }
}

/// Stops the program if the engine future is dropped before it ends.
struct CloseOnDrop(Arc<Shared>);

impl Drop for CloseOnDrop {
    fn drop(&mut self) {
        self.0.close();
    }
}

/// How the PTY thread ended.
enum Ended {
    /// The program exited by itself, with this code when it has one.
    Exited(Option<i32>),
    /// The session closed it.
    Closed,
}

fn failed(kind: FailureKind, message: &str) -> SessionStatus {
    SessionStatus::Failed(SessionFailure::new(kind, message))
}

/// PTY options for `launch`. WSL exists only on Windows.
fn pty_options(launch: &LocalLaunch) -> Result<tty::Options, SessionFailure> {
    let shell = match &launch.shell {
        LocalShell::Default => None,
        LocalShell::Program { program, args } => {
            let program = if cfg!(windows) {
                quote_program(program)
            } else {
                program.clone()
            };
            Some(tty::Shell::new(program, args.clone()))
        }
        LocalShell::Wsl { distribution } => {
            if !cfg!(windows) {
                return Err(SessionFailure::new(
                    FailureKind::Unsupported,
                    "WSL is only available on Windows",
                ));
            }
            // The name is validated (no option, no space): never an option
            // of wsl.exe.
            Some(tty::Shell::new(
                "wsl.exe".to_owned(),
                vec!["-d".to_owned(), distribution.clone()],
            ))
        }
    };
    let mut env = HashMap::new();
    if !cfg!(windows) {
        env.insert("TERM".to_owned(), "xterm-256color".to_owned());
        env.insert("COLORTERM".to_owned(), "truecolor".to_owned());
    }
    #[allow(unused_mut)] // Changed on Windows only.
    let mut options = tty::Options {
        shell,
        working_directory: launch.working_dir.clone().or_else(home_dir),
        env,
        ..tty::Options::default()
    };
    #[cfg(windows)]
    {
        // Arguments are a list: quote them as the C runtime expects.
        options.escape_args = true;
    }
    Ok(options)
}

/// Alacritty puts the program unquoted at the start of the Windows command
/// line: a path with a space would be split by `CreateProcessW` (and
/// `C:\Program.exe` tried first). Windows paths cannot contain `"`.
fn quote_program(program: &str) -> String {
    if program.contains(char::is_whitespace) && !program.starts_with('"') {
        format!("\"{program}\"")
    } else {
        program.to_owned()
    }
}

/// The user's home folder, where a terminal without a start folder opens
/// (Alacritty does not change folder, and the application's may be `/`).
fn home_dir() -> Option<PathBuf> {
    let var = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    std::env::var_os(var).filter(|v| !v.is_empty()).map(PathBuf::from)
}

impl SessionEngine for LocalEngine {
    fn run(self: Box<Self>, mut ctx: EngineContext) -> BoxFuture<'static, ()> {
        Box::pin(async move {
            if !ctx.status(SessionStatus::Connecting).await {
                return;
            }
            let options = match pty_options(&self.launch) {
                Ok(options) => options,
                Err(failure) => {
                    ctx.status(SessionStatus::Failed(failure)).await;
                    return;
                }
            };
            let poller = match Poller::new() {
                Ok(poller) => Arc::new(poller),
                Err(_) => {
                    ctx.status(failed(FailureKind::ResourceLimit, "could not create a poller"))
                        .await;
                    return;
                }
            };
            let shared = Arc::new(Shared {
                mailbox: Mutex::new(Mailbox::default()),
                poller,
                engine: Notify::new(),
            });
            let (started_tx, started_rx) = oneshot::channel::<Result<(), SessionFailure>>();
            let (ended_tx, mut ended_rx) = oneshot::channel::<Ended>();
            let spawned = {
                let shared = Arc::clone(&shared);
                let terminal = Arc::clone(&self.terminal);
                let signal = Arc::clone(&self.signal);
                let (cols, rows) = terminal.lock().unwrap_or_else(PoisonError::into_inner).size();
                std::thread::Builder::new()
                    .name("local-terminal".to_owned())
                    .spawn(move || {
                        let size = WindowSize {
                            num_lines: rows,
                            num_cols: cols,
                            cell_width: 0,
                            cell_height: 0,
                        };
                        // Blocking (fork/exec, CreateProcess): on this thread.
                        let pty = match tty::new(&options, size, 0) {
                            Ok(pty) => pty,
                            Err(err) => {
                                // The error text may name the program; only
                                // its kind is reported.
                                let message = format!("could not start the program ({})", err.kind());
                                let _ = started_tx
                                    .send(Err(SessionFailure::new(FailureKind::Unsupported, message)));
                                return;
                            }
                        };
                        let _ = started_tx.send(Ok(()));
                        let ended = Pump::new(pty, &shared, &terminal, &signal).run();
                        let _ = ended_tx.send(ended);
                    })
            };
            if spawned.is_err() {
                ctx.status(failed(FailureKind::ResourceLimit, "could not start a thread"))
                    .await;
                return;
            }
            // From here on, dropping this future stops the program.
            let _close = CloseOnDrop(Arc::clone(&shared));
            match started_rx.await {
                Ok(Ok(())) => {}
                Ok(Err(failure)) => {
                    ctx.status(SessionStatus::Failed(failure)).await;
                    return;
                }
                Err(_) => {
                    ctx.status(failed(FailureKind::Internal, "the terminal thread stopped"))
                        .await;
                    return;
                }
            }
            if !ctx.status(SessionStatus::Connected).await {
                shared.close();
                wait_ended(&mut ended_rx).await;
                return;
            }
            info!(session = %ctx.session_id, "local terminal started");

            let mut commands_open = true;
            loop {
                tokio::select! {
                    () = ctx.cancel.cancelled() => {
                        shared.close();
                        wait_ended(&mut ended_rx).await;
                        debug!(session = %ctx.session_id, "local terminal closed");
                        return;
                    }
                    ended = &mut ended_rx => {
                        forward_notices(&ctx, &shared, &self.signal).await;
                        let code = match ended {
                            Ok(Ended::Exited(code)) => code,
                            Ok(Ended::Closed) | Err(_) => None,
                        };
                        info!(session = %ctx.session_id, code, "local terminal program exited");
                        let notice = match code {
                            Some(code) => format!("\r\n[process exited with code {code}]\r\n"),
                            None => "\r\n[process ended]\r\n".to_owned(),
                        };
                        self.terminal
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .feed(notice.as_bytes());
                        if self.signal.mark() {
                            let _ = ctx.events.send(EngineEvent::OutputReady).await;
                        }
                        ctx.status(SessionStatus::Disconnected).await;
                        return;
                    }
                    () = shared.engine.notified() => forward_notices(&ctx, &shared, &self.signal).await,
                    command = ctx.commands.recv(), if commands_open => match command {
                        None => commands_open = false,
                        Some(EngineCommand::TerminalInput(bytes)) => {
                            // Typing scrolls the view back to live output.
                            self.terminal
                                .lock()
                                .unwrap_or_else(PoisonError::into_inner)
                                .scroll_to_bottom();
                            let queued = {
                                let mut mailbox = shared.mailbox();
                                let fits = mailbox.input.len() + bytes.len() <= MAX_PENDING_INPUT;
                                if fits {
                                    mailbox.input.extend_from_slice(&bytes);
                                }
                                fits
                            };
                            if queued {
                                shared.wake_thread();
                            } else {
                                warn!(session = %ctx.session_id, "local terminal input queue full; input dropped");
                            }
                        }
                        Some(EngineCommand::TerminalResize { cols, rows }) => {
                            let applied = self
                                .terminal
                                .lock()
                                .unwrap_or_else(PoisonError::into_inner)
                                .resize(cols, rows);
                            if let Some(size) = applied {
                                shared.mailbox().size = Some(size);
                                shared.wake_thread();
                                if self.signal.mark() {
                                    let _ = ctx.events.send(EngineEvent::OutputReady).await;
                                }
                            }
                        }
                        Some(EngineCommand::Rdp(_) | EngineCommand::RdpResize(_)) => {}
                    },
                }
            }
        })
    }
}

/// Sends the title, bell and output notices the thread left.
/// Waits, at most [`ENDED_WAIT`], for the PTY thread to stop after a close.
async fn wait_ended(ended: &mut oneshot::Receiver<Ended>) {
    if tokio::time::timeout(ENDED_WAIT, ended).await.is_err() {
        warn!("local terminal thread did not stop in time");
    }
}

async fn forward_notices(ctx: &EngineContext, shared: &Shared, signal: &RenderSignal) {
    let (title, bell, output) = {
        let mut mailbox = shared.mailbox();
        (
            mailbox.title.take(),
            std::mem::take(&mut mailbox.bell),
            std::mem::take(&mut mailbox.output),
        )
    };
    if let Some(title) = title {
        let _ = ctx.events.send(EngineEvent::TitleChanged(title)).await;
    }
    if bell {
        let _ = ctx.events.send(EngineEvent::Bell).await;
    }
    // `output` is set only when the thread marked a clean signal; a resize
    // may have announced it since.
    if output && signal.is_dirty() {
        let _ = ctx.events.send(EngineEvent::OutputReady).await;
    }
}

/// The PTY thread: owns the PTY and the program.
struct Pump<'a> {
    pty: tty::Pty,
    shared: &'a Shared,
    terminal: &'a SharedTerminal,
    signal: &'a RenderSignal,
    events: Events,
    buf: Vec<u8>,
    /// Input not yet accepted by the PTY (bounded, see `queue`).
    pending: Vec<u8>,
    /// Interest registered for the PTY.
    interest: (bool, bool),
    /// The PTY still delivers output.
    readable: bool,
}

impl<'a> Pump<'a> {
    fn new(
        pty: tty::Pty,
        shared: &'a Shared,
        terminal: &'a SharedTerminal,
        signal: &'a RenderSignal,
    ) -> Self {
        Self {
            pty,
            shared,
            terminal,
            signal,
            events: Events::new(),
            buf: vec![0; READ_CHUNK],
            pending: Vec::new(),
            interest: (true, false),
            readable: true,
        }
    }

    fn run(mut self) -> Ended {
        let poller = Arc::clone(&self.shared.poller);
        // SAFETY: the sources registered are owned by `self.pty`, which
        // outlives the registration: `finish` deregisters them before the
        // PTY is dropped.
        let registered = unsafe { self.pty.register(&poller, Event::readable(0), PollMode::Level) };
        let ended = match registered {
            Ok(()) => self.pump(&poller),
            Err(err) => {
                warn!(%err, "could not watch the local terminal");
                self.terminate(&poller);
                Ended::Closed
            }
        };
        let _ = self.pty.deregister(&poller);
        // Dropping the PTY hangs up and reaps the program (alacritty).
        // shortcut: once the program was reaped by `child_exit`, that drop
        // still sends SIGHUP to its PID; a PID reused in between (a few
        // microseconds on this thread) would get it. Dependency limit, see
        // ADR 0025.
        ended
    }

    fn pump(&mut self, poller: &Arc<Poller>) -> Ended {
        loop {
            self.events.clear();
            if let Err(err) = poller.wait(&mut self.events, None)
                && err.kind() != ErrorKind::Interrupted
            {
                warn!(%err, "local terminal poll failed");
                self.terminate(poller);
                return Ended::Closed;
            }
            let (close, size) = {
                let mut mailbox = self.shared.mailbox();
                let input = std::mem::take(&mut mailbox.input);
                self.queue(&input);
                (mailbox.close, mailbox.size.take())
            };
            if close {
                self.terminate(poller);
                return Ended::Closed;
            }
            if let Some((cols, rows)) = size {
                self.resize(cols, rows);
            }
            let child_event = self.events.iter().any(|e| e.key == CHILD_KEY);
            if self.readable {
                self.read_output(MAX_READ_PER_WAKE);
            }
            if child_event && let Some(code) = self.child_exit() {
                // Output written just before the exit is still shown.
                if self.readable {
                    self.read_output(MAX_READ_PER_WAKE);
                }
                return Ended::Exited(code);
            }
            self.write_input();
            self.update_interest(poller);
        }
    }

    /// Adds input for the program, within [`MAX_PENDING_INPUT`].
    fn queue(&mut self, bytes: &[u8]) {
        if self.pending.len() + bytes.len() <= MAX_PENDING_INPUT {
            self.pending.extend_from_slice(bytes);
        } else {
            warn!("local terminal input queue full; input dropped");
        }
    }

    /// Reads available output into the terminal, at most `limit` bytes.
    fn read_output(&mut self, limit: usize) {
        let mut total = 0;
        while total < limit {
            match self.pty.reader().read(&mut self.buf) {
                // ConPTY's reader returns 0 when no data is ready yet.
                Ok(0) if cfg!(windows) => return,
                Ok(0) => {
                    self.readable = false;
                    return;
                }
                Ok(n) => {
                    total += n;
                    let effects = self
                        .terminal
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .feed(&self.buf[..n]);
                    let responses = effects.responses;
                    let output = self.signal.mark();
                    {
                        let mut mailbox = self.shared.mailbox();
                        if effects.title.is_some() {
                            mailbox.title = effects.title;
                        }
                        mailbox.bell |= effects.bell;
                        mailbox.output |= output;
                    }
                    self.queue(&responses);
                    self.shared.engine.notify_one();
                }
                Err(err) if err.kind() == ErrorKind::WouldBlock => return,
                Err(err) if err.kind() == ErrorKind::Interrupted => {}
                // EIO on Linux once every holder of the terminal is gone.
                Err(_) => {
                    self.readable = false;
                    return;
                }
            }
        }
    }

    /// Writes as much pending input as the PTY accepts.
    fn write_input(&mut self) {
        while !self.pending.is_empty() {
            match self.pty.writer().write(&self.pending) {
                Ok(0) => return,
                Ok(n) => {
                    self.pending.drain(..n);
                }
                Err(err) if err.kind() == ErrorKind::WouldBlock => return,
                Err(err) if err.kind() == ErrorKind::Interrupted => {}
                Err(_) => {
                    // The program no longer reads: its input is lost.
                    self.pending.clear();
                    return;
                }
            }
        }
    }

    /// Watches readability while output can come, writability while input
    /// waits (level-triggered: an interest left on would spin).
    fn update_interest(&mut self, poller: &Arc<Poller>) {
        let interest = (self.readable, !self.pending.is_empty());
        if interest != self.interest {
            self.interest = interest;
            let event = Event::new(0, interest.0, interest.1);
            if let Err(err) = self.pty.reregister(poller, event, PollMode::Level) {
                warn!(%err, "could not watch the local terminal");
            }
        }
    }

    /// The exit code once the program has exited (`Some(None)`: no code,
    /// e.g. ended by a signal).
    fn child_exit(&mut self) -> Option<Option<i32>> {
        match self.pty.next_child_event()? {
            ChildEvent::Exited(status) => Some(status.and_then(|s| s.code())),
        }
    }

    #[cfg(unix)]
    fn resize(&mut self, cols: u16, rows: u16) {
        use std::os::fd::AsRawFd;
        // `alacritty_terminal`'s own resize ends the process on failure.
        let size = libc::winsize {
            ws_row: rows,
            ws_col: cols,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        // SAFETY: the descriptor is the PTY master, open while `self.pty`
        // lives; `size` is a valid `winsize` that outlives the call.
        let result = unsafe { libc::ioctl(self.pty.file().as_raw_fd(), libc::TIOCSWINSZ, &size) };
        if result < 0 {
            warn!("could not resize the local terminal");
        }
    }

    #[cfg(windows)]
    fn resize(&mut self, cols: u16, rows: u16) {
        use alacritty_terminal::event::OnResize;
        self.pty.on_resize(WindowSize {
            num_lines: rows,
            num_cols: cols,
            cell_width: 0,
            cell_height: 0,
        });
    }

    /// Ends the program before the PTY is dropped (Unix: hang-up, then a
    /// kill after [`CLOSE_GRACE`]). On Windows, dropping the PTY closes the
    /// pseudo console, which ends its processes (see the Windows version).
    #[cfg(unix)]
    fn terminate(&mut self, poller: &Arc<Poller>) {
        use std::time::Instant;
        // Input for a program being closed is dropped; pending input would
        // keep the PTY's writable interest on and spin the wait below.
        self.pending.clear();
        let Ok(pid) = i32::try_from(self.pty.child().id()) else {
            return;
        };
        signal_group(pid, libc::SIGHUP);
        let deadline = Instant::now() + CLOSE_GRACE;
        loop {
            // Output is read and dropped, so that a program blocked on a
            // full terminal can exit.
            if self.readable {
                self.drain_output();
            }
            if self.child_exit().is_some() {
                return;
            }
            self.update_interest(poller);
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            self.events.clear();
            let _ = poller.wait(&mut self.events, Some(deadline - now));
        }
        debug!("local terminal program ignored the hang-up; killing it");
        signal_group(pid, libc::SIGKILL);
    }

    /// Empties the output buffer so that closing the pseudo console, which
    /// waits for its output to be read on older Windows, does not block.
    #[cfg(windows)]
    fn terminate(&mut self, _poller: &Arc<Poller>) {
        self.pending.clear();
        self.drain_output();
    }

    fn drain_output(&mut self) {
        let mut total = 0;
        while total < MAX_READ_PER_WAKE {
            match self.pty.reader().read(&mut self.buf) {
                Ok(0) if cfg!(windows) => return,
                Ok(0) => {
                    self.readable = false;
                    return;
                }
                Ok(n) => total += n,
                Err(err) if err.kind() == ErrorKind::Interrupted => {}
                Err(err) if err.kind() == ErrorKind::WouldBlock => return,
                Err(_) => {
                    self.readable = false;
                    return;
                }
            }
        }
    }
}

/// Sends `signal` to the process group of the program `pid`.
#[cfg(unix)]
fn signal_group(pid: i32, signal: libc::c_int) {
    // SAFETY: `kill` only sends a signal. `alacritty_terminal` makes the
    // program a session and process group leader (`setsid`), and it is not
    // reaped yet, so `-pid` cannot name another group.
    let _ = unsafe { libc::kill(-pid, signal) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wsl_is_refused_outside_windows() {
        let launch = LocalLaunch {
            shell: LocalShell::Wsl {
                distribution: "Ubuntu".into(),
            },
            working_dir: None,
        };
        let result = pty_options(&launch);
        if cfg!(windows) {
            let shell = result.expect("options").shell.expect("shell");
            assert_eq!(
                shell,
                tty::Shell::new("wsl.exe".into(), vec!["-d".into(), "Ubuntu".into()])
            );
        } else {
            assert_eq!(result.expect_err("refused").kind, FailureKind::Unsupported);
        }
    }

    #[test]
    fn windows_programs_with_a_space_are_quoted() {
        assert_eq!(
            quote_program(r"C:\Program Files\PowerShell\7\pwsh.exe"),
            r#""C:\Program Files\PowerShell\7\pwsh.exe""#
        );
        assert_eq!(quote_program("cmd.exe"), "cmd.exe");
        assert_eq!(quote_program(r#""C:\a b\x.exe""#), r#""C:\a b\x.exe""#);
    }

    #[test]
    fn programs_run_without_a_shell_in_between() {
        let launch = LocalLaunch {
            shell: LocalShell::Program {
                program: "/bin/sh".into(),
                args: vec!["-c".into(), "echo a; echo b".into()],
            },
            working_dir: Some(PathBuf::from("/tmp")),
        };
        let options = pty_options(&launch).expect("options");
        assert_eq!(
            options.shell,
            Some(tty::Shell::new(
                "/bin/sh".into(),
                vec!["-c".into(), "echo a; echo b".into()]
            ))
        );
        assert_eq!(options.working_directory, Some(PathBuf::from("/tmp")));
        let default = pty_options(&LocalLaunch {
            shell: LocalShell::Default,
            working_dir: None,
        })
        .expect("options");
        assert_eq!(default.shell, None);
        // Without a start folder: the home folder.
        assert_eq!(default.working_directory, home_dir());
    }
}
