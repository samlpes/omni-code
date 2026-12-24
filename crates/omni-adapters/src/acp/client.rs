//! Client side of the Agent Client Protocol (JSON-RPC 2.0 over stdio).
//!
//! A synchronous state machine: [`Protocol::on_line`] takes agent messages,
//! [`Protocol::on_input`] takes user inputs, both return events and JSON-RPC
//! lines to write. Flow: `initialize` → `session/new` (or `session/load` to
//! resume) → optional `session/set_mode` / `set_model` → one `session/prompt`
//! at a time, with `session/update` notifications streaming in between.
//! Reference streams live in `fixtures/streams/acp/`.

use crate::process::{Out, Protocol};
use crate::{AgentInput, TOOL_SERVER, ToolServer};
use omni_core::{AgentEvent, ApprovalKind, TokenUsage};
use omni_policy::{Preset, read_kind, write_kind};
use serde_json::{Value, json};
use std::collections::{HashMap, VecDeque};
use std::path::Path;

#[derive(Debug, Clone, Default)]
pub struct AcpConfig {
    /// Absolute working directory sent to the agent.
    pub cwd: String,
    /// Provider session id to resume with `session/load`.
    pub resume: Option<String>,
    /// A permission preset, which the policy enforces while the agent runs
    /// in its `default` mode, or an ACP mode id (e.g. `plan`).
    pub mode: Option<String>,
    pub model: Option<String>,
    /// Appended to authentication errors: how to log the CLI in.
    pub login_hint: String,
    pub tools: Option<ToolServer>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Req {
    Initialize,
    New,
    Load,
    Setup(&'static str),
    Prompt,
}

#[derive(Debug, Default)]
struct Tool {
    name: String,
    kind: String,
    input: Option<Value>,
    /// Fallback input: the tool content text, or title and locations.
    preview: Option<Value>,
    locations: Vec<String>,
    emitted: bool,
    done: bool,
}

struct Approval {
    rpc_id: Value,
    options: Vec<(String, String)>, // (optionId, kind)
    /// Files the request is about, if it is about editing.
    edits: Vec<String>,
    /// Set for a file the agent wants us to write: path and new text.
    write: Option<(String, String)>,
}

#[derive(Default)]
pub struct AcpClient {
    cfg: AcpConfig,
    next_id: u64,
    pending: HashMap<u64, Req>,
    session_id: Option<String>,
    ready: bool,
    /// The handshake failed; this process will never accept a prompt.
    failed: bool,
    setup_pending: usize,
    load_supported: bool,
    /// The agent can use MCP servers over HTTP.
    http_tools: bool,
    /// Suppresses the history replay `session/load` streams.
    loading: bool,
    queue: VecDeque<String>,
    prompt: Option<u64>,
    text: String,
    thinking: String,
    /// Last complete assistant text of the current turn (the turn summary).
    turn_text: Option<String>,
    tools: HashMap<String, Tool>,
    approvals: HashMap<String, Approval>,
    /// Files the user allowed the agent to edit in this turn, not yet written.
    approved_edits: Vec<String>,
}

impl AcpClient {
    pub fn new(cfg: AcpConfig) -> Self {
        Self {
            cfg,
            ..Default::default()
        }
    }

    fn request(&mut self, kind: Req, method: &str, params: Value) -> Out {
        self.next_id += 1;
        self.pending.insert(self.next_id, kind);
        Out::Write(
            json!({"jsonrpc": "2.0", "id": self.next_id, "method": method, "params": params})
                .to_string(),
        )
    }

    fn sid(&self) -> Value {
        json!(self.session_id.as_deref().unwrap_or_default())
    }

    fn new_session(&mut self) -> Out {
        let cwd = self.cfg.cwd.clone();
        self.request(
            Req::New,
            "session/new",
            json!({"cwd": cwd, "mcpServers": self.tool_servers()}),
        )
    }

    fn tool_servers(&self) -> Value {
        match &self.cfg.tools {
            Some(t) if self.http_tools => json!([{
                "type": "http",
                "name": TOOL_SERVER,
                "url": t.url,
                "headers": [{"name": "Authorization", "value": format!("Bearer {}", t.token)}],
            }]),
            _ => json!([]),
        }
    }

    /// Sends the next queued message if the agent is idle.
    fn pump(&mut self, out: &mut Vec<Out>) {
        if !self.ready || self.prompt.is_some() {
            return;
        }
        let Some(text) = self.queue.pop_front() else {
            return;
        };
        self.turn_text = None;
        let params = json!({"sessionId": self.sid(), "prompt": [{"type": "text", "text": text}]});
        out.push(self.request(Req::Prompt, "session/prompt", params));
        self.prompt = Some(self.next_id);
    }

    /// Turns accumulated streamed text into complete (persisted) events.
    fn flush(&mut self, out: &mut Vec<Out>) {
        if !self.thinking.is_empty() {
            let text = std::mem::take(&mut self.thinking);
            out.push(Out::Event(AgentEvent::Thinking { text, delta: false }));
        }
        if !self.text.is_empty() {
            let text = std::mem::take(&mut self.text);
            self.turn_text = Some(text.clone());
            out.push(Out::Event(AgentEvent::Text { text, delta: false }));
        }
    }

    // ---- responses ---------------------------------------------------------

    fn on_response(&mut self, req: Req, v: &Value, out: &mut Vec<Out>) {
        let result = v.get("result");
        let error = v.get("error");
        match req {
            Req::Initialize => match result {
                Some(r) => {
                    self.load_supported = r
                        .pointer("/agentCapabilities/loadSession")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    self.http_tools =
                        r.pointer("/agentCapabilities/mcpCapabilities/http") == Some(&json!(true));
                    match self.cfg.resume.clone() {
                        Some(id) if self.load_supported => {
                            self.loading = true;
                            let cwd = self.cfg.cwd.clone();
                            let servers = self.tool_servers();
                            out.push(self.request(
                                Req::Load,
                                "session/load",
                                json!({"sessionId": id, "cwd": cwd, "mcpServers": servers}),
                            ));
                        }
                        Some(_) => {
                            out.push(notice(
                                "This agent cannot resume conversations; starting a new one.",
                            ));
                            out.push(self.new_session());
                        }
                        None => out.push(self.new_session()),
                    }
                }
                None => self.fatal(error, out),
            },
            Req::New => match result {
                Some(r) => {
                    self.session_id = r.get("sessionId").and_then(Value::as_str).map(Into::into);
                    self.established(r, out);
                }
                None => self.fatal(error, out),
            },
            Req::Load => {
                self.loading = false;
                match result {
                    Some(r) => {
                        self.session_id = self.cfg.resume.clone();
                        self.established(r, out);
                    }
                    None => {
                        let (msg, _) = error_message(error);
                        out.push(notice(&format!(
                            "Could not resume the conversation ({msg}); starting a new one."
                        )));
                        out.push(self.new_session());
                    }
                }
            }
            Req::Setup(what) => {
                if let Some(e) = error {
                    let (msg, _) = error_message(Some(e));
                    out.push(notice(&format!("Could not set the {what}: {msg}")));
                }
                self.setup_pending = self.setup_pending.saturating_sub(1);
                if self.setup_pending == 0 {
                    self.ready = true;
                }
            }
            Req::Prompt => {
                self.prompt = None;
                self.approved_edits.clear();
                self.flush(out);
                self.cancel_approvals(out);
                if let Some(u) = result.and_then(|r| r.get("usage")).and_then(usage) {
                    out.push(Out::Event(AgentEvent::Usage(u)));
                }
                match result {
                    Some(r) => {
                        let reason = r.get("stopReason").and_then(Value::as_str);
                        let summary = match reason {
                            Some("end_turn") | None => self.turn_text.take(),
                            Some("cancelled") => None,
                            Some(other) => {
                                out.push(notice(&format!(
                                    "Turn ended early: {}",
                                    other.replace('_', " ")
                                )));
                                None
                            }
                        };
                        out.push(Out::Event(AgentEvent::Done { summary }));
                    }
                    None => {
                        self.push_error(error, out);
                        out.push(Out::Event(AgentEvent::Done { summary: None }));
                    }
                }
            }
        }
        self.pump(out);
    }

    fn uses_preset(&self) -> bool {
        let mode = self.cfg.mode.as_deref();
        mode.is_none_or(|m| Preset::parse(m).is_some())
    }

    /// The session exists: report it, then apply the requested mode/model.
    fn established(&mut self, r: &Value, out: &mut Vec<Out>) {
        let current_model = r
            .pointer("/models/currentModelId")
            .and_then(Value::as_str)
            .or_else(|| config_option(r, "model").and_then(|o| o["currentValue"].as_str()))
            .map(String::from);
        out.push(Out::Event(AgentEvent::Started {
            native_session_id: self.session_id.clone(),
            model: self.cfg.model.clone().or(current_model),
        }));

        let preset = self.uses_preset();
        let mode = if preset {
            Some("default".to_string())
        } else {
            self.cfg.mode.clone()
        };
        if let Some(mode) = mode {
            let modes: Vec<&str> = r
                .pointer("/modes/availableModes")
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(|m| m["id"].as_str()).collect())
                .unwrap_or_default();
            let current = r.pointer("/modes/currentModeId").and_then(Value::as_str);
            if modes.contains(&mode.as_str()) {
                if current != Some(mode.as_str()) {
                    let params = json!({"sessionId": self.sid(), "modeId": mode});
                    out.push(self.request(Req::Setup("mode"), "session/set_mode", params));
                    self.setup_pending += 1;
                }
            } else if !preset {
                out.push(notice(&format!(
                    "This agent has no `{mode}` mode; using its default."
                )));
            }
        }

        if let Some(model) = self.cfg.model.clone() {
            let listed = |p: &str, key: &str| {
                r.pointer(p)
                    .and_then(Value::as_array)
                    .is_some_and(|a| a.iter().any(|m| m[key].as_str() == Some(model.as_str())))
            };
            let req = if listed("/models/availableModels", "modelId") {
                Some((
                    "session/set_model",
                    json!({"sessionId": self.sid(), "modelId": model}),
                ))
            } else if config_option(r, "model").is_some_and(|o| {
                o["options"].as_array().is_some_and(|a| {
                    a.iter()
                        .any(|x| x["value"].as_str() == Some(model.as_str()))
                })
            }) {
                Some((
                    "session/set_config_option",
                    json!({"sessionId": self.sid(), "configId": "model", "value": model}),
                ))
            } else {
                None
            };
            match req {
                Some((method, params)) => {
                    out.push(self.request(Req::Setup("model"), method, params));
                    self.setup_pending += 1;
                }
                None => out.push(notice(&format!(
                    "This agent does not offer model `{model}`; using its default."
                ))),
            }
        }
        if self.setup_pending == 0 {
            self.ready = true;
        }
    }

    /// The handshake failed: report it and fail every queued message.
    fn fatal(&mut self, error: Option<&Value>, out: &mut Vec<Out>) {
        self.push_error(error, out);
        self.failed = true;
        self.queue.clear();
        out.push(Out::Event(AgentEvent::Done { summary: None }));
    }

    fn push_error(&self, error: Option<&Value>, out: &mut Vec<Out>) {
        let (mut message, code) = error_message(error);
        let lower = message.to_lowercase();
        if code == Some(429) || lower.contains("resource_exhausted") || lower.contains("quota") {
            out.push(Out::Event(AgentEvent::RateLimit {
                message: message.clone(),
                resets_at: None,
            }));
        }
        let auth = matches!(code, Some(401) | Some(-32000))
            || [
                "api key",
                "unauthenticated",
                "not logged in",
                "authentication",
                "login",
            ]
            .iter()
            .any(|w| lower.contains(w));
        if auth && !self.cfg.login_hint.is_empty() {
            message = format!("{message}\n{}", self.cfg.login_hint);
        }
        out.push(Out::Event(AgentEvent::Error { message }));
    }

    // ---- notifications and agent requests ----------------------------------

    fn on_update(&mut self, u: &Value, out: &mut Vec<Out>) {
        let text_of = |u: &Value| {
            u.pointer("/content/text")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string()
        };
        match u.get("sessionUpdate").and_then(Value::as_str) {
            Some("agent_message_chunk") => {
                let t = text_of(u);
                if !self.thinking.is_empty() {
                    self.flush(out);
                }
                if !t.is_empty() {
                    self.text.push_str(&t);
                    out.push(Out::Event(AgentEvent::Text {
                        text: t,
                        delta: true,
                    }));
                }
            }
            Some("agent_thought_chunk") => {
                let t = text_of(u);
                if !self.text.is_empty() {
                    self.flush(out);
                }
                if !t.is_empty() {
                    self.thinking.push_str(&t);
                    out.push(Out::Event(AgentEvent::Thinking {
                        text: t,
                        delta: true,
                    }));
                }
            }
            Some("tool_call") | Some("tool_call_update") => {
                self.flush(out);
                self.on_tool(u, out);
            }
            Some("plan") => {
                self.flush(out);
                let entries = u["entries"].as_array().cloned().unwrap_or_default();
                if !entries.is_empty() {
                    let lines: Vec<String> = entries
                        .iter()
                        .map(|e| {
                            let mark = match e["status"].as_str() {
                                Some("completed") => "x",
                                Some("in_progress") => "~",
                                _ => " ",
                            };
                            format!("- [{mark}] {}", e["content"].as_str().unwrap_or_default())
                        })
                        .collect();
                    out.push(Out::Event(AgentEvent::Thinking {
                        text: format!("Plan:\n{}", lines.join("\n")),
                        delta: false,
                    }));
                }
            }
            _ => {} // user echo, commands, mode/usage/session info
        }
    }

    fn on_tool(&mut self, u: &Value, out: &mut Vec<Out>) {
        let Some(id) = u.get("toolCallId").and_then(Value::as_str) else {
            return;
        };
        let cwd = self.cfg.cwd.clone();
        let tool = self.tools.entry(id.to_string()).or_default();
        merge_tool(tool, u);
        let status = u.get("status").and_then(Value::as_str);
        let finished = matches!(status, Some("completed") | Some("failed"));
        if !tool.emitted && (tool.input.is_some() || finished) {
            out.push(emit_call(id, tool));
        }
        if finished && !tool.done {
            tool.done = true;
            let mut texts = Vec::new();
            for c in u["content"].as_array().into_iter().flatten() {
                match c["type"].as_str() {
                    Some("content") => {
                        if let Some(t) = c.pointer("/content/text").and_then(Value::as_str) {
                            texts.push(t.to_string());
                        }
                    }
                    Some("diff") => out.push(Out::Event(file_edit(c, &cwd))),
                    _ => {}
                }
            }
            let mut output = texts.join("\n");
            if output.is_empty() {
                output = match u.get("rawOutput") {
                    Some(Value::String(s)) => s.clone(),
                    Some(Value::Null) | None => String::new(),
                    Some(v) => v.to_string(),
                };
            }
            out.push(Out::Event(AgentEvent::ToolResult {
                call_id: id.to_string(),
                output,
                is_error: status == Some("failed"),
            }));
        }
    }

    fn on_permission(&mut self, rpc_id: Value, p: &Value, out: &mut Vec<Out>) {
        self.flush(out);
        let tc = &p["toolCall"];
        let call_id = tc["toolCallId"].as_str().unwrap_or_default().to_string();
        let tool = self.tools.entry(call_id.clone()).or_default();
        merge_tool(tool, tc);
        if !tool.emitted {
            out.push(emit_call(&call_id, tool));
        }
        let mut kind = approval_kind(&tool.kind, &tool.locations, &self.cfg.cwd);
        // Only an otherwise unknown action can be one of our tools: titles
        // of commands, for example, may contain anything.
        let input = tool.input.as_ref().or(tool.preview.as_ref());
        let own = (kind == ApprovalKind::Other)
            .then(|| crate::own_tool(&tool.name, input.unwrap_or(&Value::Null)))
            .flatten();
        if let Some((k, _)) = own {
            kind = k;
        }
        let title = tc["title"].as_str().unwrap_or(&tool.name);
        let command = (kind == ApprovalKind::Shell)
            .then(|| {
                let of = |v: &Option<Value>| v.as_ref()?["command"].as_str().map(String::from);
                let text = tc.pointer("/content/0/content/text");
                of(&tool.input)
                    .or_else(|| of(&tool.preview))
                    .or_else(|| text?.as_str().map(String::from))
            })
            .flatten();
        let summary = if let Some((_, s)) = own {
            s
        } else if let Some(c) = &command {
            format!("Run: {c}")
        } else if tool.locations.is_empty() {
            title.to_string()
        } else {
            format!("{title} ({})", tool.locations.join(", "))
        };
        let request_id = format!("{}|{call_id}", rpc_key(&rpc_id));
        let options = p["options"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|o| Some((o["optionId"].as_str()?.into(), o["kind"].as_str()?.into())))
            .collect();
        let edits = if tool.kind == "edit" {
            tool.locations.clone()
        } else {
            Vec::new()
        };
        let approval = Approval {
            rpc_id,
            options,
            edits,
            write: None,
        };
        self.approvals.insert(request_id.clone(), approval);
        out.push(Out::Event(AgentEvent::ApprovalRequest {
            request_id,
            kind,
            summary,
            command,
            decided: None,
        }));
    }

    /// The agent wants us to write a file. Some agents edit project files
    /// without a permission request, so this is where the policy sees them.
    fn on_write(&mut self, rpc_id: Value, p: &Value, out: &mut Vec<Out>) {
        let (Some(path), Some(text)) = (p["path"].as_str(), p["content"].as_str()) else {
            out.push(rpc_error(&rpc_id, -32602, "path and content are required"));
            return;
        };
        self.flush(out);
        if let Some(i) = self.approved_edits.iter().position(|e| e == path) {
            self.approved_edits.remove(i);
            out.push(save(&rpc_id, path, text.into()));
            return;
        }
        let request_id = format!("{}|write", rpc_key(&rpc_id));
        let approval = Approval {
            rpc_id,
            options: Vec::new(),
            edits: Vec::new(),
            write: Some((path.into(), text.into())),
        };
        self.approvals.insert(request_id.clone(), approval);
        out.push(Out::Event(AgentEvent::ApprovalRequest {
            request_id,
            kind: write_kind(path, Path::new(&self.cfg.cwd)),
            summary: format!("Write {}", relative(path, &self.cfg.cwd)),
            command: None,
            decided: None,
        }));
    }

    fn answer(&mut self, request_id: &str, approved: Option<bool>, out: &mut Vec<Out>) {
        let Some(a) = self.approvals.remove(request_id) else {
            out.push(notice("That approval request is no longer pending."));
            return;
        };
        if let Some((path, text)) = a.write {
            let approved = approved == Some(true);
            out.push(if approved {
                save(&a.rpc_id, &path, text)
            } else {
                rpc_error(&a.rpc_id, -32000, "The user denied this change.")
            });
            out.push(Out::Event(AgentEvent::ApprovalResolved {
                request_id: request_id.to_string(),
                approved,
            }));
            return;
        }
        if approved == Some(true) {
            self.approved_edits.extend(a.edits);
        }
        let pick = |prefs: &[&str]| {
            prefs.iter().find_map(|k| {
                a.options
                    .iter()
                    .find(|(_, kind)| kind == k)
                    .map(|(id, _)| id.clone())
            })
        };
        let option = match approved {
            Some(true) => pick(&["allow_once", "allow_always"]),
            Some(false) => pick(&["reject_once", "reject_always"]),
            None => None,
        };
        let outcome = match &option {
            Some(id) => json!({"outcome": "selected", "optionId": id}),
            None => json!({"outcome": "cancelled"}),
        };
        out.push(Out::Write(
            json!({"jsonrpc": "2.0", "id": a.rpc_id, "result": {"outcome": outcome}}).to_string(),
        ));
        out.push(Out::Event(AgentEvent::ApprovalResolved {
            request_id: request_id.to_string(),
            approved: approved == Some(true) && option.is_some(),
        }));
    }

    fn cancel_approvals(&mut self, out: &mut Vec<Out>) {
        let mut ids: Vec<String> = self.approvals.keys().cloned().collect();
        ids.sort();
        for id in ids {
            self.answer(&id, None, out);
        }
    }
}

impl Protocol for AcpClient {
    fn start(&mut self) -> Vec<Out> {
        // An agent in its own mode (`plan`) enforces that itself, and may
        // write its plan to its own folder.
        let write = self.uses_preset();
        let params = json!({
            "protocolVersion": 1,
            "clientCapabilities": {"fs": {"readTextFile": false, "writeTextFile": write}, "terminal": false},
            "clientInfo": {"name": "omni-code", "version": env!("CARGO_PKG_VERSION")},
        });
        vec![self.request(Req::Initialize, "initialize", params)]
    }

