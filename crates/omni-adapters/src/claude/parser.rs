//! Translates Claude Code `--output-format stream-json` lines into AgentEvents.
//!
//! Works on `serde_json::Value` rather than strict structs so new or renamed
//! fields in future CLI versions degrade to "ignored" instead of parse errors.
//! Reference streams live in `fixtures/streams/claude/`.

use omni_core::{AgentEvent, QuotaWindow, TokenUsage};
use serde_json::Value;

#[derive(Debug, Default)]
pub struct ClaudeParser {
    /// `system/init` repeats every turn; only report a new conversation id.
    last_session_id: Option<String>,
}

impl ClaudeParser {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn feed(&mut self, line: &str) -> Vec<AgentEvent> {
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            return Vec::new(); // non-JSON noise on stdout
        };
        // Events from subagents (Task tool) carry their parent tool id; the
        // parent's ToolCall/ToolResult already summarize them.
        if v.get("parent_tool_use_id").is_some_and(|p| !p.is_null()) {
            return Vec::new();
        }
        match str_at(&v, "type") {
            Some("system") => self.system(&v),
            Some("stream_event") => stream_event(&v).into_iter().collect(),
            Some("assistant") => assistant(&v),
            Some("user") => user(&v),
            Some("rate_limit_event") => rate_limit(&v),
            Some("result") => result(&v),
            Some("control_response") => control_response(&v).into_iter().collect(),
            _ => Vec::new(),
        }
    }

    fn system(&mut self, v: &Value) -> Vec<AgentEvent> {
        if str_at(v, "subtype") != Some("init") {
            return Vec::new();
        }
        let sid = str_at(v, "session_id").map(String::from);
        if sid.is_some() && sid == self.last_session_id {
            return Vec::new();
        }
        self.last_session_id.clone_from(&sid);
        vec![AgentEvent::Started {
            native_session_id: sid,
            model: str_at(v, "model").map(String::from),
        }]
    }
}

fn stream_event(v: &Value) -> Option<AgentEvent> {
    let ev = v.get("event")?;
    if str_at(ev, "type")? != "content_block_delta" {
        return None;
    }
    let delta = ev.get("delta")?;
    match str_at(delta, "type")? {
        "text_delta" => Some(AgentEvent::Text {
            text: str_at(delta, "text")?.to_string(),
            delta: true,
        }),
        "thinking_delta" => Some(AgentEvent::Thinking {
            text: str_at(delta, "thinking")?.to_string(),
            delta: true,
        }),
        _ => None, // input_json_delta: the complete tool input arrives in `assistant`
    }
}

fn assistant(v: &Value) -> Vec<AgentEvent> {
    content_blocks(v)
        .filter_map(|b| match str_at(b, "type")? {
            "text" => Some(AgentEvent::Text {
                text: str_at(b, "text")?.to_string(),
                delta: false,
            }),
            "thinking" => {
                let text = str_at(b, "thinking")?;
                (!text.is_empty()).then(|| AgentEvent::Thinking {
                    text: text.to_string(),
                    delta: false,
                })
            }
            "tool_use" => Some(AgentEvent::ToolCall {
                call_id: str_at(b, "id")?.to_string(),
                name: str_at(b, "name")?.to_string(),
                input: b.get("input").cloned().unwrap_or(Value::Null),
            }),
            _ => None,
        })
        .collect()
}

fn user(v: &Value) -> Vec<AgentEvent> {
    // Plain-string content is an echo of our own message; we already logged it.
    content_blocks(v)
        .filter(|b| str_at(b, "type") == Some("tool_result"))
        .filter_map(|b| {
            Some(AgentEvent::ToolResult {
                call_id: str_at(b, "tool_use_id")?.to_string(),
                output: flatten_content(b.get("content")),
                is_error: b.get("is_error").and_then(Value::as_bool).unwrap_or(false),
            })
        })
        .collect()
}

fn rate_limit(v: &Value) -> Vec<AgentEvent> {
    let Some(info) = v.get("rate_limit_info") else {
        return Vec::new();
    };
    let resets_at = |o: &Value| {
        o.get("resetsAt")
            .and_then(Value::as_i64)
            .and_then(|s| chrono::DateTime::from_timestamp(s, 0))
    };
    let mut out = Vec::new();
    let windows: Vec<_> = info
        .get("unifiedWindows")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .filter_map(|(name, w)| {
            Some(QuotaWindow {
                name: name.clone(),
                used: w.get("utilization")?.as_f64()?,
                resets_at: resets_at(w),
            })
        })
        .collect();
    if !windows.is_empty() {
        out.push(AgentEvent::Quota { windows });
    }
    let status = str_at(info, "status").unwrap_or("");
    // Extra usage bought on top of the subscription keeps Claude working.
    let overage = info.get("isUsingOverage").and_then(Value::as_bool) == Some(true);
    if !status.starts_with("allowed") && !overage {
        let window = str_at(info, "rateLimitType").unwrap_or("usage");
        out.push(AgentEvent::RateLimit {
            message: format!("Claude's {} limit is used up", window.replace('_', " ")),
            resets_at: resets_at(info).map(|t| t.to_rfc3339()),
        });
    }
    out
}

