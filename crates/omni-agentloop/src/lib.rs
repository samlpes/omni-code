//! Omni-Code's own agent loop for models reached through an
//! OpenAI-compatible chat API: stream a completion, run the tool calls it
//! asks for (asking the user first where the session's policy says so), feed
//! the results back, and repeat until the model answers without tools.

pub mod api;
pub mod history;
pub mod remote;
mod tools;

use async_trait::async_trait;
use omni_adapters::{AdapterError, AgentAdapter, AgentInput, AgentSession, Detection, SessionSpec};
use omni_core::{AgentEvent, Endpoint, ProviderId, TokenUsage};
use serde_json::{Value, json};
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};
use tools::Gate;

/// Tool rounds per user message before the loop stops itself.
const MAX_STEPS: usize = 50;

/// Looks up an endpoint's API key (the desktop app reads the OS keyring).
pub type KeyLookup = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

pub struct ApiAdapter {
    endpoint: Endpoint,
    keys: KeyLookup,
    client: reqwest::Client,
}

impl ApiAdapter {
    pub fn new(endpoint: Endpoint, keys: KeyLookup) -> Self {
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(15))
            .build()
            .unwrap_or_default();
        Self {
            endpoint,
            keys,
            client,
        }
    }
}

#[async_trait]
impl AgentAdapter for ApiAdapter {
    fn provider(&self) -> ProviderId {
        ProviderId::OpenAiCompat(self.endpoint.name.clone())
    }

    /// Lists the endpoint's models to check the URL and key.
    async fn detect(&self) -> Detection {
        let key = (self.keys)(&self.endpoint.name);
        let mut rb = self
            .client
            .get(api::url(&self.endpoint.base_url, "models"))
            .timeout(Duration::from_secs(8));
        if let Some(k) = &key {
            rb = rb.bearer_auth(k);
        }
        let (installed, version, error) = match rb.send().await {
            Ok(r) if r.status().is_success() => {
                let n = r
                    .json::<Value>()
                    .await
                    .ok()
                    .and_then(|v| v["data"].as_array().map(Vec::len));
                (true, n.map(|n| format!("{n} models")), None)
            }
            Ok(r) => (
                false,
                None,
                Some(format!(
                    "HTTP {}{}",
                    r.status().as_u16(),
                    if key.is_none() {
                        " (no API key set)"
                    } else {
                        ""
                    }
                )),
            ),
            Err(e) => (false, None, Some(e.to_string())),
        };
        Detection {
            provider: self.provider(),
            installed,
            signed_in: None,
            version,
            target: self.endpoint.base_url.clone(),
            error,
        }
    }

    async fn start(&self, spec: SessionSpec) -> Result<AgentSession, AdapterError> {
        let model = spec
            .model
            .clone()
            .filter(|m| !m.is_empty())
            .or_else(|| self.endpoint.models.first().cloned())
            .ok_or_else(|| {
                AdapterError::Other(format!(
                    "endpoint {} has no model configured",
                    self.endpoint.name
                ))
            })?;
        let (events_tx, events_rx) = mpsc::channel(1024);
        let (input_tx, input_rx) = mpsc::unbounded_channel();
        let mut tools = tools::definitions();
        let remote = match &spec.tools {
            Some(server) => remote::Remote::connect(self.client.clone(), server, &mut tools).await,
            None => None,
        };
        let shared = Arc::new(Shared {
            remote,
            base_url: self.endpoint.base_url.clone(),
            endpoint: self.endpoint.name.clone(),
            key: (self.keys)(&self.endpoint.name),
            model,
            root: spec.cwd.clone(),
            client: self.client.clone(),
            events: events_tx,
            tools,
            messages: Mutex::new(history::rebuild(&spec.history)),
            approvals: Mutex::default(),
            background: Default::default(),
        });
        tokio::spawn(drive(shared, input_rx));
        Ok(AgentSession {
            input: input_tx,
            events: events_rx,
        })
    }
}

struct Shared {
    base_url: String,
    endpoint: String,
    key: Option<String>,
    model: String,
    root: PathBuf,
    client: reqwest::Client,
    events: mpsc::Sender<AgentEvent>,
    tools: Value,
    /// The project's notes.
    remote: Option<remote::Remote>,
    messages: Mutex<Vec<Value>>,
    /// Open approval requests, answered by `AgentInput::Approve`.
    approvals: Mutex<HashMap<String, oneshot::Sender<bool>>>,
    background: tools::Background,
}

