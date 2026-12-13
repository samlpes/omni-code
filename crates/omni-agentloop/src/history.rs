//! Chat Completions message history, rebuilt from a session's event log.
//!
//! HTTP APIs keep no server-side conversation, so on resume the logged
//! `AgentEvent`s are folded back into `user` / `assistant` / `tool` messages.

use omni_core::AgentEvent;
use serde_json::{Value, json};

#[derive(Default)]
struct Assistant {
    text: String,
    calls: Vec<Value>,
}

impl Assistant {
    fn flush(&mut self, out: &mut Vec<Value>) {
        let a = std::mem::take(self);
        if a.text.is_empty() && a.calls.is_empty() {
            return;
        }
        out.push(assistant_message(&a.text, a.calls));
    }
}

pub fn assistant_message(text: &str, calls: Vec<Value>) -> Value {
    let mut m = json!({"role": "assistant", "content": if text.is_empty() { Value::Null } else { json!(text) }});
    if !calls.is_empty() {
        m["tool_calls"] = Value::Array(calls);
    }
    m
}

pub fn tool_call(id: &str, name: &str, arguments: &str) -> Value {
    json!({"id": id, "type": "function", "function": {"name": name, "arguments": arguments}})
}

pub fn rebuild(events: &[AgentEvent]) -> Vec<Value> {
    let mut out = Vec::new();
    let mut cur = Assistant::default();
    for ev in events {
        match ev {
            AgentEvent::User { text } => {
                cur.flush(&mut out);
                out.push(json!({"role": "user", "content": text}));
            }
            AgentEvent::Text { text, delta: false } => {
                if !cur.calls.is_empty() {
                    cur.flush(&mut out);
                }
                cur.text.push_str(text);
            }
            AgentEvent::ToolCall {
                call_id,
                name,
                input,
            } => cur.calls.push(tool_call(call_id, name, &input.to_string())),
            AgentEvent::ToolResult {
                call_id, output, ..
            } => {
                cur.flush(&mut out);
                out.push(json!({"role": "tool", "tool_call_id": call_id, "content": output}));
            }
            _ => {}
        }
    }
    cur.flush(&mut out);
    repair(&mut out);
    out
}

/// Every assistant tool call must be answered by a `tool` message before the
/// next request; calls cut off by an interrupt or crash get a placeholder.
pub fn repair(msgs: &mut Vec<Value>) {
    let mut i = 0;
    while i < msgs.len() {
        let ids: Vec<String> = msgs[i]["tool_calls"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|c| c["id"].as_str().map(String::from))
            .collect();
        i += 1;
        if ids.is_empty() {
            continue;
        }
        let mut answered = Vec::new();
        while i < msgs.len() && msgs[i]["role"] == "tool" {
            answered.push(
                msgs[i]["tool_call_id"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string(),
            );
            i += 1;
        }
        for id in ids.iter().filter(|id| !answered.contains(id)) {
            msgs.insert(
                i,
                json!({"role": "tool", "tool_call_id": id, "content": "(interrupted before it ran)"}),
            );
            i += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rebuilds_turns_and_repairs_interrupted_calls() {
        let events = vec![
            AgentEvent::Started {
                native_session_id: None,
                model: None,
            },
            AgentEvent::User { text: "hi".into() },
            AgentEvent::Text {
                text: "looking".into(),
                delta: false,
            },
            AgentEvent::ToolCall {
                call_id: "c1".into(),
                name: "read_file".into(),
                input: json!({"path": "a"}),
            },
            AgentEvent::ToolCall {
                call_id: "c2".into(),
                name: "list_dir".into(),
                input: json!({}),
            },
            AgentEvent::ToolResult {
                call_id: "c1".into(),
                output: "x".into(),
                is_error: false,
            },
            AgentEvent::User {
                text: "again".into(),
            },
        ];
        let m = rebuild(&events);
        let roles: Vec<&str> = m.iter().map(|m| m["role"].as_str().unwrap()).collect();
        assert_eq!(roles, ["user", "assistant", "tool", "tool", "user"]);
        assert_eq!(m[1]["content"], "looking");
        assert_eq!(
            m[1]["tool_calls"][0]["function"]["arguments"],
            r#"{"path":"a"}"#
        );
        assert_eq!(m[3]["tool_call_id"], "c2"); // placeholder for the unanswered call
    }
}
