//! End-to-end agent loop against a mock OpenAI-compatible server.

use omni_adapters::{AgentAdapter, AgentInput, AgentSession, SessionSpec};
use omni_agentloop::ApiAdapter;
use omni_core::{AgentEvent, Endpoint, SessionOptions};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

/// Serves canned responses in order and records each request body.
struct Mock {
    url: String,
    bodies: Arc<Mutex<Vec<Value>>>,
}

fn sse(chunks: &[Value]) -> (u16, String) {
    let mut s: String = chunks.iter().map(|c| format!("data: {c}\n\n")).collect();
    s.push_str("data: [DONE]\n\n");
    (200, s)
}

async fn mock(responses: Vec<(u16, String)>) -> Mock {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let bodies = Arc::new(Mutex::new(Vec::new()));
    let rec = bodies.clone();
    tokio::spawn(async move {
        for (status, body) in responses {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = Vec::new();
            let mut tmp = [0u8; 8192];
            let (head_end, len) = loop {
                let n = sock.read(&mut tmp).await.unwrap();
                buf.extend_from_slice(&tmp[..n]);
                if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    let head = String::from_utf8_lossy(&buf[..p]).to_lowercase();
                    let len = head
                        .lines()
                        .find_map(|l| l.strip_prefix("content-length:"))
                        .map_or(0, |v| v.trim().parse().unwrap());
                    break (p + 4, len);
                }
            };
            while buf.len() < head_end + len {
                let n = sock.read(&mut tmp).await.unwrap();
                buf.extend_from_slice(&tmp[..n]);
            }
            rec.lock()
                .unwrap()
                .push(serde_json::from_slice(&buf[head_end..head_end + len]).unwrap());
            let ctype = if status == 200 {
                "text/event-stream"
            } else {
                "application/json"
            };
            let resp = format!(
                "HTTP/1.1 {status} X\r\ncontent-type: {ctype}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            sock.write_all(resp.as_bytes()).await.unwrap();
            let _ = sock.shutdown().await;
        }
    });
    Mock { url, bodies }
}

fn adapter(url: &str) -> ApiAdapter {
    ApiAdapter::new(
        Endpoint {
            name: "mock".into(),
            base_url: url.into(),
            models: vec!["m1".into()],
        },
        Arc::new(|_| Some("sk-test".into())),
    )
}

async fn until_done(s: &mut AgentSession) -> Vec<AgentEvent> {
    let mut out = Vec::new();
    loop {
        let ev = tokio::time::timeout(Duration::from_secs(10), s.events.recv())
            .await
            .expect("timed out")
            .expect("stream ended");
        let done = matches!(
            ev,
            AgentEvent::Done { .. } | AgentEvent::ApprovalRequest { .. }
        );
        if !ev.is_delta() {
            out.push(ev);
        }
        if done {
            return out;
        }
    }
}

fn kinds(evs: &[AgentEvent]) -> Vec<&'static str> {
    evs.iter().map(|e| e.kind()).collect()
}

#[tokio::test]
async fn tool_round_trip() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("hello.txt"),
        "The secret word is pineapple.\n",
    )
    .unwrap();
    let m = mock(vec![
        sse(&[
            json!({"choices":[{"delta":{"reasoning_content":"Need the file."}}]}),
            json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"c1","type":"function","function":{"name":"read_file","arguments":""}}]}}]}),
            json!({"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"{\"path\":\"hello.txt\"}"}}]}}]}),
            json!({"choices":[],"usage":{"prompt_tokens":50,"completion_tokens":5}}),
        ]),
        sse(&[
            json!({"choices":[{"delta":{"content":"It is "}}]}),
            json!({"choices":[{"delta":{"content":"pineapple."}}]}),
            json!({"choices":[],"usage":{"prompt_tokens":80,"completion_tokens":4}}),
        ]),
    ])
    .await;
    let mut s = adapter(&m.url)
        .start(SessionSpec {
            cwd: dir.path().into(),
            ..Default::default()
        })
        .await
        .unwrap();
    s.input
        .send(AgentInput::Message("What is the word?".into()))
        .unwrap();
    let evs = until_done(&mut s).await;
    assert_eq!(
        kinds(&evs),
        [
            "started",
            "thinking",
            "tool_call",
            "tool_result",
            "text",
            "usage",
            "done"
        ]
    );
    assert!(
        matches!(&evs[3], AgentEvent::ToolResult { output, is_error: false, .. }
        if output == "1\tThe secret word is pineapple.")
    );
    assert!(
        matches!(&evs[5], AgentEvent::Usage(u) if u.input_tokens == 130 && u.output_tokens == 9)
    );
    assert_eq!(
        evs[6],
        AgentEvent::Done {
            summary: Some("It is pineapple.".into())
        }
    );

    let bodies = m.bodies.lock().unwrap().clone();
    assert_eq!(bodies[0]["model"], "m1");
    assert_eq!(bodies[0]["messages"][0]["role"], "system");
    let second = bodies[1]["messages"].as_array().unwrap();
    let tool = second.last().unwrap();
    assert_eq!(tool["role"], "tool");
    assert_eq!(tool["tool_call_id"], "c1");
    assert_eq!(second[second.len() - 2]["tool_calls"][0]["id"], "c1");

    s.input.send(AgentInput::Shutdown).unwrap();
    let mut last = None;
    while let Some(ev) = s.events.recv().await {
        last = Some(ev);
    }
    assert_eq!(last, Some(AgentEvent::Exited { code: Some(0) }));
}

