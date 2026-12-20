//! Scripted mock engine for tests (enabled with the `testing` feature).

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use domain::{FailureKind, SessionFailure, SessionStatus};
use protocol_api::{
    BoxFuture, DisplaySize, EngineCommand, EngineContext, EngineEvent, EngineFactory, FileNotice,
    FileProgress, RdpInput, RemoteFilesSummary, RenderSignal, SessionEngine, SessionSurface,
};
use terminal_engine::TerminalEmulator;

/// Behaviour of a mock engine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MockBehavior {
    /// Connects, then echoes terminal input until cancelled. The input
    /// `exit` makes the "server" close the session. Local clipboard text is
    /// echoed as remote clipboard text.
    Echo,
    /// Fails during authentication.
    FailAuth,
    /// Panics after connecting.
    Panic,
    /// Returns immediately without reporting anything.
    Vanish,
    /// Ignores cancellation for a long time (tests stop timeouts).
    Hang,
}

/// Shared counters observed by tests.
#[derive(Debug, Default)]
pub struct MockStats {
    /// Engines created.
    pub created: AtomicUsize,
    /// Engines currently running.
    pub running: AtomicUsize,
    /// Keyboard and mouse input received, in order (clipboard and file
    /// commands are answered instead of recorded).
    pub rdp_inputs: Mutex<Vec<RdpInput>>,
    /// Remote desktop sizes requested, in order.
    pub resizes: Mutex<Vec<DisplaySize>>,
}

/// Factory producing [`MockEngine`]s.
pub struct MockFactory {
    behavior: Mutex<MockBehavior>,
    /// Counters.
    pub stats: Arc<MockStats>,
    terminal: Arc<Mutex<TerminalEmulator>>,
    signal: Arc<RenderSignal>,
}

impl MockFactory {
    /// Creates a factory.
    pub fn new(behavior: MockBehavior) -> Arc<Self> {
        Arc::new(Self {
            behavior: Mutex::new(behavior),
            stats: Arc::new(MockStats::default()),
            terminal: Arc::new(Mutex::new(TerminalEmulator::new(80, 24, 100))),
            signal: Arc::new(RenderSignal::default()),
        })
    }

    /// Changes the behaviour of engines created afterwards.
    pub fn set_behavior(&self, behavior: MockBehavior) {
        if let Ok(mut b) = self.behavior.lock() {
            *b = behavior;
        }
    }

    /// Surface shared with the engines.
    pub fn surface(&self) -> SessionSurface {
        SessionSurface::Terminal {
            terminal: Arc::clone(&self.terminal),
            signal: Arc::clone(&self.signal),
            channels: None,
        }
    }
}

impl EngineFactory for MockFactory {
    fn create(&self) -> BoxFuture<'static, Result<Box<dyn SessionEngine>, SessionFailure>> {
        let behavior = self
            .behavior
            .lock()
            .map(|b| b.clone())
            .unwrap_or(MockBehavior::Echo);
        self.stats.created.fetch_add(1, Ordering::SeqCst);
        let engine = MockEngine {
            behavior,
            stats: Arc::clone(&self.stats),
            terminal: Arc::clone(&self.terminal),
            signal: Arc::clone(&self.signal),
        };
        Box::pin(async move { Ok(Box::new(engine) as Box<dyn SessionEngine>) })
    }
}

/// A scripted engine.
pub struct MockEngine {
    behavior: MockBehavior,
    stats: Arc<MockStats>,
    terminal: Arc<Mutex<TerminalEmulator>>,
    signal: Arc<RenderSignal>,
}

struct RunningGuard(Arc<MockStats>);

impl Drop for RunningGuard {
    fn drop(&mut self) {
        self.0.running.fetch_sub(1, Ordering::SeqCst);
    }
}