    fn on_line(&mut self, line: &str) -> Vec<Out> {
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            return Vec::new(); // log noise on stdout
        };
        let mut out = Vec::new();
        match (v.get("method").and_then(Value::as_str), v.get("id")) {
            (Some("session/update"), None) => {
                let ours = v.pointer("/params/sessionId").and_then(Value::as_str)
                    == self.session_id.as_deref();
                if !self.loading && ours {
                    self.on_update(&v["params"]["update"], &mut out);
                }
            }
            (Some("session/request_permission"), Some(id)) => {
                self.on_permission(id.clone(), &v["params"], &mut out);
            }
            (Some("fs/write_text_file"), Some(id)) => {
                self.on_write(id.clone(), &v["params"], &mut out);
            }
            (Some(_), Some(id)) => {
                // Reading files and terminals: we advertise neither.
                out.push(rpc_error(id, -32601, "Method not supported by Omni-Code"));
            }
            (None, Some(id)) => {
                if let Some(req) = id.as_u64().and_then(|i| self.pending.remove(&i)) {
                    self.on_response(req, &v, &mut out);
                }
            }
            _ => {}
        }
        out
    }

    fn on_input(&mut self, input: AgentInput) -> Vec<Out> {
        let mut out = Vec::new();
        match input {
            AgentInput::Message(_) if self.failed => {
                out.push(Out::Event(AgentEvent::Error {
                    message: "the agent session failed to start; stop this session and send again to restart it".into(),
                }));
                out.push(Out::Event(AgentEvent::Done { summary: None }));
            }
            AgentInput::Message(text) => {
                self.queue.push_back(text);
                self.pump(&mut out);
            }
            AgentInput::Interrupt => {
                self.queue.clear();
                if self.prompt.is_some() {
                    self.cancel_approvals(&mut out);
                    out.push(Out::Write(
                        json!({"jsonrpc": "2.0", "method": "session/cancel", "params": {"sessionId": self.sid()}})
                            .to_string(),
                    ));
                }
            }
            AgentInput::Approve {
                request_id,
                approved,
            } => self.answer(&request_id, Some(approved), &mut out),
            AgentInput::Shutdown => {}
        }
        out
    }
}