#[tokio::test]
async fn shell_needs_approval_and_denial_is_reported() {
    let dir = tempfile::tempdir().unwrap();
    let m = mock(vec![
        sse(&[
            json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"c9","function":{"name":"run_shell","arguments":"{\"command\":\"echo hi\"}"}}]}}]}),
        ]),
        sse(&[json!({"choices":[{"delta":{"content":"OK, I won't."}}]})]),
    ])
    .await;
    let mut s = adapter(&m.url)
        .start(SessionSpec {
            cwd: dir.path().into(),
            options: SessionOptions {
                permission_mode: Some("auto_edit".into()),
            },
            ..Default::default()
        })
        .await
        .unwrap();
    s.input.send(AgentInput::Message("run it".into())).unwrap();
    let evs = until_done(&mut s).await;
    let Some(AgentEvent::ApprovalRequest {
        request_id,
        summary,
        ..
    }) = evs.last()
    else {
        panic!("expected an approval request: {evs:?}");
    };
    assert_eq!(summary, "Run: echo hi");
    s.input
        .send(AgentInput::Approve {
            request_id: request_id.clone(),
            approved: false,
        })
        .unwrap();
    let evs = until_done(&mut s).await;
    assert_eq!(
        kinds(&evs),
        ["approval_resolved", "tool_result", "text", "done"]
    );
    assert!(matches!(
        &evs[1],
        AgentEvent::ToolResult { is_error: true, .. }
    ));
}

#[tokio::test]
async fn oversized_sse_line_is_reported() {
    let dir = tempfile::tempdir().unwrap();
    let body = format!("data: {}\n\n", "x".repeat(1024 * 1024 + 1));
    let m = mock(vec![(200, body)]).await;
    let mut s = adapter(&m.url)
        .start(SessionSpec {
            cwd: dir.path().into(),
            ..Default::default()
        })
        .await
        .unwrap();
    s.input.send(AgentInput::Message("hi".into())).unwrap();
    let evs = until_done(&mut s).await;
    assert_eq!(kinds(&evs), ["started", "error", "done"]);
    assert!(
        matches!(&evs[1], AgentEvent::Error { message } if message.contains("SSE line exceeds"))
    );
}

#[tokio::test]
async fn rate_limit_is_reported() {
    let dir = tempfile::tempdir().unwrap();
    let m = mock(vec![(
        429,
        r#"{"error":{"message":"Rate limit reached"}}"#.into(),
    )])
    .await;
    let mut s = adapter(&m.url)
        .start(SessionSpec {
            cwd: dir.path().into(),
            ..Default::default()
        })
        .await
        .unwrap();
    s.input.send(AgentInput::Message("hi".into())).unwrap();
    let evs = until_done(&mut s).await;
    assert_eq!(kinds(&evs), ["started", "rate_limit", "error", "done"]);
    assert!(
        matches!(&evs[2], AgentEvent::Error { message } if message.contains("Rate limit reached"))
    );
}

#[tokio::test]
async fn uses_the_project_notes() {
    let store = Arc::new(omni_store::Store::open_in_memory().unwrap());
    let dir = tempfile::tempdir().unwrap();
    let project = store.add_project("p", dir.path()).unwrap().id;
    let task = store
        .create_task(project, "t", "", None, Default::default())
        .unwrap()
        .id;
    let server = omni_memory::Server::start(store.clone()).await.unwrap();
    let grant = server.grant(omni_memory::Scope {
        project,
        task,
        provider: omni_core::ProviderId::OpenAiCompat("mock".into()),
        preset: Default::default(),
        lead: false,
    });
    let args = r#"{"kind":"fact","text":"Uses tabs"}"#;
    let call = json!({"choices": [{"delta": {"tool_calls": [
        {"index": 0, "id": "c1", "function": {"name": "memory_save", "arguments": args}}]}}]});
    let text = json!({"choices": [{"delta": {"content": "ok"}}]});
    let m = mock(vec![sse(&[call]), sse(&[text])]).await;
    let spec = SessionSpec {
        cwd: dir.path().into(),
        tools: Some(omni_adapters::ToolServer {
            url: grant.url.clone(),
            token: grant.token.clone(),
        }),
        ..Default::default()
    };
    let mut s = adapter(&m.url).start(spec).await.unwrap();
    s.input.send(AgentInput::Message("hi".into())).unwrap();
    let evs = until_done(&mut s).await;
    assert!(evs.iter().any(
        |e| matches!(e, AgentEvent::ToolResult { output, is_error: false, .. } if output == "Saved.")
    ));
    assert_eq!(store.list_notes(project).unwrap()[0].text, "Uses tabs");
    let bodies = m.bodies.lock().unwrap();
    let tools = bodies[0]["tools"].as_array().unwrap();
    assert!(tools.iter().any(|t| t["function"]["name"] == "memory_save"));
}
