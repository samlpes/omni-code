//! Claude Code CLI adapter.
//!
//! Runs `claude -p` in bidirectional stream-json mode: one long-lived process
//! per session, user messages written to stdin as JSON lines, events read from
//! stdout. This uses the user's own Claude login/subscription.

mod parser;

pub use parser::ClaudeParser;

use crate::process::{self, Out, Protocol};
use crate::{AdapterError, AgentAdapter, AgentInput, AgentSession, Detection, SessionSpec};
use async_trait::async_trait;
use omni_core::{AgentEvent, ProviderId};
use serde_json::json;
use std::path::{Path, PathBuf};

/// Environment variable overriding the `claude` executable (tests, custom installs).
pub const BINARY_ENV: &str = "OMNI_CLAUDE_BIN";

pub struct ClaudeAdapter {
    binary: PathBuf,
}

impl Default for ClaudeAdapter {
    fn default() -> Self {
        Self::new()
    }
}

impl ClaudeAdapter {
    /// Uses `$OMNI_CLAUDE_BIN` if set, else `claude` from PATH, else the
    /// installer's default locations.
    pub fn new() -> Self {
        Self {
            binary: crate::bin::resolve(BINARY_ENV, "claude", &[".local/bin", ".claude/local"]),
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

/// Command-line arguments for a session.
pub fn args(spec: &SessionSpec) -> Vec<String> {
    let mut a: Vec<String> = [
        "-p",
        "--input-format",
        "stream-json",
        "--output-format",
        "stream-json",
        "--verbose",
        "--include-partial-messages",
    ]
    .map(String::from)
    .into();
    if let Some(m) = spec.model.as_deref().filter(|m| !m.is_empty()) {
        a.extend(["--model".into(), m.into()]);
    }
    if let Some(p) = spec
        .options
        .permission_mode
        .as_deref()
        .filter(|p| !p.is_empty())
    {
        a.extend(["--permission-mode".into(), p.into()]);
    }
    if let Some(r) = spec.resume.as_deref() {
        a.extend(["--resume".into(), r.into()]);
    }
    a
}

/// Claude's stream-json protocol: one JSON line per user message,
/// `control_request` for interrupts; output parsed by [`ClaudeParser`].
#[derive(Default)]
struct ClaudeProtocol {
    parser: ClaudeParser,
    next_request: u64,
}

impl Protocol for ClaudeProtocol {
    fn on_line(&mut self, line: &str) -> Vec<Out> {
        self.parser.feed(line).into_iter().map(Out::Event).collect()
    }

    fn on_input(&mut self, input: AgentInput) -> Vec<Out> {
        match input {
            AgentInput::Message(text) => vec![Out::Write(
                json!({"type": "user", "message": {"role": "user", "content": text}}).to_string(),
            )],
            AgentInput::Interrupt => {
                self.next_request += 1;
                vec![Out::Write(
                    json!({
                        "type": "control_request",
                        "request_id": format!("omni_{}", self.next_request),
                        "request": {"subtype": "interrupt"},
                    })
                    .to_string(),
                )]
            }
            // Claude asks for permissions only through `--permission-prompt-tool`
            // (wired up with the policy layer in M3); nothing to answer yet.
            AgentInput::Approve { request_id, .. } => vec![Out::Event(AgentEvent::Error {
                message: format!("Claude Code has no pending approval {request_id}"),
            })],
            AgentInput::Shutdown => Vec::new(),
        }
    }
}

#[async_trait]
impl AgentAdapter for ClaudeAdapter {
    fn provider(&self) -> ProviderId {
        ProviderId::ClaudeCode
    }

    async fn detect(&self) -> Detection {
        crate::detect_binary(self.provider(), &self.binary).await
    }

    async fn start(&self, spec: SessionSpec) -> Result<AgentSession, AdapterError> {
        process::run(
            &self.binary,
            &args(&spec),
            &spec.cwd,
            ClaudeProtocol::default(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use omni_core::SessionOptions;

    #[test]
    fn builds_args() {
        let spec = SessionSpec {
            cwd: ".".into(),
            model: Some("haiku".into()),
            options: SessionOptions {
                permission_mode: Some("acceptEdits".into()),
            },
            resume: Some("abc".into()),
            ..Default::default()
        };
        let a = args(&spec).join(" ");
        assert!(a.starts_with("-p --input-format stream-json --output-format stream-json"));
        assert!(a.ends_with("--model haiku --permission-mode acceptEdits --resume abc"));
        assert!(!args(&SessionSpec::default()).contains(&"--model".to_string()));
    }

    #[test]
    fn encodes_inputs() {
        let mut p = ClaudeProtocol::default();
        let mut write = |i| match p.on_input(i).pop() {
            Some(Out::Write(l)) => Some(l),
            _ => None,
        };
        let msg: serde_json::Value =
            serde_json::from_str(&write(AgentInput::Message("hi \"there\"".into())).unwrap())
                .unwrap();
        assert_eq!(msg["message"]["content"], "hi \"there\"");
        let a = write(AgentInput::Interrupt).unwrap();
        let b = write(AgentInput::Interrupt).unwrap();
        assert!(
            a.contains("\"interrupt\"") && a != b,
            "request ids are unique"
        );
        assert!(write(AgentInput::Shutdown).is_none());
    }
}