// ---- helpers ---------------------------------------------------------------

fn notice(message: &str) -> Out {
    Out::Event(AgentEvent::Error {
        message: message.to_string(),
    })
}

fn rpc_error(id: &Value, code: i32, message: &str) -> Out {
    let error = json!({"code": code, "message": message});
    Out::Write(json!({"jsonrpc": "2.0", "id": id, "error": error}).to_string())
}

fn save(id: &Value, path: &str, text: String) -> Out {
    let error = json!({"code": -32000, "message": "The file could not be written."});
    Out::Save {
        path: path.into(),
        text,
        ok: json!({"jsonrpc": "2.0", "id": id, "result": {}}).to_string(),
        failed: json!({"jsonrpc": "2.0", "id": id, "error": error}).to_string(),
    }
}

fn rpc_key(id: &Value) -> String {
    match id {
        Value::String(s) => s.clone(),
        v => v.to_string(),
    }
}

fn config_option<'a>(r: &'a Value, id: &str) -> Option<&'a Value> {
    r.get("configOptions")?
        .as_array()?
        .iter()
        .find(|o| o["id"].as_str() == Some(id))
}

fn merge_tool(tool: &mut Tool, u: &Value) {
    if let Some(t) = u.get("title").and_then(Value::as_str)
        && tool.name.is_empty()
    {
        tool.name = t.to_string();
    }
    if let Some(k) = u.get("kind").and_then(Value::as_str) {
        tool.kind = k.to_string();
    }
    if let Some(input) = u.get("rawInput").filter(|v| !v.is_null()) {
        tool.input = Some(input.clone());
    }
    if let Some(locs) = u.get("locations").and_then(Value::as_array) {
        tool.locations = locs
            .iter()
            .filter_map(|l| l["path"].as_str().map(String::from))
            .collect();
    }
    // Some agents stream the arguments as content text before `rawInput`.
    let first_text = u
        .pointer("/content/0/content/text")
        .and_then(Value::as_str)
        .filter(|t| !t.is_empty());
    if let Some(v) = first_text
        .and_then(|t| serde_json::from_str::<Value>(t).ok())
        .filter(Value::is_object)
    {
        tool.preview = Some(v);
    }
}

