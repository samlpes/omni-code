//! Generic driver for agents that speak newline-delimited JSON over stdio.
//!
//! An adapter supplies a [`Protocol`]: a synchronous state machine that turns
//! stdout lines and user inputs into events and stdin writes. This module owns
//! the process: spawn, the stderr tail, kill on `Shutdown` or a dropped
//! session, and the final `Exited` event. Because protocols are plain state
//! machines they are unit-tested by feeding recorded lines, without processes.

use crate::bin::command;
use crate::{AdapterError, AgentInput, AgentSession, SessionSpec, TOKEN_ENV};
use omni_core::AgentEvent;
use omni_process::Tree;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::{Child, ChildStderr, ChildStdin, ChildStdout};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio::time::Instant;

pub(crate) const EVENT_BUFFER: usize = 1024;
const STDERR_TAIL: usize = 4096;

/// What a protocol wants done.
#[derive(Debug, PartialEq)]
pub(crate) enum Out {
    Event(AgentEvent),
    /// One line for stdin (the newline is added by the driver).
    Write(String),
    /// Saves a file for the agent, then answers it with `ok` or `failed`.
    Save {
        path: PathBuf,
        text: String,
        ok: String,
        failed: String,
    },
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

/// How long to wait for output still held open after a process has ended.
const DRAIN: Duration = Duration::from_secs(2);
/// How long a process may linger after closing its stdout.
const LINGER: Duration = Duration::from_secs(5);

/// A running agent process and everything it started.
pub(crate) struct Proc {
    child: Child,
    tree: Tree,
    lines: Lines<BufReader<ChildStdout>>,
    tail: StderrTail,
    status: Option<std::io::Result<ExitStatus>>,
    drain_until: Option<Instant>,
}

pub(crate) fn spawn(
    program: &Path,
    args: &[String],
    spec: &SessionSpec,
) -> Result<(Proc, ChildStdin), AdapterError> {
    let mut cmd = command(program);
    if let Some(tools) = &spec.tools {
        cmd.env(TOKEN_ENV, &tools.token);
    }
    cmd.args(args)
        .current_dir(&spec.cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let (mut child, tree) = Tree::spawn(&mut cmd).map_err(|source| AdapterError::Spawn {
        program: program.display().to_string(),
        source,
    })?;
    let stdin = child.stdin.take().expect("stdin piped");
    let stdout = child.stdout.take().expect("stdout piped");
    let tail = StderrTail::collect(child.stderr.take().expect("stderr piped"));
    let proc = Proc {
        child,
        tree,
        lines: BufReader::new(stdout).lines(),
        tail,
        status: None,
        drain_until: None,
    };
    Ok((proc, stdin))
}

impl Proc {
    /// The next stdout line, or `None` when the process is done. Once the
    /// process itself exits, its leftovers are killed so that they cannot hold
    /// stdout open, and what is already buffered is still returned.
    /// Cancel-safe.
    pub async fn next_line(&mut self) -> Option<String> {
        if self.drain_until.is_none() {
            tokio::select! {
                biased;
                line = self.lines.next_line() => return line.ok().flatten(),
                status = self.child.wait() => {
                    self.status = Some(status);
                    self.tree.kill();
                    self.drain_until = Some(Instant::now() + DRAIN);
                }
            }
        }
        let until = self.drain_until.expect("set above");
        let line = tokio::time::timeout_at(until, self.lines.next_line()).await;
        line.ok()?.ok().flatten()
    }

    pub fn kill(&mut self) {
        self.tree.kill();
        let _ = self.child.start_kill();
    }

    /// Waits (bounded) for the end; returns the exit status and stderr tail.
    pub async fn finish(mut self) -> (std::io::Result<ExitStatus>, String) {
        let status = match self.status.take() {
            Some(s) => s,
            None => match tokio::time::timeout(LINGER, self.child.wait()).await {
                Ok(s) => s,
                Err(_) => {
                    self.kill();
                    self.child.wait().await
                }
            },
        };
        self.tree.kill();
        (status, self.tail.finish().await)
    }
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

    /// Waits (bounded) for stderr to close and returns the tail.
    async fn finish(mut self) -> String {
        if tokio::time::timeout(DRAIN, &mut self.task).await.is_err() {
            self.task.abort();
        }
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
    spec: &SessionSpec,
    mut protocol: P,
) -> Result<AgentSession, AdapterError> {
    let (mut proc, mut stdin) = spawn(program, args, spec)?;
    let (events_tx, events_rx) = mpsc::channel(EVENT_BUFFER);
    let (input_tx, mut input_rx) = mpsc::unbounded_channel::<AgentInput>();

    tokio::spawn(async move {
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
                line = proc.next_line() => match line {
                    Some(l) if l.trim().is_empty() => {}
                    Some(l) => alive = apply(protocol.on_line(&l), &mut stdin, &events_tx).await,
                    None => break, // the process is ending
                },
            }
        }
        if !alive {
            killed = true; // nobody listens any more
        }
        input_rx.close(); // later messages must fail, so the session relaunches
        if killed {
            proc.kill();
        }
        drop(stdin);
        let (status, tail) = proc.finish().await;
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
        let mut line = match out {
            Out::Event(ev) => {
                if events.send(ev).await.is_err() {
                    return false;
                }
                continue;
            }
            Out::Write(line) => line,
            Out::Save {
                path,
                text,
                ok,
                failed,
            } => match save(&path, &text) {
                Ok(()) => ok,
                Err(e) => {
                    let message = format!("Could not write {}: {e}", path.display());
                    if events.send(AgentEvent::Error { message }).await.is_err() {
                        return false;
                    }
                    failed
                }
            },
        };
        line.push('\n');
        // A failed write means the process is exiting; stdout EOF ends the
        // loop and the exit is reported from there.
        if stdin.write_all(line.as_bytes()).await.is_ok() {
            let _ = stdin.flush().await;
        }
    }
    true
}

fn save(path: &Path, text: &str) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(path, text)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    struct Echo;
    impl Protocol for Echo {
        fn on_line(&mut self, line: &str) -> Vec<Out> {
            vec![Out::Event(AgentEvent::Text {
                text: line.into(),
                delta: false,
            })]
        }
        fn on_input(&mut self, _: AgentInput) -> Vec<Out> {
            Vec::new()
        }
    }

    fn sh(script: &str) -> AgentSession {
        let args = ["-c".to_string(), script.to_string()];
        let spec = SessionSpec {
            cwd: std::env::temp_dir(),
            ..Default::default()
        };
        run(Path::new("sh"), &args, &spec, Echo).unwrap()
    }

    async fn next(s: &mut AgentSession) -> Option<AgentEvent> {
        tokio::time::timeout(Duration::from_secs(10), s.events.recv())
            .await
            .expect("the driver hung")
    }

    #[tokio::test]
    async fn exit_is_reported_while_a_grandchild_holds_the_pipes() {
        let mut s = sh("sleep 60 & echo last; exit 3");
        assert!(
            matches!(next(&mut s).await, Some(AgentEvent::Text { text, .. }) if text == "last")
        );
        assert!(matches!(next(&mut s).await, Some(AgentEvent::Error { .. })));
        assert_eq!(
            next(&mut s).await,
            Some(AgentEvent::Exited { code: Some(3) })
        );
        assert!(s.input.send(AgentInput::Interrupt).is_err());
    }

    #[tokio::test]
    async fn shutdown_kills_grandchildren() {
        let mut s = sh("sleep 60 & echo $!; wait");
        let Some(AgentEvent::Text { text: pid, .. }) = next(&mut s).await else {
            panic!("no pid");
        };
        s.input.send(AgentInput::Shutdown).unwrap();
        assert_eq!(next(&mut s).await, Some(AgentEvent::Exited { code: None }));
        for _ in 0..100 {
            let alive = std::process::Command::new("kill")
                .args(["-0", &pid])
                .stderr(Stdio::null())
                .status()
                .unwrap();
            if !alive.success() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("the grandchild survived");
    }
}
