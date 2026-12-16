//! Runs real programs in a local terminal (Unix only: ConPTY and WSL need
//! Windows).
#![cfg(unix)]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use domain::{LocalShell, SessionId, SessionStatus};
use local_engine::{LocalEngine, LocalLaunch};
use protocol_api::{EngineCommand, EngineContext, EngineEvent, RenderSignal, SessionEngine, SharedTerminal};
use terminal_engine::TerminalEmulator;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

struct Running {
    terminal: SharedTerminal,
    events: mpsc::Receiver<EngineEvent>,
    commands: mpsc::Sender<EngineCommand>,
    cancel: CancellationToken,
    task: tokio::task::JoinHandle<()>,
}

fn start(script: &str) -> Running {
    let terminal: SharedTerminal = Arc::new(Mutex::new(TerminalEmulator::new(80, 24, 100)));
    let engine = LocalEngine::new(
        LocalLaunch {
            shell: LocalShell::Program {
                program: "/bin/sh".into(),
                args: vec!["-c".into(), script.into()],
            },
            working_dir: None,
        },
        Arc::clone(&terminal),
        Arc::new(RenderSignal::default()),
    );
    let (event_tx, events) = mpsc::channel(64);
    let (commands, command_rx) = mpsc::channel(64);
    let cancel = CancellationToken::new();
    let ctx = EngineContext {
        session_id: SessionId::new(),
        events: event_tx,
        commands: command_rx,
        cancel: cancel.clone(),
    };
    let task = tokio::spawn(Box::new(engine).run(ctx));
    Running {
        terminal,
        events,
        commands,
        cancel,
        task,
    }
}

fn screen(terminal: &SharedTerminal) -> String {
    let snapshot = terminal.lock().expect("terminal").snapshot();
    snapshot
        .lines
        .iter()
        .map(|line| line.text().trim_end().to_owned())
        .collect::<Vec<_>>()
        .join("\n")
}

/// Statuses until `last`, within a deadline.
async fn statuses_until(events: &mut mpsc::Receiver<EngineEvent>, last: SessionStatus) -> Vec<SessionStatus> {
    let mut seen = Vec::new();
    tokio::time::timeout(Duration::from_secs(20), async {
        while let Some(event) = events.recv().await {
            if let EngineEvent::Status(status) = event {
                let done = status == last;
                seen.push(status);
                if done {
                    break;
                }
            }
        }
    })
    .await
    .expect("statuses in time");
    seen
}

async fn wait_for_text(terminal: &SharedTerminal, text: &str) -> String {
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            let shown = screen(terminal);
            if shown.contains(text) {
                return shown;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{text:?} not shown"))
}

#[tokio::test(flavor = "multi_thread")]
async fn output_and_exit_code_end_the_session() {
    let mut run = start("printf 'hi there'; exit 3");
    let statuses = statuses_until(&mut run.events, SessionStatus::Disconnected).await;
    assert_eq!(
        statuses,
        [
            SessionStatus::Connecting,
            SessionStatus::Connected,
            SessionStatus::Disconnected
        ]
    );
    tokio::time::timeout(Duration::from_secs(5), run.task)
        .await
        .expect("engine returns")
        .expect("no panic");
    let shown = screen(&run.terminal);
    assert!(shown.contains("hi there"), "{shown}");
    assert!(shown.contains("[process exited with code 3]"), "{shown}");
}

#[tokio::test(flavor = "multi_thread")]
async fn input_and_resize_reach_the_program() {
    let mut run = start("stty size; read line; echo \"got:$line\"; stty size");
    assert_eq!(
        statuses_until(&mut run.events, SessionStatus::Connected).await,
        [SessionStatus::Connecting, SessionStatus::Connected]
    );
    wait_for_text(&run.terminal, "24 80").await;
    run.commands
        .send(EngineCommand::TerminalResize { cols: 100, rows: 30 })
        .await
        .expect("resize");
    run.commands
        .send(EngineCommand::TerminalInput(b"hello\r".to_vec()))
        .await
        .expect("input");
    let shown = wait_for_text(&run.terminal, "30 100").await;
    assert!(shown.contains("got:hello"), "{shown}");
    statuses_until(&mut run.events, SessionStatus::Disconnected).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn close_ends_a_long_running_program() {
    // The shell prints its pid, then waits on a child that ignores nothing.
    let mut run = start("echo pid:$$; sleep 300");
    statuses_until(&mut run.events, SessionStatus::Connected).await;
    let shown = wait_for_text(&run.terminal, "pid:").await;
    let pid: i32 = shown
        .split("pid:")
        .nth(1)
        .and_then(|rest| rest.split_whitespace().next())
        .and_then(|pid| pid.parse().ok())
        .expect("pid printed");
    run.cancel.cancel();
    tokio::time::timeout(Duration::from_secs(10), run.task)
        .await
        .expect("engine returns after close")
        .expect("no panic");
    assert!(!alive(pid), "the program is gone and reaped");
    // No status after a close.
    while let Ok(event) = run.events.try_recv() {
        assert!(!matches!(event, EngineEvent::Status(_)), "{event:?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn close_kills_a_program_that_ignores_the_hang_up() {
    let mut run = start("trap '' HUP; echo pid:$$; while :; do sleep 1; done");
    statuses_until(&mut run.events, SessionStatus::Connected).await;
    let shown = wait_for_text(&run.terminal, "pid:").await;
    let pid: i32 = shown
        .split("pid:")
        .nth(1)
        .and_then(|rest| rest.split_whitespace().next())
        .and_then(|pid| pid.parse().ok())
        .expect("pid printed");
    let started = std::time::Instant::now();
    run.cancel.cancel();
    tokio::time::timeout(Duration::from_secs(10), run.task)
        .await
        .expect("engine returns after close")
        .expect("no panic");
    assert!(started.elapsed() >= local_engine::CLOSE_GRACE / 2);
    assert!(!alive(pid));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_missing_program_fails_the_session() {
    let terminal: SharedTerminal = Arc::new(Mutex::new(TerminalEmulator::new(80, 24, 100)));
    let engine = LocalEngine::new(
        LocalLaunch {
            shell: LocalShell::Program {
                program: "/nonexistent/pearl-test-shell".into(),
                args: vec!["--secret-argument".into()],
            },
            working_dir: None,
        },
        terminal,
        Arc::new(RenderSignal::default()),
    );
    let (event_tx, mut events) = mpsc::channel(64);
    let (_commands, command_rx) = mpsc::channel(64);
    let ctx = EngineContext {
        session_id: SessionId::new(),
        events: event_tx,
        commands: command_rx,
        cancel: CancellationToken::new(),
    };
    let task = tokio::spawn(Box::new(engine).run(ctx));
    let mut last = None;
    while let Some(event) = events.recv().await {
        if let EngineEvent::Status(status) = event {
            last = Some(status);
        }
    }
    task.await.expect("no panic");
    let Some(SessionStatus::Failed(failure)) = last else {
        panic!("failed expected, got {last:?}");
    };
    assert!(!failure.message.contains("secret-argument"), "{failure}");
    assert!(!failure.message.contains("pearl-test-shell"), "{failure}");
}

/// Whether a process `pid` exists (a zombie counts).
fn alive(pid: i32) -> bool {
    std::process::Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stderr(std::process::Stdio::null())
        .status()
        .expect("kill runs")
        .success()
}