fn emit_call(id: &str, tool: &mut Tool) -> Out {
    tool.emitted = true;
    let input = tool
        .input
        .clone()
        .or_else(|| tool.preview.clone())
        .unwrap_or_else(|| json!({"title": tool.name, "locations": tool.locations}));
    Out::Event(AgentEvent::ToolCall {
        call_id: id.to_string(),
        name: if tool.name.is_empty() {
            "tool".into()
        } else {
            tool.name.clone()
        },
        input,
    })
}

fn approval_kind(kind: &str, locations: &[String], cwd: &str) -> ApprovalKind {
    // The strictest category any location calls for; `Other` (which asks)
    // if the agent did not say where.
    let cwd = Path::new(cwd);
    let of = |classify: fn(&str, &Path) -> ApprovalKind, usual: ApprovalKind| {
        let mut kinds = locations.iter().map(|l| classify(l, cwd));
        match kinds.next() {
            None => ApprovalKind::Other,
            Some(first) => kinds.fold(first, |a, b| if a == usual { b } else { a }),
        }
    };
    match kind {
        "read" | "search" => of(read_kind, ApprovalKind::Read),
        "edit" | "delete" | "move" => of(write_kind, ApprovalKind::WriteInProject),
        "execute" => ApprovalKind::Shell,
        "fetch" => ApprovalKind::Network,
        _ => ApprovalKind::Other,
    }
}

