//! OpenAI Codex CLI adapter.
//!
//! Runs `codex exec --json` once per user message (the prompt goes to stdin)
//! and continues the conversation with `codex exec resume <thread id>`. Exec
//! mode never asks for approvals; the session's permission mode is passed as
//! Codex's `--sandbox` (`read-only`, `workspace-write`, `danger-full-access`).
//!
//! The event format follows Codex's documented `exec --json` output; the
//! fixture in `fixtures/streams/codex/` is hand-written from that spec, not
//! recorded, because Codex was not installed on the machine this was built on.
//! Record a real stream and re-check the parser when it is.

mod parser;

pub use parser::CodexParser;

use crate::process::{self, EVENT_BUFFER, Proc, exit_error};
use crate::{
    AdapterError, AgentAdapter, AgentInput, AgentSession, Detection, SessionSpec, TOKEN_ENV,
    TOOL_SERVER,
};
use async_trait::async_trait;
use omni_core::{AgentEvent, ProviderId};
use omni_policy::Preset;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use tokio::io::AsyncWriteExt;
use tokio::sync::mpsc;

/// Environment variable overriding the `codex` executable.
pub const BINARY_ENV: &str = "OMNI_CODEX_BIN";

const LOGIN_STATUS_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

pub struct CodexAdapter {
    binary: PathBuf,
}

impl Default for CodexAdapter {
    fn default() -> Self {
        Self::new()
    }
}

impl CodexAdapter {
    pub fn new() -> Self {
        Self {
            binary: crate::bin::resolve(BINARY_ENV, "codex", &[".local/bin"]),
        }
    }

    pub fn with_binary(binary: impl Into<PathBuf>) -> Self {
        Self {
            binary: binary.into(),
        }
    }

    pub fn binary(&self) -> &Path {
        &self.binary
    }
}

/// Arguments for one turn; `thread` continues an existing conversation.
pub fn args(spec: &SessionSpec, thread: Option<&str>) -> Vec<String> {
    let mut a: Vec<String> = vec![
        "exec".into(),
        "--json".into(),
        "--skip-git-repo-check".into(),
    ];
    if let Some(m) = spec.model.as_deref().filter(|m| !m.is_empty()) {
        a.extend(["--model".into(), m.into()]);
    }
    if let Some(m) = spec.options.permission_mode.as_deref()
        && !m.is_empty()
    {
        a.extend(["--sandbox".into(), sandbox(m).into()]);
    }
    if let Some(tools) = &spec.tools {
        // Exec mode cannot ask; the server itself enforces the policy.
        for (key, value) in [
            ("url", tools.url.as_str()),
            ("bearer_token_env_var", TOKEN_ENV),
            ("default_tools_approval_mode", "approve"),
        ] {
            let setting = format!("mcp_servers.{TOOL_SERVER}.{key}=\"{value}\"");
            a.extend(["-c".into(), setting]);
        }
    }
    if let Some(t) = thread {
        a.extend(["resume".into(), t.into()]);
    }
    a.push("-".into()); // prompt from stdin
    a
}

/// Codex cannot ask in exec mode, so its sandbox stands in for the policy.
/// "Ask first" gets the strict end: what cannot be asked is not possible.
fn sandbox(mode: &str) -> &str {
    match Preset::parse(mode) {
        Some(Preset::Ask | Preset::ReadOnly) => "read-only",
        Some(Preset::AutoEdit) => "workspace-write",
        Some(Preset::FullAuto) => "danger-full-access",
        None => mode,
    }
}

struct Turn {
    proc: Proc,
    killed: bool,
}

#[async_trait]
impl AgentAdapter for CodexAdapter {
    fn provider(&self) -> ProviderId {
        ProviderId::Codex
    }

    async fn detect(&self) -> Detection {
        let mut found = crate::detect_binary(self.provider(), &self.binary).await;
        if found.installed {
            let mut cmd = crate::bin::command(&self.binary);
            cmd.args(["login", "status"])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .kill_on_drop(true);
            let status = tokio::time::timeout(LOGIN_STATUS_TIMEOUT, cmd.status()).await;
            found.signed_in = match status {
                Ok(Ok(s)) => Some(s.success()),
                _ => None,
            };
        }
        found
    }

    async fn start(&self, spec: SessionSpec) -> Result<AgentSession, AdapterError> {
        // Fail now, like the long-lived adapters, if the binary is missing.
        if self.binary.components().count() > 1 && !self.binary.is_file() {
            return Err(AdapterError::Spawn {
                program: self.binary.display().to_string(),
                source: std::io::ErrorKind::NotFound.into(),
            });
        }
        let (events_tx, events_rx) = mpsc::channel(EVENT_BUFFER);
        let (input_tx, input_rx) = mpsc::unbounded_channel();
        tokio::spawn(drive(self.binary.clone(), spec, input_rx, events_tx));
        Ok(AgentSession {
            input: input_tx,
            events: events_rx,
        })
    }
}

