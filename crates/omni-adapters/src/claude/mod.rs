//! Claude Code CLI adapter.
//!
//! Runs `claude -p` in bidirectional stream-json mode: one long-lived process
//! per session, user messages written to stdin as JSON lines, events read from
//! stdout. This uses the user's own Claude login/subscription.

mod parser;
mod permission;

pub use parser::ClaudeParser;

use crate::process::{self, Out, Protocol};
use crate::{
    AdapterError, AgentAdapter, AgentInput, AgentSession, Detection, SessionSpec, TOKEN_ENV,
    TOOL_SERVER,
};
use async_trait::async_trait;
use omni_core::{AgentEvent, ProviderId};
use omni_policy::Preset;
use serde_json::{Value, json};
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
    if let Some(tools) = &spec.tools {
        // Claude itself fills in the token from its environment.
        let auth = format!("Bearer ${{{TOKEN_ENV}}}");
        let server = json!({"type": "http", "url": tools.url, "headers": {"Authorization": auth}});
        let config = json!({"mcpServers": {TOOL_SERVER: server}});
        a.extend(["--mcp-config".into(), config.to_string()]);
    }
    // Claude asks for whatever its mode and the user's own Claude settings do
    // not already allow; the questions arrive as `can_use_tool` requests.
    a.extend(["--permission-prompt-tool".into(), "stdio".into()]);
    let mode = spec.options.permission_mode.as_deref().unwrap_or_default();
    let preset = Preset::parse(mode);
    let native = if preset.is_some() || mode.is_empty() {
        "default"
    } else {
        mode
    };
    a.extend(["--permission-mode".into(), native.into()]);
    // A multiple-choice question needs its own UI; without the tool Claude
    // asks in plain text. Read-only must hold even if the user's Claude
    // settings allow writes.
    a.extend(["--disallowedTools".into(), "AskUserQuestion".into()]);
    if preset == Some(Preset::ReadOnly) {
        a.extend(["Edit", "Write", "NotebookEdit", "Bash", "PowerShell"].map(String::from));
    }
    if let Some(r) = spec.resume.as_deref() {
        a.extend(["--resume".into(), r.into()]);
    }
    a
}

/// Claude's stream-json protocol: one JSON line per user message,
/// `control_request` for interrupts; output parsed by [`ClaudeParser`].
struct ClaudeProtocol {
    cwd: PathBuf,
    parser: ClaudeParser,
    next_request: u64,
    /// Open permission requests with the tool input to echo when allowed.
    pending: Vec<(String, Value)>,
}

impl ClaudeProtocol {
    fn new(cwd: PathBuf) -> Self {
        Self {
            cwd,
            parser: ClaudeParser::default(),
            next_request: 0,
            pending: Vec::new(),
        }
    }

    fn on_control_request(&mut self, v: &Value) -> Vec<Out> {
        let id = v["request_id"].as_str().unwrap_or_default().to_string();
        let r = &v["request"];
        if r["subtype"] != "can_use_tool" {
            // Answer, or Claude would wait forever.
            return vec![Out::Write(
                json!({"type": "control_response", "response": {
                    "subtype": "error", "request_id": id, "error": "not supported",
                }})
                .to_string(),
            )];
        }
        self.pending.push((id.clone(), r["input"].clone()));
        vec![Out::Event(permission::request(id, r, &self.cwd))]
    }

    fn answer(&mut self, request_id: String, approved: bool) -> Vec<Out> {
        let Some(i) = self.pending.iter().position(|(id, _)| *id == request_id) else {
            return vec![Out::Event(AgentEvent::Error {
                message: "That approval request is no longer pending.".into(),
            })];
        };
        let (_, input) = self.pending.remove(i);
        let response = if approved {
            json!({"behavior": "allow", "updatedInput": input})
        } else {
            json!({"behavior": "deny", "message": "The user denied this action."})
        };
        vec![
            Out::Write(
                json!({"type": "control_response", "response": {
                    "subtype": "success", "request_id": request_id, "response": response,
                }})
                .to_string(),
            ),
            Out::Event(AgentEvent::ApprovalResolved {
                request_id,
                approved,
            }),
        ]
    }

    /// Claude withdrew requests (all, or the one with this id).
    fn withdraw(&mut self, only: Option<&str>) -> Vec<Out> {
        let (gone, kept) = std::mem::take(&mut self.pending)
            .into_iter()
            .partition(|(id, _)| only.is_none_or(|o| o == id));
        self.pending = kept;
        let resolved = |(request_id, _)| {
            Out::Event(AgentEvent::ApprovalResolved {
                request_id,
                approved: false,
            })
        };
        let gone: Vec<(String, Value)> = gone;
        gone.into_iter().map(resolved).collect()
    }
}