/// `path` relative to `cwd`, or unchanged if it is elsewhere.
fn relative(path: &str, cwd: &str) -> String {
    let cwd = cwd.replace('\\', "/");
    path.replace('\\', "/")
        .strip_prefix(&format!("{}/", cwd.trim_end_matches('/')))
        .map_or_else(|| path.to_string(), String::from)
}

fn file_edit(c: &Value, cwd: &str) -> AgentEvent {
    let path = c["path"].as_str().unwrap_or_default();
    let old = c["oldText"].as_str().unwrap_or_default();
    let new = c["newText"].as_str().unwrap_or_default();
    let rel = relative(path, cwd);
    let diff = similar::TextDiff::from_lines(old, new)
        .unified_diff()
        .context_radius(3)
        .header(&format!("a/{rel}"), &format!("b/{rel}"))
        .to_string();
    AgentEvent::FileEdit {
        path: rel,
        diff: Some(diff),
    }
}

/// ACP `PromptResponse.usage` (camelCase token counts), when the agent sends it.
fn usage(u: &Value) -> Option<TokenUsage> {
    let n = |k: &str| u.get(k).and_then(Value::as_u64).unwrap_or(0);
    let usage = TokenUsage {
        input_tokens: n("inputTokens"),
        output_tokens: n("outputTokens"),
        cache_read_tokens: n("cachedReadTokens"),
        cache_write_tokens: n("cachedWriteTokens"),
        cost_usd: None,
    };
    (usage != TokenUsage::default()).then_some(usage)
}