impl SessionEngine for MockEngine {
    fn run(self: Box<Self>, mut ctx: EngineContext) -> BoxFuture<'static, ()> {
        Box::pin(async move {
            self.stats.running.fetch_add(1, Ordering::SeqCst);
            let _guard = RunningGuard(Arc::clone(&self.stats));
            match self.behavior {
                MockBehavior::Vanish => return,
                MockBehavior::Hang => {
                    tokio::time::sleep(std::time::Duration::from_secs(3600)).await;
                    return;
                }
                _ => {}
            }
            for status in [
                SessionStatus::Resolving,
                SessionStatus::Connecting,
                SessionStatus::Authenticating,
            ] {
                if !ctx.status(status).await {
                    return;
                }
            }
            if self.behavior == MockBehavior::FailAuth {
                ctx.status(SessionStatus::Failed(SessionFailure::new(
                    FailureKind::Authentication,
                    "permission denied",
                )))
                .await;
                return;
            }
            if !ctx.status(SessionStatus::Connected).await {
                return;
            }
            if self.behavior == MockBehavior::Panic {
                panic!("mock engine panic");
            }
            let _ = ctx.events.send(EngineEvent::ClipboardSharing(true)).await;
            let _ = ctx.events.send(EngineEvent::FileClipboard(true)).await;
            loop {
                tokio::select! {
                    () = ctx.cancel.cancelled() => return,
                    command = ctx.commands.recv() => match command {
                        None => return,
                        Some(EngineCommand::TerminalInput(bytes)) => {
                            if bytes == b"exit" {
                                ctx.status(SessionStatus::Disconnected).await;
                                return;
                            }
                            if let Ok(mut term) = self.terminal.lock() {
                                term.feed(&bytes);
                            }
                            if self.signal.mark() {
                                let _ = ctx.events.send(EngineEvent::OutputReady).await;
                            }
                        }
                        Some(EngineCommand::TerminalResize { cols, rows }) => {
                            if let Ok(mut term) = self.terminal.lock() {
                                term.resize(cols, rows);
                            }
                        }
                        // Echoes clipboard text as if copied on the server.
                        Some(EngineCommand::Rdp(RdpInput::LocalClipboard(text))) => {
                            let _ = ctx.events.send(EngineEvent::RemoteClipboard(text)).await;
                        }
                        // Offered files appear on the "server" clipboard.
                        Some(EngineCommand::Rdp(RdpInput::LocalFiles(paths))) => {
                            let names = paths
                                .iter()
                                .filter_map(|p| p.file_name().and_then(|n| n.to_str()).map(str::to_owned))
                                .collect::<Vec<_>>();
                            let notice = FileNotice::Offered {
                                files: names.len(),
                                bytes: 0,
                            };
                            let _ = ctx.events.send(EngineEvent::FileNotice(notice)).await;
                            let summary = RemoteFilesSummary {
                                files: names.len(),
                                names,
                                total_bytes: Some(0),
                            };
                            let _ = ctx.events.send(EngineEvent::RemoteFiles(Some(summary))).await;
                        }
                        // "Saves" the files into the folder itself.
                        Some(EngineCommand::Rdp(RdpInput::SaveRemoteFiles(folder))) => {
                            let progress = FileProgress {
                                files_done: 0,
                                files_total: 1,
                                bytes_done: 0,
                                bytes_total: 1,
                            };
                            let _ = ctx.events.send(EngineEvent::FileProgress(Some(progress))).await;
                            let _ = ctx.events.send(EngineEvent::FileProgress(None)).await;
                            let notice = FileNotice::Saved {
                                saved: vec![folder],
                                files: 1,
                                bytes: 1,
                            };
                            let _ = ctx.events.send(EngineEvent::FileNotice(notice)).await;
                        }
                        Some(EngineCommand::Rdp(input)) => {
                            if let Ok(mut inputs) = self.stats.rdp_inputs.lock() {
                                inputs.push(input);
                            }
                        }
                        Some(EngineCommand::RdpResize(size)) => {
                            if let Ok(mut resizes) = self.stats.resizes.lock() {
                                resizes.push(size);
                            }
                        }
                    }
                }
            }
        })
    }
}