impl Shared {
    async fn emit(&self, ev: AgentEvent) {
        let _ = self.events.send(ev).await;
    }

    fn messages(&self) -> MutexGuard<'_, Vec<Value>> {
        self.messages.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn approvals(&self) -> MutexGuard<'_, HashMap<String, oneshot::Sender<bool>>> {
        self.approvals.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn system_prompt(&self) -> String {
        format!(
            "You are a coding agent working in the project at {} on {}. \
             Use the tools to inspect and change files and to run commands; \
             paths are relative to the project root. Work step by step, verify \
             your changes, and finish with a short summary of what you did.",
            self.root.display(),
            std::env::consts::OS
        )
    }
}

/// Runs queued messages one turn at a time; interrupts abort the turn.
async fn drive(shared: Arc<Shared>, mut input: mpsc::UnboundedReceiver<AgentInput>) {
    shared
        .emit(AgentEvent::Started {
            native_session_id: None,
            model: Some(shared.model.clone()),
        })
        .await;
    let mut queue = VecDeque::new();
    let mut turn: Option<tokio::task::JoinHandle<()>> = None;
    loop {
        if turn.is_none()
            && let Some(text) = queue.pop_front()
        {
            turn = Some(tokio::spawn(run_turn(shared.clone(), text)));
        }
        tokio::select! {
            msg = input.recv() => match msg {
                None | Some(AgentInput::Shutdown) => break,
                Some(AgentInput::Message(t)) => queue.push_back(t),
                Some(AgentInput::Interrupt) => {
                    queue.clear();
                    if let Some(h) = turn.take() {
                        h.abort();
                        let _ = h.await;
                        interrupted(&shared).await;
                    }
                }
                Some(AgentInput::Approve { request_id, approved }) => {
                    let waiting = shared.approvals().remove(&request_id);
                    match waiting {
                        Some(tx) => { let _ = tx.send(approved); }
                        None => shared.emit(AgentEvent::Error {
                            message: "That approval request is no longer pending.".into(),
                        }).await,
                    }
                }
            },
            _ = async { turn.as_mut().expect("guarded").await }, if turn.is_some() => turn = None,
        }
    }
    if let Some(h) = turn {
        h.abort();
    }
    let _ = shared
        .events
        .send(AgentEvent::Exited { code: Some(0) })
        .await;
}

async fn interrupted(shared: &Shared) {
    let open: Vec<String> = shared.approvals().drain().map(|(id, _)| id).collect();
    for request_id in open {
        shared
            .emit(AgentEvent::ApprovalResolved {
                request_id,
                approved: false,
            })
            .await;
    }
    history::repair(&mut shared.messages());
    shared.emit(AgentEvent::Done { summary: None }).await;
}

async fn run_turn(shared: Arc<Shared>, text: String) {
    shared
        .messages()
        .push(json!({"role": "user", "content": text}));
    let mut total = TokenUsage::default();
    let mut summary = None;
    let mut finished = false;
    for _ in 0..MAX_STEPS {
        let mut messages = vec![json!({"role": "system", "content": shared.system_prompt()})];
        messages.extend(shared.messages().iter().cloned());
        let req = api::Request {
            base_url: &shared.base_url,
            key: shared.key.as_deref(),
            model: &shared.model,
            messages,
            tools: &shared.tools,
        };
        let c = match api::complete(&shared.client, req, &shared.events).await {
            Ok(c) => c,
            Err(e) => {
                report(&shared, e).await;
                finished = true;
                summary = None;
                break;
            }
        };
        if let Some(u) = &c.usage {
            add(&mut total, u);
        }
        if !c.reasoning.is_empty() {
            shared
                .emit(AgentEvent::Thinking {
                    text: c.reasoning.clone(),
                    delta: false,
                })
                .await;
        }
        if !c.text.is_empty() {
            shared
                .emit(AgentEvent::Text {
                    text: c.text.clone(),
                    delta: false,
                })
                .await;
            summary = Some(c.text.clone());
        }
        let calls: Vec<api::Call> = c
            .calls
            .into_iter()
            .enumerate()
            .map(|(i, mut call)| {
                if call.id.is_empty() {
                    call.id = format!("call_{i}");
                }
                call
            })
            .collect();
        shared.messages().push(history::assistant_message(
            &c.text,
            calls
                .iter()
                .map(|c| history::tool_call(&c.id, &c.name, &c.arguments))
                .collect(),
        ));
        if calls.is_empty() {
            finished = true;
            break;
        }
        for call in calls {
            let output = run_call(&shared, &call).await;
            shared
                .messages()
                .push(json!({"role": "tool", "tool_call_id": call.id, "content": output}));
        }
    }
    if !finished {
        shared
            .emit(AgentEvent::Error {
                message: format!(
                    "Stopped after {MAX_STEPS} tool rounds; send a message to continue."
                ),
            })
            .await;
    }
    if total != TokenUsage::default() {
        shared.emit(AgentEvent::Usage(total)).await;
    }
    shared.emit(AgentEvent::Done { summary }).await;
}