fn result(v: &Value) -> Vec<AgentEvent> {
    let mut out = Vec::with_capacity(3);
    if let Some(u) = usage(v) {
        out.push(AgentEvent::Usage(u));
    }
    let text = str_at(v, "result").map(String::from);
    if v.get("is_error").and_then(Value::as_bool).unwrap_or(false) {
        let message = text
            .clone()
            .filter(|t| !t.is_empty())
            .or_else(|| {
                v.get("errors")
                    .and_then(Value::as_array)
                    .map(|a| {
                        a.iter()
                            .filter_map(Value::as_str)
                            .collect::<Vec<_>>()
                            .join("\n")
                    })
                    .filter(|s| !s.is_empty())
            })
            .unwrap_or_else(|| str_at(v, "subtype").unwrap_or("error").replace('_', " "));
        out.push(AgentEvent::Error { message });
        out.push(AgentEvent::Done { summary: None });
    } else {
        out.push(AgentEvent::Done { summary: text });
    }
    out
}

/// Per-turn usage: prefer `model_usage_since_last_result` (summed over models,
/// correct for multi-turn processes) and fall back to the top-level fields.
fn usage(v: &Value) -> Option<TokenUsage> {
    let n = |o: &Value, k: &str| o.get(k).and_then(Value::as_u64).unwrap_or(0);
    if let Some(models) = v
        .get("model_usage_since_last_result")
        .and_then(Value::as_object)
        .filter(|m| !m.is_empty())
    {
        let mut u = TokenUsage::default();
        let mut cost = 0.0;
        for m in models.values() {
            u.input_tokens += n(m, "inputTokens");
            u.output_tokens += n(m, "outputTokens");
            u.cache_read_tokens += n(m, "cacheReadInputTokens");
            u.cache_write_tokens += n(m, "cacheCreationInputTokens");
            cost += m.get("costUSD").and_then(Value::as_f64).unwrap_or(0.0);
        }
        u.cost_usd = Some(cost);
        return Some(u);
    }
    let usage = v.get("usage")?;
    Some(TokenUsage {
        input_tokens: n(usage, "input_tokens"),
        output_tokens: n(usage, "output_tokens"),
        cache_read_tokens: n(usage, "cache_read_input_tokens"),
        cache_write_tokens: n(usage, "cache_creation_input_tokens"),
        cost_usd: v.get("total_cost_usd").and_then(Value::as_f64),
    })
}

fn control_response(v: &Value) -> Option<AgentEvent> {
    let r = v.get("response")?;
    (str_at(r, "subtype")? == "error").then(|| AgentEvent::Error {
        message: str_at(r, "error")
            .unwrap_or("control request failed")
            .to_string(),
    })
}

fn content_blocks(v: &Value) -> impl Iterator<Item = &Value> {
    v.pointer("/message/content")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
}

fn flatten_content(c: Option<&Value>) -> String {
    match c {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(parts)) => parts
            .iter()
            .map(|p| match str_at(p, "type") {
                Some("text") => str_at(p, "text").unwrap_or("").to_string(),
                Some(other) => format!("[{other}]"),
                None => String::new(),
            })
            .collect::<Vec<_>>()
            .join("\n"),
        Some(Value::Null) | None => String::new(),
        Some(other) => other.to_string(),
    }
}