/// Runs queued messages one turn (process) at a time until shutdown.
async fn drive(
    binary: PathBuf,
    spec: SessionSpec,
    mut input: mpsc::UnboundedReceiver<AgentInput>,
    events: mpsc::Sender<AgentEvent>,
) {
    let mut parser = CodexParser::new(spec.model.clone(), spec.resume.clone());
    let mut queue: VecDeque<String> = VecDeque::new();
    let mut turn: Option<Turn> = None;
    let send = |ev: AgentEvent| {
        let events = events.clone();
        async move { events.send(ev).await.is_ok() }
    };

    loop {
        if turn.is_none()
            && let Some(text) = queue.pop_front()
        {
            parser.begin_turn();
            let a = args(&spec, parser.thread_id());
            match process::spawn(&binary, &a, &spec) {
                Ok((proc, mut stdin)) => {
                    let _ = stdin.write_all(text.as_bytes()).await;
                    drop(stdin); // EOF ends the prompt
                    turn = Some(Turn {
                        proc,
                        killed: false,
                    });
                }
                Err(e) => {
                    let _ = send(AgentEvent::Error {
                        message: e.to_string(),
                    })
                    .await;
                    let _ = send(AgentEvent::Done { summary: None }).await;
                    continue;
                }
            }
        }

        tokio::select! {
            msg = input.recv() => match msg {
                None | Some(AgentInput::Shutdown) => break,
                Some(AgentInput::Message(text)) => queue.push_back(text),
                Some(AgentInput::Interrupt) => {
                    queue.clear();
                    if let Some(t) = turn.as_mut() {
                        t.killed = true;
                        t.proc.kill();
                    }
                }
                Some(AgentInput::Approve { .. }) => {
                    let _ = send(AgentEvent::Error {
                        message: "Codex exec mode does not ask for approvals; choose a sandbox mode instead.".into(),
                    }).await;
                }
            },
            line = async { turn.as_mut().expect("guarded").proc.next_line().await }, if turn.is_some() => {
                match line {
                    Some(l) => {
                        for ev in parser.feed(&l) {
                            if !send(ev).await {
                                return; // session dropped; kill_on_drop ends the turn
                            }
                        }
                    }
                    None => {
                        let t = turn.take().expect("guarded");
                        let (status, tail) = t.proc.finish().await;
                        if let Some(message) = exit_error(&status, t.killed, &tail) {
                            let _ = send(AgentEvent::Error { message }).await;
                        }
                        if !parser.turn_ended() {
                            let _ = send(AgentEvent::Done { summary: None }).await;
                        }
                    }
                }
            }
        }
    }

    if let Some(mut t) = turn.take() {
        t.proc.kill();
        let _ = t.proc.finish().await;
    }
    // Each turn is its own process; a clean shutdown is a clean exit.
    let _ = events.send(AgentEvent::Exited { code: Some(0) }).await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use omni_core::SessionOptions;

    #[test]
    fn offers_our_tools_without_showing_the_token() {
        let spec = SessionSpec {
            tools: Some(crate::ToolServer {
                url: "http://127.0.0.1:1/mcp".into(),
                token: "secret".into(),
            }),
            ..Default::default()
        };
        let a = args(&spec, Some("t")).join(" ");
        assert!(a.contains(r#"-c mcp_servers.omni-code.url="http://127.0.0.1:1/mcp" -c"#));
        assert!(a.contains("OMNI_MCP_TOKEN") && !a.contains("secret"));
        assert!(a.ends_with(" resume t -"));
    }

    #[test]
    fn builds_args() {
        let spec = SessionSpec {
            model: Some("gpt-5-codex".into()),
            options: SessionOptions {
                permission_mode: Some("auto_edit".into()),
            },
            ..Default::default()
        };
        assert_eq!(
            args(&spec, None).join(" "),
            "exec --json --skip-git-repo-check --model gpt-5-codex --sandbox workspace-write -"
        );
        assert_eq!(
            args(&SessionSpec::default(), Some("t1")).join(" "),
            "exec --json --skip-git-repo-check resume t1 -"
        );
        assert_eq!(sandbox("ask"), "read-only");
        assert_eq!(sandbox("full_auto"), "danger-full-access");
        assert_eq!(sandbox("workspace-write"), "workspace-write");
    }
}