/// Logs, gates and runs one tool call; returns the text sent back to the model.
async fn run_call(shared: &Shared, call: &api::Call) -> String {
    let args: Value = serde_json::from_str(&call.arguments).unwrap_or(Value::Null);
    shared
        .emit(AgentEvent::ToolCall {
            call_id: call.id.clone(),
            name: call.name.clone(),
            input: if args.is_null() {
                json!({"raw": call.arguments})
            } else {
                args.clone()
            },
        })
        .await;
    let result = |output: String, is_error: bool| AgentEvent::ToolResult {
        call_id: call.id.clone(),
        output,
        is_error,
    };
    if !args.is_object() {
        let msg = format!("invalid JSON arguments: {}", call.arguments);
        shared.emit(result(msg.clone(), true)).await;
        return msg;
    }
    match tools::gate(&call.name, &args, &shared.root) {
        Gate::Allow => {}
        Gate::Deny(why) => {
            let msg = format!("Not allowed: {why}.");
            shared.emit(result(msg.clone(), true)).await;
            return msg;
        }
        Gate::Ask {
            kind,
            summary,
            command,
        } => {
            let (tx, rx) = oneshot::channel();
            let request_id = format!("{}:{}", shared.endpoint, call.id);
            shared.approvals().insert(request_id.clone(), tx);
            shared
                .emit(AgentEvent::ApprovalRequest {
                    request_id: request_id.clone(),
                    kind,
                    summary,
                    command,
                    decided: None,
                })
                .await;
            let approved = rx.await.unwrap_or(false);
            shared
                .emit(AgentEvent::ApprovalResolved {
                    request_id,
                    approved,
                })
                .await;
            if !approved {
                let msg = "The user denied this action.".to_string();
                shared.emit(result(msg.clone(), true)).await;
                return msg;
            }
        }
    }
    if let Some(remote) = shared.remote.as_ref().filter(|r| r.has(&call.name)) {
        let (output, is_error) = remote.call(&call.name, &args).await;
        shared.emit(result(output.clone(), is_error)).await;
        return output;
    }
    let out = tools::execute(&call.name, &args, &shared.root, &shared.background).await;
    if let Some(edit) = out.edit {
        shared.emit(edit).await;
    }
    shared.emit(result(out.output.clone(), out.is_error)).await;
    out.output
}

async fn report(shared: &Shared, e: api::ApiError) {
    let (status, message) = match &e {
        api::ApiError::Http { status, message } => (*status, message.clone()),
        api::ApiError::Network(m) => (0, m.clone()),
    };
    if status == 429 {
        shared
            .emit(AgentEvent::RateLimit {
                message: format!("{}: {message}", shared.endpoint),
                resets_at: None,
            })
            .await;
    }
    let hint = match status {
        401 | 403 => " Check the endpoint's API key in Settings.",
        404 => " Check the base URL and model name in Settings.",
        _ => "",
    };
    shared
        .emit(AgentEvent::Error {
            message: format!("{}: {e}.{hint}", shared.endpoint),
        })
        .await;
}

fn add(t: &mut TokenUsage, u: &TokenUsage) {
    t.input_tokens += u.input_tokens;
    t.output_tokens += u.output_tokens;
    t.cache_read_tokens += u.cache_read_tokens;
    t.cache_write_tokens += u.cache_write_tokens;
    if let Some(c) = u.cost_usd {
        t.cost_usd = Some(t.cost_usd.unwrap_or(0.0) + c);
    }
}