/// Readable message and numeric code of a JSON-RPC error. Agents often wrap
/// an upstream API error as JSON text inside the message; unwrap it.
fn error_message(error: Option<&Value>) -> (String, Option<i64>) {
    let Some(e) = error else {
        return ("the agent returned no result".into(), None);
    };
    let code = e.get("code").and_then(Value::as_i64);
    let mut msg = e
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or("unknown error")
        .to_string();
    for _ in 0..4 {
        let Ok(v) = serde_json::from_str::<Value>(msg.trim()) else {
            break;
        };
        match v
            .pointer("/error/message")
            .or_else(|| v.get("message"))
            .and_then(Value::as_str)
        {
            Some(inner) => msg = inner.to_string(),
            None => break,
        }
    }
    (msg, code)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn fixture(name: &str) -> String {
        let p = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/streams/acp")
            .join(name);
        std::fs::read_to_string(p).unwrap()
    }

    /// Replays a recorded session: agent lines (`<<`) go to `on_line`, and the
    /// recorded client actions (`>>`) are re-issued as user inputs.
    fn replay(name: &str, mut c: AcpClient) -> (Vec<AgentEvent>, Vec<Value>) {
        let mut outs = c.start();
        for line in fixture(name).lines() {
            let (dir, body) = line.split_at(3);
            if dir == "<< " {
                outs.extend(c.on_line(body));
                continue;
            }
            let m: Value = serde_json::from_str(body).unwrap();
            match m["method"].as_str() {
                Some("session/prompt") => {
                    let text = m["params"]["prompt"][0]["text"].as_str().unwrap().into();
                    outs.extend(c.on_input(AgentInput::Message(text)));
                }
                Some("session/cancel") => outs.extend(c.on_input(AgentInput::Interrupt)),
                Some(_) => {} // handshake: the client sends its own
                None => {
                    // our recorded answer to a permission request
                    let request_id = outs
                        .iter()
                        .rev()
                        .find_map(|o| match o {
                            Out::Event(AgentEvent::ApprovalRequest { request_id, .. }) => {
                                Some(request_id.clone())
                            }
                            _ => None,
                        })
                        .unwrap();
                    outs.extend(c.on_input(AgentInput::Approve {
                        request_id,
                        approved: true,
                    }));
                }
            }
        }
        let mut events = Vec::new();
        let mut writes = Vec::new();
        for o in outs {
            match o {
                Out::Event(e) => events.push(e),
                Out::Write(w) => writes.push(serde_json::from_str(&w).unwrap()),
                Out::Save { .. } => {}
            }
        }
        (events, writes)
    }

    fn cfg() -> AcpConfig {
        AcpConfig {
            cwd: "C:/work/fx".into(),
            login_hint: "Run `x login`.".into(),
            ..Default::default()
        }
    }

    fn complete(events: &[AgentEvent]) -> Vec<&AgentEvent> {
        events.iter().filter(|e| !e.is_delta()).collect()
    }

    #[test]
    fn kimi_turns_tools_approval_and_cancel() {
        let (events, writes) = replay("kimi_turns.jsonl", AcpClient::new(cfg()));
        let methods: Vec<&str> = writes
            .iter()
            .map(|w| w["method"].as_str().unwrap_or("<response>"))
            .collect();
        assert_eq!(
            methods,
            [
                "initialize",
                "session/new",
                "session/prompt",
                "<response>",
                "session/prompt",
                "session/prompt",
                "session/cancel"
            ]
        );
        assert_eq!(
            writes[3]["result"]["outcome"],
            json!({"outcome": "selected", "optionId": "approve_once"})
        );

        let done: Vec<&AgentEvent> = complete(&events);
        let kinds: Vec<&str> = done.iter().map(|e| e.kind()).collect();
        assert_eq!(
            kinds,
            [
                "started",
                "thinking",
                "tool_call",
                "tool_result",
                "tool_call",
                "approval_request",
                "approval_resolved",
                "tool_result",
                "thinking",
                "text",
                "done",
                "thinking",
                "text",
                "done",
                "thinking",
                "done"
            ]
        );
        assert_eq!(
            done[0],
            &AgentEvent::Started {
                native_session_id: Some("session_545877bf-722b-481a-bc5c-93adf0525aad".into()),
                model: Some("kimi-code/k3.1-pro".into()),
            }
        );
        assert!(matches!(done[2], AgentEvent::ToolCall { name, input, .. }
            if name == "Read" && input == &json!({"path": "hello.txt"})));
        assert!(
            matches!(done[3], AgentEvent::ToolResult { output, is_error: false, .. }
            if output.contains("pineapple"))
        );
        assert!(matches!(done[4], AgentEvent::ToolCall { name, input, .. }
            if name == "Write" && input["path"] == "out.txt"));
        assert!(
            matches!(done[5], AgentEvent::ApprovalRequest { kind: ApprovalKind::WriteInProject, summary, .. }
            if summary.contains("out.txt"))
        );
        assert!(matches!(
            done[6],
            AgentEvent::ApprovalResolved { approved: true, .. }
        ));
        let answer = "The secret word is **pineapple**, and `out.txt` now contains exactly `ok`.";
        assert_eq!(
            done[10],
            &AgentEvent::Done {
                summary: Some(answer.into())
            }
        );
        assert_eq!(done[15], &AgentEvent::Done { summary: None }); // cancelled
        let deltas = events.iter().filter(|e| e.is_delta()).count();
        assert!(deltas > 20, "streamed {deltas} deltas");
    }

    #[test]
    fn gemini_auth_error_is_reported_with_hint() {
        let (events, _) = replay("gemini_unauthenticated.jsonl", AcpClient::new(cfg()));
        assert!(matches!(&events[0], AgentEvent::Started { model: Some(m), .. } if m == "auto"));
        assert!(matches!(&events[1], AgentEvent::Error { message }
            if message.starts_with("API key not valid.") && message.ends_with("Run `x login`.")));
        assert_eq!(events[2], AgentEvent::Done { summary: None });
    }

    #[test]
    fn failed_handshake_answers_later_messages() {
        let mut c = AcpClient::new(cfg());
        c.start();
        c.on_input(AgentInput::Message("first".into()));
        let events = |outs: Vec<Out>| -> Vec<AgentEvent> {
            outs.into_iter()
                .filter_map(|o| match o {
                    Out::Event(e) => Some(e),
                    _ => None,
                })
                .collect()
        };
        let failed = events(
            c.on_line(r#"{"jsonrpc":"2.0","id":1,"error":{"code":-32603,"message":"boom"}}"#),
        );
        assert_eq!(failed.last(), Some(&AgentEvent::Done { summary: None }));
        // A later message must not wait forever for a session that never comes.
        let later = events(c.on_input(AgentInput::Message("again".into())));
        assert!(matches!(&later[0], AgentEvent::Error { .. }));
        assert_eq!(later[1], AgentEvent::Done { summary: None });
    }

    #[test]
    fn approval_kind_compares_on_path_boundaries() {
        let kind = |loc: &str| approval_kind("edit", &[loc.into()], "C:/work/proj");
        assert_eq!(kind("C:/work/proj/src/a.rs"), ApprovalKind::WriteInProject);
        assert_eq!(kind("C:\\work\\proj"), ApprovalKind::WriteInProject);
        assert_eq!(kind("C:/work/proj-evil/a.rs"), ApprovalKind::WriteOutside);
        let edit = |locs: &[&str]| {
            let locs: Vec<String> = locs.iter().map(|l| l.to_string()).collect();
            approval_kind("edit", &locs, "C:/work/proj")
        };
        assert_eq!(edit(&[]), ApprovalKind::Other);
        assert_eq!(edit(&["a.rs", "../b.rs"]), ApprovalKind::WriteOutside);
        assert_eq!(edit(&["a.rs", ".git/config"]), ApprovalKind::Other);
    }

    #[test]
    fn writes_go_through_the_policy_once() {
        let mut c = AcpClient::new(AcpConfig {
            mode: Some("ask".into()),
            ..cfg()
        });
        assert!(matches!(&c.start()[..], [Out::Write(w)] if w.contains(r#""writeTextFile":true"#)));
        let write = |id: u32, path: &str| {
            json!({"jsonrpc": "2.0", "id": id, "method": "fs/write_text_file",
                "params": {"sessionId": "s1", "path": path, "content": "new"}})
            .to_string()
        };
        let answer = |c: &mut AcpClient, id: &str, approved| {
            c.on_input(AgentInput::Approve {
                request_id: id.into(),
                approved,
            })
        };
        let asked = c.on_line(&write(7, "C:/work/fx/src/a.rs"));
        let [
            Out::Event(AgentEvent::ApprovalRequest {
                request_id,
                kind,
                summary,
                ..
            }),
        ] = &asked[..]
        else {
            panic!("{asked:?}")
        };
        assert_eq!(*kind, ApprovalKind::WriteInProject);
        assert_eq!(summary, "Write src/a.rs");
        let outs = answer(&mut c, request_id, true);
        assert!(
            matches!(&outs[0], Out::Save { text, ok, .. } if text == "new" && ok.contains(r#""id":7"#))
        );

        // Denied, or cancelled with the turn: nothing is written.
        let outs = c.on_line(&write(8, "C:/other/a.rs"));
        assert!(
            matches!(&outs[0], Out::Event(AgentEvent::ApprovalRequest { kind, .. })
            if *kind == ApprovalKind::WriteOutside)
        );
        let outs = answer(&mut c, "8|write", false);
        assert!(matches!(&outs[0], Out::Write(w) if w.contains("denied")));

        // The agent asked by itself: one question is enough, for one write.
        let ask = json!({"jsonrpc": "2.0", "id": 9, "method": "session/request_permission", "params": {
            "options": [{"optionId": "y", "kind": "allow_once"}],
            "toolCall": {"toolCallId": "t", "title": "Write", "kind": "edit",
                "locations": [{"path": "C:/work/fx/b.rs"}]}}});
        c.on_line(&ask.to_string());
        answer(&mut c, "9|t", true);
        let direct = c.on_line(&write(10, "C:/work/fx/b.rs"));
        assert!(matches!(&direct[..], [Out::Save { .. }]));
        let again = c.on_line(&write(11, "C:/work/fx/b.rs"));
        assert!(matches!(
            &again[0],
            Out::Event(AgentEvent::ApprovalRequest { .. })
        ));

        let mut plan = AcpClient::new(AcpConfig {
            mode: Some("plan".into()),
            ..cfg()
        });
        assert!(
            matches!(&plan.start()[..], [Out::Write(w)] if w.contains(r#""writeTextFile":false"#))
        );
    }

    #[test]
    fn a_preset_selects_the_mode_in_which_the_agent_asks() {
        let set_up = |mode: Option<&str>, current: &str| {
            let mut c = AcpClient::new(AcpConfig {
                mode: mode.map(String::from),
                ..cfg()
            });
            c.start();
            c.on_line(r#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1}}"#);
            let modes = json!({"availableModes": [{"id": "default"}, {"id": "yolo"}], "currentModeId": current});
            let r =
                json!({"jsonrpc": "2.0", "id": 2, "result": {"sessionId": "s", "modes": modes}});
            c.on_line(&r.to_string()).split_off(1) // after `Started`
        };
        for mode in [None, Some("ask"), Some("full_auto")] {
            assert!(set_up(mode, "default").is_empty());
            assert!(
                matches!(&set_up(mode, "yolo")[..], [Out::Write(w)] if w.contains(r#""modeId":"default""#))
            );
        }
        assert!(matches!(
            &set_up(Some("nope"), "default")[..],
            [Out::Event(AgentEvent::Error { .. })]
        ));
    }

    #[test]
    fn applies_mode_and_model_then_prompts() {
        let mut c = AcpClient::new(AcpConfig {
            mode: Some("yolo".into()),
            model: Some("gemini-2.5-pro".into()),
            ..cfg()
        });
        let take = |outs: Vec<Out>| -> Vec<Value> {
            outs.into_iter()
                .filter_map(|o| match o {
                    Out::Write(w) => Some(serde_json::from_str(&w).unwrap()),
                    _ => None,
                })
                .collect()
        };
        let mut writes = take(c.start());
        writes.extend(take(c.on_input(AgentInput::Message("hi".into()))));
        writes.extend(take(c.on_line(
            r#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1}}"#,
        )));
        writes.extend(take(c.on_line(r#"{"jsonrpc":"2.0","id":2,"result":{"sessionId":"s1","modes":{"availableModes":[{"id":"default"},{"id":"yolo"}],"currentModeId":"default"},"models":{"availableModels":[{"modelId":"gemini-2.5-pro"}],"currentModelId":"auto"}}}"#)));
        assert_eq!(writes.len(), 4, "prompt waits for mode and model");
        writes.extend(take(c.on_line(r#"{"jsonrpc":"2.0","id":3,"result":{}}"#)));
        writes.extend(take(c.on_line(r#"{"jsonrpc":"2.0","id":4,"result":{}}"#)));
        let methods: Vec<&str> = writes
            .iter()
            .map(|w| w["method"].as_str().unwrap())
            .collect();
        assert_eq!(
            methods,
            [
                "initialize",
                "session/new",
                "session/set_mode",
                "session/set_model",
                "session/prompt"
            ]
        );
        assert_eq!(writes[2]["params"]["modeId"], "yolo");
        assert_eq!(writes[4]["params"]["sessionId"], "s1");
    }

    #[test]
    fn offers_our_tools_to_agents_that_support_http() {
        let set_up = |capabilities: &str, resume: Option<&str>| {
            let mut c = AcpClient::new(AcpConfig {
                resume: resume.map(String::from),
                tools: Some(ToolServer {
                    url: "http://127.0.0.1:1/mcp".into(),
                    token: "t".into(),
                }),
                ..cfg()
            });
            c.start();
            let r = format!(
                r#"{{"jsonrpc":"2.0","id":1,"result":{{"agentCapabilities":{capabilities}}}}}"#
            );
            match c.on_line(&r).remove(0) {
                Out::Write(w) => serde_json::from_str::<Value>(&w).unwrap(),
                o => panic!("{o:?}"),
            }
        };
        let http = r#"{"loadSession":true,"mcpCapabilities":{"http":true}}"#;
        for resume in [None, Some("old")] {
            let sent = set_up(http, resume);
            let server = &sent["params"]["mcpServers"][0];
            assert_eq!(server["name"], "omni-code");
            assert_eq!(server["headers"][0]["value"], "Bearer t");
        }
        assert_eq!(set_up("{}", None)["params"]["mcpServers"], json!([]));
    }

    #[test]
    fn recognizes_requests_for_our_tools() {
        let ask = |title: &str, kind: &str| {
            let mut c = AcpClient::new(cfg());
            let r = json!({"jsonrpc": "2.0", "id": 1, "method": "session/request_permission", "params": {
                "options": [], "toolCall": {"toolCallId": "t", "title": title, "kind": kind,
                    "rawInput": {"text": "Uses tabs"}}}});
            match c.on_line(&r.to_string()).pop() {
                Some(Out::Event(AgentEvent::ApprovalRequest { kind, summary, .. })) => {
                    (kind, summary)
                }
                o => panic!("{o:?}"),
            }
        };
        let save = "mcp__omni-code__memory_save";
        let expected = (ApprovalKind::Memory, "Save a note: Uses tabs".to_string());
        assert_eq!(ask(save, "other"), expected);
        assert_eq!(ask(save, "execute").0, ApprovalKind::Shell);
        assert_eq!(
            ask("Run mcp__omni-code__memory_save", "other").0,
            ApprovalKind::Other
        );
    }

    #[test]
    fn resume_loads_without_replaying_history() {
        let mut c = AcpClient::new(AcpConfig {
            resume: Some("old".into()),
            ..cfg()
        });
        c.start();
        let outs = c.on_line(
            r#"{"jsonrpc":"2.0","id":1,"result":{"agentCapabilities":{"loadSession":true}}}"#,
        );
        assert!(matches!(&outs[0], Out::Write(w) if w.contains("session/load")));
        let replayed = c.on_line(r#"{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"old","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"old"}}}}"#);
        assert!(replayed.is_empty());
        let outs = c.on_line(r#"{"jsonrpc":"2.0","id":2,"result":{}}"#);
        assert_eq!(
            outs[0],
            Out::Event(AgentEvent::Started {
                native_session_id: Some("old".into()),
                model: None
            })
        );
    }

    #[test]
    fn unwraps_nested_errors_and_diffs() {
        let e = json!({"code": 1, "message": "{\"error\":{\"message\":\"{\\\"error\\\":{\\\"message\\\":\\\"inner\\\"}}\"}}"});
        assert_eq!(error_message(Some(&e)).0, "inner");
        let ev = file_edit(
            &json!({"path": "C:/work/fx/a.txt", "oldText": "x\n", "newText": "y\n"}),
            "C:/work/fx",
        );
        assert!(matches!(ev, AgentEvent::FileEdit { path, diff: Some(d) }
            if path == "a.txt" && d.contains("-x") && d.contains("+y")));
    }
}
