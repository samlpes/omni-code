//! Streaming `POST {base}/chat/completions` (OpenAI Chat Completions, as
//! implemented by DeepSeek, Moonshot, OpenRouter, Ollama, ...).

use futures_util::StreamExt;
use omni_core::{AgentEvent, TokenUsage};
use serde_json::{Value, json};
use tokio::sync::mpsc;

#[derive(Debug, Default)]
pub struct Completion {
    pub text: String,
    pub reasoning: String,
    pub calls: Vec<Call>,
    pub usage: Option<TokenUsage>,
}

#[derive(Debug, Default, Clone)]
pub struct Call {
    pub id: String,
    pub name: String,
    pub arguments: String,
}

#[derive(Debug)]
pub enum ApiError {
    Http { status: u16, message: String },
    Network(String),
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Http { status, message } => write!(f, "HTTP {status}: {message}"),
            Self::Network(m) => f.write_str(m),
        }
    }
}

pub struct Request<'a> {
    pub base_url: &'a str,
    pub key: Option<&'a str>,
    pub model: &'a str,
    pub messages: Vec<Value>,
    pub tools: &'a Value,
}

pub fn url(base: &str, path: &str) -> String {
    format!("{}/{path}", base.trim_end_matches('/'))
}

/// Sends one request and streams text/reasoning deltas to `events`.
pub async fn complete(
    client: &reqwest::Client,
    req: Request<'_>,
    events: &mpsc::Sender<AgentEvent>,
) -> Result<Completion, ApiError> {
    let body = json!({
        "model": req.model,
        "messages": req.messages,
        "tools": req.tools,
        "stream": true,
        "stream_options": {"include_usage": true},
    });
    let mut rb = client
        .post(url(req.base_url, "chat/completions"))
        .json(&body);
    if let Some(k) = req.key {
        rb = rb.bearer_auth(k);
    }
    let resp = rb
        .send()
        .await
        .map_err(|e| ApiError::Network(format!("cannot reach {}: {e}", req.base_url)))?;
    let status = resp.status();
    if !status.is_success() {
        let text = resp.text().await.unwrap_or_default();
        return Err(ApiError::Http {
            status: status.as_u16(),
            message: error_text(&text),
        });
    }

    let mut out = Completion::default();
    let mut buf: Vec<u8> = Vec::new();
    let mut stream = resp.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|e| ApiError::Network(format!("stream interrupted: {e}")))?;
        buf.extend_from_slice(&chunk);
        while let Some(pos) = buf.iter().position(|&b| b == b'\n') {
            let line: Vec<u8> = buf.drain(..=pos).collect();
            let line = String::from_utf8_lossy(&line);
            let Some(data) = line.trim().strip_prefix("data:") else {
                continue; // comments, event names, keep-alives
            };
            let data = data.trim();
            if data == "[DONE]" {
                return Ok(out);
            }
            let Ok(v) = serde_json::from_str::<Value>(data) else {
                continue;
            };
            if v.get("error").is_some() {
                return Err(ApiError::Http {
                    status: 200,
                    message: error_text(data),
                });
            }
            for ev in apply_chunk(&mut out, &v) {
                let _ = events.send(ev).await;
            }
        }
    }
    Ok(out)
}

/// Folds one stream chunk into `out`; returns the deltas to show.
pub fn apply_chunk(out: &mut Completion, v: &Value) -> Vec<AgentEvent> {
    let mut deltas = Vec::new();
    if let Some(u) = v.get("usage").filter(|u| u.is_object()) {
        out.usage = Some(usage(u));
    }
    let Some(delta) = v.pointer("/choices/0/delta") else {
        return deltas;
    };
    let reasoning = delta
        .get("reasoning_content")
        .or_else(|| delta.get("reasoning"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());
    if let Some(r) = reasoning {
        out.reasoning.push_str(r);
        deltas.push(AgentEvent::Thinking {
            text: r.into(),
            delta: true,
        });
    }
    if let Some(t) = delta
        .get("content")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        out.text.push_str(t);
        deltas.push(AgentEvent::Text {
            text: t.into(),
            delta: true,
        });
    }
    for tc in delta["tool_calls"].as_array().into_iter().flatten() {
        let id = tc["id"].as_str().filter(|s| !s.is_empty());
        let idx = match tc["index"].as_u64() {
            Some(i) => i as usize,
            // No index (some servers): a new id starts a new call.
            None if id.is_some_and(|id| out.calls.last().is_none_or(|c| c.id != id)) => {
                out.calls.len()
            }
            None => out.calls.len().saturating_sub(1),
        };
        while out.calls.len() <= idx {
            out.calls.push(Call::default());
        }
        let call = &mut out.calls[idx];
        if let Some(id) = id {
            call.id = id.into();
        }
        if let Some(n) = tc.pointer("/function/name").and_then(Value::as_str) {
            call.name.push_str(n);
        }
        if let Some(a) = tc.pointer("/function/arguments").and_then(Value::as_str) {
            call.arguments.push_str(a);
        }
    }
    deltas
}

fn usage(u: &Value) -> TokenUsage {
    let n = |p: &str| u.pointer(p).and_then(Value::as_u64).unwrap_or(0);
    // OpenAI reports cached prompt tokens in details, DeepSeek as cache hits.
    let cached = n("/prompt_tokens_details/cached_tokens").max(n("/prompt_cache_hit_tokens"));
    TokenUsage {
        input_tokens: n("/prompt_tokens").saturating_sub(cached),
        output_tokens: n("/completion_tokens"),
        cache_read_tokens: cached,
        cache_write_tokens: 0,
        cost_usd: u.get("cost").and_then(Value::as_f64), // OpenRouter
    }
}

/// The `error.message` of an error body, or the raw body.
fn error_text(body: &str) -> String {
    serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|v| {
            v.pointer("/error/message")
                .or_else(|| v.get("message"))
                .or_else(|| v.get("error"))
                .and_then(Value::as_str)
                .map(String::from)
        })
        .unwrap_or_else(|| body.chars().take(500).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folds_chunks() {
        let mut c = Completion::default();
        for chunk in [
            json!({"choices":[{"delta":{"reasoning_content":"hm"}}]}),
            json!({"choices":[{"delta":{"content":"Hi"}}]}),
            json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"c1","function":{"name":"read_file","arguments":"{\"pa"}}]}}]}),
            json!({"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"th\":\"a\"}"}}]}}]}),
            json!({"choices":[],"usage":{"prompt_tokens":100,"completion_tokens":7,"prompt_tokens_details":{"cached_tokens":60}}}),
        ] {
            apply_chunk(&mut c, &chunk);
        }
        assert_eq!((c.reasoning.as_str(), c.text.as_str()), ("hm", "Hi"));
        assert_eq!(c.calls.len(), 1);
        assert_eq!(c.calls[0].arguments, r#"{"path":"a"}"#);
        let u = c.usage.unwrap();
        assert_eq!(
            (u.input_tokens, u.cache_read_tokens, u.output_tokens),
            (40, 60, 7)
        );
    }

    #[test]
    fn error_bodies() {
        assert_eq!(error_text(r#"{"error":{"message":"bad key"}}"#), "bad key");
        assert_eq!(error_text("plain"), "plain");
    }
}
