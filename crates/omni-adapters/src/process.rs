//! Generic driver for agents that speak newline-delimited JSON over stdio.
//!
//! An adapter supplies a [`Protocol`]: a synchronous state machine that turns
//! stdout lines and user inputs into events and stdin writes. This module owns
//! the process: spawn, the stderr tail, kill on `Shutdown` or a dropped
//! session, and the final `Exited` event. Because protocols are plain state
//! machines they are unit-tested by feeding recorded lines, without processes.

use crate::bin::command;
use crate::{AdapterError, AgentInput, AgentSession};
use omni_core::AgentEvent;
use std::path::Path;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStderr, ChildStdin, ChildStdout};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

pub(crate) const EVENT_BUFFER: usize = 1024;
const STDERR_TAIL: usize = 4096;

/// What a protocol wants done.
#[derive(Debug, PartialEq)]
pub(crate) enum Out {
    Event(AgentEvent),
    /// One line for stdin (the newline is added by the driver).
    Write(String),
}

pub(crate) trait Protocol: Send + 'static {
    /// Lines to send right after spawn (handshakes).
    fn start(&mut self) -> Vec<Out> {
        Vec::new()
    }
    fn on_line(&mut self, line: &str) -> Vec<Out>;
    /// Every input except `Shutdown`, which the driver handles.
    fn on_input(&mut self, input: AgentInput) -> Vec<Out>;
}

pub(crate) struct Spawned {
    pub child: Child,
    pub stdin: ChildStdin,
    pub stdout: ChildStdout,
    pub tail: StderrTail,
}

pub(crate) fn spawn(program: &Path, args: &[String], cwd: &Path) -> Result<Spawned, AdapterError> {
    let mut cmd = command(program);
    cmd.args(args)
        .current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut child = cmd.spawn().map_err(|source| AdapterError::Spawn {
        program: program.display().to_string(),
        source,
    })?;
    let stdin = child.stdin.take().expect("stdin piped");
    let stdout = child.stdout.take().expect("stdout piped");
    let tail = StderrTail::collect(child.stderr.take().expect("stderr piped"));
    Ok(Spawned {
        child,
        stdin,
        stdout,
        tail,
    })
}

/// Keeps a bounded tail of a process's stderr for error reports.
pub(crate) struct StderrTail {
    text: Arc<Mutex<String>>,
    task: JoinHandle<()>,
}

impl StderrTail {
    fn collect(stderr: ChildStderr) -> Self {
        let text = Arc::new(Mutex::new(String::new()));
        let w = text.clone();
        let task = tokio::spawn(async move {
            let mut lines = BufReader::new(stderr).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let mut t = w.lock().unwrap_or_else(|p| p.into_inner());
                t.push_str(&line);
                t.push('\n');
                if t.len() > STDERR_TAIL {
                    let cut = t.len() - STDERR_TAIL;
                    let cut = (cut..t.len()).find(|&i| t.is_char_boundary(i)).unwrap_or(0);
                    t.drain(..cut);
                }
            }
        });
        Self { text, task }
    }

    /// Waits for stderr to close and returns the tail.
    pub async fn finish(self) -> String {
        let _ = self.task.await;
        let t = self.text.lock().unwrap_or_else(|p| p.into_inner());
        t.trim().to_string()
    }
}

/// Error message for a process that ended badly, or `None` if it was fine.
pub(crate) fn exit_error(
    status: &std::io::Result<std::process::ExitStatus>,
    killed: bool,
    tail: &str,
) -> Option<String> {
    if killed || matches!(status, Ok(s) if s.success()) {
        return None;
    }
    Some(match (status, tail.is_empty()) {
        (Err(e), _) => format!("agent process error: {e}"),
        (Ok(_), false) => tail.to_string(),
        (Ok(s), true) => format!("agent exited with {s}"),
    })
}

/// Starts `program` and drives it with `protocol` until it exits.
pub(crate) fn run<P: Protocol>(
    program: &Path,
    args: &[String],
    cwd: &Path,
    mut protocol: P,
) -> Result<AgentSession, AdapterError> {
    let Spawned {
        mut child,
        mut stdin,
        stdout,
        tail,
    } = spawn(program, args, cwd)?;
    let (events_tx, events_rx) = mpsc::channel(EVENT_BUFFER);
    let (input_tx, mut input_rx) = mpsc::unbounded_channel::<AgentInput>();

    tokio::spawn(async move {
        let mut lines = BufReader::new(stdout).lines();
        let mut killed = false;
        let mut alive = apply(protocol.start(), &mut stdin, &events_tx).await;
        while alive {
            tokio::select! {
                input = input_rx.recv() => match input {
                    None | Some(AgentInput::Shutdown) => {
                        killed = true;
                        break;
                    }
                    Some(i) => alive = apply(protocol.on_input(i), &mut stdin, &events_tx).await,
                },
                line = lines.next_line() => match line {
                    Ok(Some(l)) if l.trim().is_empty() => {}
                    Ok(Some(l)) => alive = apply(protocol.on_line(&l), &mut stdin, &events_tx).await,
                    _ => break, // stdout closed: the process is ending
                },
            }
        }
        if !alive {
            killed = true; // nobody listens any more
        }
        if killed {
            let _ = child.start_kill();
        }
        drop(stdin);
        let status = child.wait().await;
        let tail = tail.finish().await;
        if let Some(message) = exit_error(&status, killed, &tail) {
            let _ = events_tx.send(AgentEvent::Error { message }).await;
        }
        let code = status.ok().and_then(|s| s.code());
        let _ = events_tx.send(AgentEvent::Exited { code }).await;
    });

    Ok(AgentSession {
        input: input_tx,
        events: events_rx,
    })
}

/// Performs a protocol's outputs. `false` once the session receiver is gone.
async fn apply(outs: Vec<Out>, stdin: &mut ChildStdin, events: &mpsc::Sender<AgentEvent>) -> bool {
    for out in outs {
        match out {
            Out::Event(ev) => {
                if events.send(ev).await.is_err() {
                    return false;
                }
            }
            Out::Write(mut line) => {
                line.push('\n');
                // A failed write means the process is exiting; stdout EOF
                // ends the loop and the exit is reported from there.
                if stdin.write_all(line.as_bytes()).await.is_ok() {
                    let _ = stdin.flush().await;
                }
            }
        }
    }
    true
}