impl Protocol for ClaudeProtocol {
    fn on_line(&mut self, line: &str) -> Vec<Out> {
        let mut out = Vec::new();
        if line.contains("control_") || line.contains("\"result\"") {
            let v: Value = serde_json::from_str(line).unwrap_or_default();
            match v["type"].as_str() {
                Some("control_request") => return self.on_control_request(&v),
                Some("control_cancel_request") => return self.withdraw(v["request_id"].as_str()),
                Some("result") => out = self.withdraw(None), // the turn is over
                _ => {}
            }
        }
        out.extend(self.parser.feed(line).into_iter().map(Out::Event));
        out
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
            AgentInput::Approve {
                request_id,
                approved,
            } => self.answer(request_id, approved),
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
            &spec,
            ClaudeProtocol::new(spec.cwd.clone()),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use omni_core::{ApprovalKind, SessionOptions};

    #[test]
    fn offers_our_tools_without_showing_the_token() {
        let tools = Some(crate::ToolServer {
            url: "http://127.0.0.1:1/mcp".into(),
            token: "secret".into(),
        });
        let spec = SessionSpec {
            tools,
            ..Default::default()
        };
        let a = args(&spec);
        let i = a.iter().position(|a| a == "--mcp-config").unwrap();
        assert!(
            a[i + 2].starts_with("--"),
            "the option takes several values"
        );
        let config: Value = serde_json::from_str(&a[i + 1]).unwrap();
        let server = &config["mcpServers"]["omni-code"];
        assert_eq!(server["url"], "http://127.0.0.1:1/mcp");
        let auth = &server["headers"]["Authorization"];
        assert_eq!(auth, "Bearer ${OMNI_MCP_TOKEN}");
        assert!(!format!("{a:?} {spec:?}").contains("secret"));

        let kind = |tool: &str| {
            let r = json!({"tool_name": tool, "input": {"text": "x"}});
            match permission::request("1".into(), &r, Path::new("/p")) {
                AgentEvent::ApprovalRequest { kind, .. } => kind,
                e => panic!("{e:?}"),
            }
        };
        assert_eq!(kind("mcp__omni-code__memory_save"), ApprovalKind::Memory);
        assert_eq!(kind("mcp__omni-code__memory_search"), ApprovalKind::Read);
        assert_eq!(kind("mcp__omni-code__other"), ApprovalKind::Other);
        assert_eq!(kind("mcp__else__memory_save"), ApprovalKind::Other);
    }

    #[test]
    fn builds_args() {
        let spec = SessionSpec {
            cwd: ".".into(),
            model: Some("haiku".into()),
            options: SessionOptions {
                permission_mode: Some("auto_edit".into()),
            },
            resume: Some("abc".into()),
            ..Default::default()
        };
        let a = args(&spec).join(" ");
        assert!(a.starts_with("-p --input-format stream-json --output-format stream-json"));
        assert!(a.ends_with(
            "--model haiku --permission-prompt-tool stdio --permission-mode default \
             --disallowedTools AskUserQuestion --resume abc"
        ));
        let with = |mode: &str| {
            let options = SessionOptions {
                permission_mode: Some(mode.into()),
            };
            args(&SessionSpec {
                options,
                ..Default::default()
            })
            .join(" ")
        };
        assert!(with("read_only").contains("AskUserQuestion Edit Write"));
        assert!(with("plan").contains("--permission-mode plan"));
        assert!(with("acceptEdits").contains("--permission-mode acceptEdits"));
        assert!(!args(&SessionSpec::default()).contains(&"--model".to_string()));
    }

    #[test]
    fn encodes_inputs() {
        let mut p = ClaudeProtocol::new(".".into());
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

    #[test]
    fn permission_requests_round_trip() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../fixtures/streams/claude/permissions.jsonl"
        );
        let mut p = ClaudeProtocol::new("C:/work/fx".into());
        let mut answers = [true, false].into_iter();
        let (mut events, mut sent, mut recorded) = (Vec::new(), Vec::new(), Vec::new());
        for line in std::fs::read_to_string(path).unwrap().lines() {
            if let Some(w) = line.strip_prefix(">> ") {
                recorded.push(serde_json::from_str::<Value>(w).unwrap());
                continue;
            }
            let mut outs = p.on_line(line.strip_prefix("<< ").unwrap());
            if let Some(Out::Event(AgentEvent::ApprovalRequest { request_id, .. })) = outs.last() {
                let request_id = request_id.clone();
                let approved = answers.next().unwrap();
                outs.extend(p.on_input(AgentInput::Approve {
                    request_id,
                    approved,
                }));
            }
            for o in outs {
                match o {
                    Out::Event(e) => events.push(e),
                    Out::Write(w) => sent.push(serde_json::from_str::<Value>(&w).unwrap()),
                    Out::Save { .. } => unreachable!("Claude writes files itself"),
                }
            }
        }
        assert_eq!(sent, recorded[1..], "same answers as in the recording");
        let asked: Vec<_> = events
            .iter()
            .filter_map(|e| match e {
                AgentEvent::ApprovalRequest {
                    kind,
                    summary,
                    command,
                    ..
                } => Some((*kind, summary.as_str(), command.as_deref())),
                _ => None,
            })
            .collect();
        assert_eq!(
            asked,
            [
                (ApprovalKind::WriteInProject, "Write out.txt", None),
                (
                    ApprovalKind::Shell,
                    "Run: touch made.txt",
                    Some("touch made.txt")
                ),
            ]
        );
        assert_eq!(events.last().unwrap().kind(), "done");
    }

    #[test]
    fn withdrawn_requests_are_closed() {
        let ask = |id: &str| {
            json!({"type": "control_request", "request_id": id, "request": {
                "subtype": "can_use_tool", "tool_name": "Bash", "input": {"command": "ls"},
            }})
            .to_string()
        };
        let closed = |id: &str| {
            Out::Event(AgentEvent::ApprovalResolved {
                request_id: id.into(),
                approved: false,
            })
        };
        let mut p = ClaudeProtocol::new("/w".into());
        for id in ["a", "b"] {
            p.on_line(&ask(id));
        }
        let cancel = json!({"type": "control_cancel_request", "request_id": "a"}).to_string();
        assert_eq!(p.on_line(&cancel), [closed("a")]);
        assert_eq!(
            p.on_line(r#"{"type":"result","result":""}"#)[0],
            closed("b")
        );
        let late = p.on_input(AgentInput::Approve {
            request_id: "b".into(),
            approved: true,
        });
        assert!(matches!(late[..], [Out::Event(AgentEvent::Error { .. })]));
        let unknown = r#"{"type":"control_request","request_id":"c","request":{"subtype":"x"}}"#;
        assert!(matches!(&p.on_line(unknown)[..], [Out::Write(w)] if w.contains("error")));
    }
}