fn str_at<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(Value::as_str)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn fixture(name: &str) -> Vec<AgentEvent> {
        let path = format!(
            "{}/../../fixtures/streams/claude/{name}",
            env!("CARGO_MANIFEST_DIR")
        );
        let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path}: {e}"));
        let mut p = ClaudeParser::new();
        text.lines().flat_map(|l| p.feed(l)).collect()
    }

    fn persisted(evs: &[AgentEvent]) -> Vec<&AgentEvent> {
        evs.iter().filter(|e| !e.is_delta()).collect()
    }

    #[test]
    fn read_file_turn() {
        let mut evs = fixture("read_file.jsonl");
        let quota = evs.iter().position(|e| e.kind() == "quota").unwrap();
        let AgentEvent::Quota { windows } = evs.remove(quota) else {
            panic!()
        };
        let used: Vec<_> = windows.iter().map(|w| (w.name.as_str(), w.used)).collect();
        assert_eq!(used, [("five_hour", 0.08), ("seven_day", 0.6)]);
        assert!(windows.iter().all(|w| w.resets_at.is_some()));
        let kept = persisted(&evs);
        let kinds: Vec<_> = kept.iter().map(|e| e.kind()).collect();
        assert_eq!(
            kinds,
            [
                "started",
                "tool_call",
                "tool_result",
                "text",
                "usage",
                "done"
            ]
        );

        assert!(
            matches!(kept[0], AgentEvent::Started { native_session_id: Some(id), model: Some(m) }
            if id == "81e4cbd0-ffe5-4a98-a79d-507574bce376" && m == "claude-haiku-5-5")
        );
        let AgentEvent::ToolCall {
            call_id,
            name,
            input,
        } = kept[1]
        else {
            panic!()
        };
        assert_eq!(name, "Read");
        assert_eq!(input["file_path"], r"C:\work\fx\note.txt");
        let AgentEvent::ToolResult {
            call_id: rid,
            output,
            is_error,
        } = kept[2]
        else {
            panic!()
        };
        assert_eq!(rid, call_id);
        assert!(output.contains("magic number: 4242"));
        assert!(!is_error);
        assert_eq!(
            kept[3],
            &AgentEvent::Text {
                text: "4242".into(),
                delta: false
            }
        );
        let AgentEvent::Usage(u) = kept[4] else {
            panic!()
        };
        assert_eq!((u.input_tokens, u.output_tokens), (4, 95));
        assert_eq!((u.cache_read_tokens, u.cache_write_tokens), (54997, 24427));
        assert!((u.cost_usd.unwrap() - 0.00548327).abs() < 1e-9);
        assert_eq!(
            kept[5],
            &AgentEvent::Done {
                summary: Some("4242".into())
            }
        );

        // streamed deltas add up to the final text
        let streamed: String = evs
            .iter()
            .filter_map(|e| match e {
                AgentEvent::Text { text, delta: true } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(streamed, "4242");
    }

    #[test]
    fn multi_turn_reports_one_start_and_two_turns() {
        let evs = fixture("interrupt_multi_turn.jsonl");
        let count = |k: &str| evs.iter().filter(|e| e.kind() == k).count();
        assert_eq!(
            count("started"),
            1,
            "init repeats per turn but id is unchanged"
        );
        assert_eq!(count("done"), 2);
        assert_eq!(count("usage"), 2);
        assert_eq!(count("error"), 0, "successful control_response is silent");
        assert!(matches!(evs.iter().rev().find(|e| e.kind() == "done"),
            Some(AgentEvent::Done { summary: Some(s) }) if s == "ok"));
    }

    #[test]
    fn errors_rate_limits_and_noise() {
        let mut p = ClaudeParser::new();
        assert!(p.feed("not json").is_empty());
        assert!(p.feed(r#"{"type":"something_new"}"#).is_empty());

        let rl = json!({"type":"rate_limit_event","rate_limit_info":{
            "status":"rejected","rateLimitType":"five_hour","resetsAt":1797174000}});
        let ev = p.feed(&rl.to_string());
        let [
            AgentEvent::RateLimit {
                message,
                resets_at: Some(at),
            },
        ] = ev.as_slice()
        else {
            panic!("{ev:?}")
        };
        assert!(message.contains("five hour"));
        assert!(at.starts_with("2026-12-13T"));
        let mut over = rl.clone();
        over["rate_limit_info"]["isUsingOverage"] = json!(true);
        assert!(p.feed(&over.to_string()).is_empty());
        let ok = json!({"type":"rate_limit_event","rate_limit_info":{"status":"allowed_warning"}});
        assert!(p.feed(&ok.to_string()).is_empty());

        let failed = json!({"type":"result","subtype":"error_during_execution","is_error":true,
            "total_cost_usd":0.01,"usage":{"input_tokens":1,"output_tokens":2}});
        let ev = p.feed(&failed.to_string());
        assert_eq!(ev.len(), 3);
        assert!(
            matches!(&ev[0], AgentEvent::Usage(u) if u.output_tokens == 2 && u.cost_usd == Some(0.01))
        );
        assert_eq!(
            ev[1],
            AgentEvent::Error {
                message: "error during execution".into()
            }
        );
        assert_eq!(ev[2], AgentEvent::Done { summary: None });

        let tool_err = json!({"type":"user","message":{"role":"user","content":[
            {"type":"tool_result","tool_use_id":"t1","is_error":true,
             "content":[{"type":"text","text":"denied"},{"type":"image"}]}]}});
        assert_eq!(
            p.feed(&tool_err.to_string()),
            [AgentEvent::ToolResult {
                call_id: "t1".into(),
                output: "denied\n[image]".into(),
                is_error: true
            }]
        );

        let sub = json!({"type":"assistant","parent_tool_use_id":"toolu_x",
            "message":{"content":[{"type":"text","text":"subagent"}]}});
        assert!(p.feed(&sub.to_string()).is_empty());
    }
}
