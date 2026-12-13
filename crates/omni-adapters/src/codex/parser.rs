//! Translates `codex exec --json` lines into AgentEvents.
//!
//! Events: `thread.started`, `turn.started`, `item.started|updated|completed`
//! (item types `agent_message`, `reasoning`, `command_execution`,
//! `file_change`, `mcp_tool_call`, `web_search`, `todo_list`, `error`),
//! `turn.completed` (with usage), `turn.failed`, and top-level `error`.

use omni_core::{AgentEvent, TokenUsage};
use serde_json::{Value, json};
use std::collections::HashSet;

#[derive(Debug, Default)]
pub struct CodexParser {
    model: Option<String>,
    thread_id: Option<String>,
    reported_thread: Option<String>,
    started_items: HashSet<String>,
    summary: Option<String>,
    ended: bool,
}

impl CodexParser {
    /// `thread_id`: the conversation being resumed, if any.
    pub fn new(model: Option<String>, thread_id: Option<String>) -> Self {
        Self {
            model,
            reported_thread: None,
            thread_id,
            ..Default::default()
        }
    }

    pub fn thread_id(&self) -> Option<&str> {
        self.thread_id.as_deref()
    }

    pub fn begin_turn(&mut self) {
        self.started_items.clear();
        self.summary = None;
        self.ended = false;
    }

    /// Whether the current turn already reported `Done`.
    pub fn turn_ended(&self) -> bool {
        self.ended
    }

    pub fn feed(&mut self, line: &str) -> Vec<AgentEvent> {
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            return Vec::new();
        };
        let s = |p: &str| v.pointer(p).and_then(Value::as_str).map(String::from);
        match v["type"].as_str() {
            Some("thread.started") => {
                let id = s("/thread_id");
                if id.is_some() {
                    self.thread_id = id.clone();
                }
                if self.reported_thread == id {
                    return Vec::new();
                }
                self.reported_thread = id.clone();
                vec![AgentEvent::Started {
                    native_session_id: id,
                    model: self.model.clone(),
                }]
            }
            Some("item.started") => self.item_started(&v["item"]).into_iter().collect(),
            Some("item.completed") => self.item_completed(&v["item"]),
            Some("turn.completed") => {
                self.ended = true;
                let u = &v["usage"];
                let n = |k: &str| u.get(k).and_then(Value::as_u64).unwrap_or(0);
                let cached = n("cached_input_tokens");
                vec![
                    AgentEvent::Usage(TokenUsage {
                        input_tokens: n("input_tokens").saturating_sub(cached),
                        output_tokens: n("output_tokens"),
                        cache_read_tokens: cached,
                        cache_write_tokens: 0,
                        cost_usd: None,
                    }),
                    AgentEvent::Done {
                        summary: self.summary.take(),
                    },
                ]
            }
            Some("turn.failed") => {
                self.ended = true;
                let message = s("/error/message").unwrap_or_else(|| "Codex turn failed".into());
                let mut out = error_events(message);
                out.push(AgentEvent::Done { summary: None });
                out
            }
            Some("error") => error_events(s("/message").unwrap_or_else(|| "Codex error".into())),
            _ => Vec::new(), // turn.started, item.updated, unknown
        }
    }

    fn item_started(&mut self, item: &Value) -> Option<AgentEvent> {
        let call = tool_call(item)?;
        self.started_items
            .insert(item["id"].as_str().unwrap_or_default().to_string());
        Some(call)
    }

    fn item_completed(&mut self, item: &Value) -> Vec<AgentEvent> {
        let id = item["id"].as_str().unwrap_or_default().to_string();
        let text = |k: &str| item[k].as_str().unwrap_or_default().to_string();
        let failed = item["status"].as_str() == Some("failed");
        let mut out = Vec::new();
        if !self.started_items.contains(&id)
            && let Some(call) = tool_call(item)
        {
            out.push(call);
        }
        match item["type"].as_str() {
            Some("agent_message") => {
                self.summary = Some(text("text"));
                out.push(AgentEvent::Text {
                    text: text("text"),
                    delta: false,
                });
            }
            Some("reasoning") => out.push(AgentEvent::Thinking {
                text: text("text"),
                delta: false,
            }),
            Some("command_execution") => out.push(AgentEvent::ToolResult {
                call_id: id,
                output: text("aggregated_output"),
                is_error: failed || item["exit_code"].as_i64().is_some_and(|c| c != 0),
            }),
            Some("file_change") => {
                let changes = item["changes"].as_array().cloned().unwrap_or_default();
                let mut lines = Vec::new();
                for c in &changes {
                    let path = c["path"].as_str().unwrap_or_default().to_string();
                    lines.push(format!("{} {path}", c["kind"].as_str().unwrap_or("update")));
                    out.push(AgentEvent::FileEdit { path, diff: None });
                }
                out.push(AgentEvent::ToolResult {
                    call_id: id,
                    output: lines.join("\n"),
                    is_error: failed,
                });
            }
            Some("mcp_tool_call") => {
                let output = match (&item["result"], &item["error"]) {
                    (_, Value::Object(e)) => e
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("error")
                        .into(),
                    (Value::Null, _) => String::new(),
                    (r, _) => mcp_text(r),
                };
                out.push(AgentEvent::ToolResult {
                    call_id: id,
                    output,
                    is_error: failed || item["error"].is_object(),
                });
            }
            Some("web_search") => out.push(AgentEvent::ToolResult {
                call_id: id,
                output: String::new(),
                is_error: failed,
            }),
            Some("todo_list") => {
                let lines: Vec<String> = item["items"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|t| {
                        let mark = if t["completed"].as_bool() == Some(true) {
                            "x"
                        } else {
                            " "
                        };
                        format!("- [{mark}] {}", t["text"].as_str().unwrap_or_default())
                    })
                    .collect();
                out.push(AgentEvent::Thinking {
                    text: format!("Plan:\n{}", lines.join("\n")),
                    delta: false,
                });
            }
            Some("error") => out.push(AgentEvent::Error {
                message: text("message"),
            }),
            _ => {}
        }
        out
    }
}

/// The ToolCall for items that represent tool use.
fn tool_call(item: &Value) -> Option<AgentEvent> {
    let call_id = item["id"].as_str().unwrap_or_default().to_string();
    let (name, input) = match item["type"].as_str()? {
        "command_execution" => ("shell".to_string(), json!({"command": item["command"]})),
        "file_change" => (
            "apply_patch".to_string(),
            json!({"changes": item["changes"]}),
        ),
        "mcp_tool_call" => (
            format!(
                "{}.{}",
                item["server"].as_str().unwrap_or("mcp"),
                item["tool"].as_str().unwrap_or("tool")
            ),
            item.get("arguments").cloned().unwrap_or(Value::Null),
        ),
        "web_search" => ("web_search".to_string(), json!({"query": item["query"]})),
        _ => return None,
    };
    Some(AgentEvent::ToolCall {
        call_id,
        name,
        input,
    })
}

fn mcp_text(r: &Value) -> String {
    let parts: Vec<&str> = r["content"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| c["text"].as_str())
        .collect();
    if parts.is_empty() {
        r.to_string()
    } else {
        parts.join("\n")
    }
}

fn error_events(message: String) -> Vec<AgentEvent> {
    let lower = message.to_lowercase();
    let mut out = Vec::new();
    if lower.contains("rate limit") || lower.contains("usage limit") || lower.contains("429") {
        out.push(AgentEvent::RateLimit {
            message: message.clone(),
            resets_at: None,
        });
    }
    out.push(AgentEvent::Error { message });
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> String {
        let p = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/streams/codex")
            .join(name);
        std::fs::read_to_string(p).unwrap()
    }

    #[test]
    fn exec_turn() {
        let mut p = CodexParser::new(Some("gpt-5-codex".into()), None);
        p.begin_turn();
        let events: Vec<AgentEvent> = fixture("exec_turn.jsonl")
            .lines()
            .flat_map(|l| p.feed(l))
            .collect();
        let kinds: Vec<&str> = events.iter().map(|e| e.kind()).collect();
        assert_eq!(
            kinds,
            [
                "started",
                "thinking",
                "tool_call",
                "tool_result",
                "tool_call",
                "file_edit",
                "tool_result",
                "text",
                "usage",
                "done"
            ]
        );
        assert_eq!(p.thread_id(), Some("0199a213-81c0-7800-8aa1-bbab2a035a53"));
        assert!(p.turn_ended());
        assert!(
            matches!(&events[3], AgentEvent::ToolResult { output, is_error: false, .. }
            if output.contains("pineapple"))
        );
        assert!(matches!(&events[8], AgentEvent::Usage(u)
            if u.input_tokens == 2000 && u.cache_read_tokens == 8000 && u.output_tokens == 120));
        assert!(
            matches!(&events[9], AgentEvent::Done { summary: Some(s) } if s.contains("pineapple"))
        );

        // A resumed turn reports the same thread only once.
        p.begin_turn();
        assert!(
            p.feed(
                r#"{"type":"thread.started","thread_id":"0199a213-81c0-7800-8aa1-bbab2a035a53"}"#
            )
            .is_empty()
        );
    }

    #[test]
    fn failures_and_rate_limits() {
        let mut p = CodexParser::new(None, None);
        let ev =
            p.feed(r#"{"type":"turn.failed","error":{"message":"You've hit your usage limit."}}"#);
        assert_eq!(
            ev.iter().map(|e| e.kind()).collect::<Vec<_>>(),
            ["rate_limit", "error", "done"]
        );
        let ev = p.feed(r#"{"type":"item.completed","item":{"id":"i9","type":"command_execution","command":"false","aggregated_output":"","exit_code":1,"status":"failed"}}"#);
        assert!(matches!(
            &ev[1],
            AgentEvent::ToolResult { is_error: true, .. }
        ));
    }
}
