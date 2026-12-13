//! Session lifecycle.
//!
//! Every agent event flows through one pump task per running session:
//! completed events are appended to the store (which assigns `seq`), then
//! everything, including ephemeral deltas, is broadcast to subscribers.
//! Subscribers combine `Store::list_events` with the live stream and drop
//! duplicates by `seq` (see `Envelope`).

use omni_adapters::{AgentAdapter, AgentInput, AgentSession, Detection, SessionSpec};
use omni_core::{
    AgentEvent, Isolation, ProviderId, Session, SessionId, SessionOptions, SessionStatus, TaskId,
    TaskStatus,
};
use omni_store::{Store, StoreError};
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard};
use tokio::sync::{broadcast, mpsc};

const STREAM_CAPACITY: usize = 4096;

/// One event as delivered to subscribers. `seq` is `None` for ephemeral deltas.
#[derive(Debug, Clone, Serialize)]
pub struct Envelope {
    pub session_id: SessionId,
    pub seq: Option<u64>,
    pub event: AgentEvent,
}

#[derive(Debug, Clone, Default)]
pub struct StartRequest {
    pub task_id: TaskId,
    /// Overrides the task's provider; `None` uses the task's, then Claude Code.
    pub provider: Option<ProviderId>,
    pub model: Option<String>,
    pub options: SessionOptions,
}

#[derive(Debug, thiserror::Error)]
pub enum OrchestratorError {
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error(transparent)]
    Adapter(#[from] omni_adapters::AdapterError),
    #[error("{0} is not supported yet")]
    NoAdapter(String),
    #[error("{0}")]
    Unsupported(String),
    #[error("session {0} is not running")]
    NotRunning(SessionId),
}

pub type Result<T> = std::result::Result<T, OrchestratorError>;

#[derive(Clone)]
pub struct SessionManager {
    shared: Arc<Shared>,
}

struct Shared {
    store: Arc<Store>,
    adapters: Mutex<HashMap<ProviderId, Arc<dyn AgentAdapter>>>,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    /// Running agents. The generation tells a finishing pump whether the
    /// entry is still its own, or a newer run of the same session.
    live: HashMap<SessionId, Live>,
    streams: HashMap<SessionId, broadcast::Sender<Envelope>>,
    stopping: HashSet<SessionId>,
    next_generation: u64,
}

struct Live {
    generation: u64,
    input: mpsc::UnboundedSender<AgentInput>,
}

impl SessionManager {
    pub fn new(store: Arc<Store>, adapters: Vec<Arc<dyn AgentAdapter>>) -> Self {
        let adapters = adapters.into_iter().map(|a| (a.provider(), a)).collect();
        Self {
            shared: Arc::new(Shared {
                store,
                adapters: Mutex::new(adapters),
                state: Mutex::default(),
            }),
        }
    }

    pub fn store(&self) -> &Store {
        &self.shared.store
    }

    /// Adds or replaces the adapter for its provider (e.g. an API endpoint
    /// configured at runtime). Running sessions keep their old adapter.
    pub fn set_adapter(&self, adapter: Arc<dyn AgentAdapter>) {
        self.shared.adapters().insert(adapter.provider(), adapter);
    }

    pub fn remove_adapter(&self, provider: &ProviderId) {
        self.shared.adapters().remove(provider);
    }

    /// Probes every provider concurrently.
    pub async fn detect_all(&self) -> Vec<Detection> {
        let adapters: Vec<_> = self.shared.adapters().values().cloned().collect();
        let probes = adapters
            .into_iter()
            .map(|a| tokio::spawn(async move { a.detect().await }));
        let mut out = Vec::new();
        for p in probes {
            if let Ok(d) = p.await {
                out.push(d);
            }
        }
        out.sort_by_key(|d| d.provider.to_string());
        out
    }

    /// Creates a session for a task and starts the agent with the task prompt.
    pub async fn start(&self, req: StartRequest) -> Result<Session> {
        let store = &self.shared.store;
        let task = store.get_task(req.task_id)?;
        if task.isolation == Isolation::Worktree {
            return Err(OrchestratorError::Unsupported(
                "Git worktree isolation arrives in milestone M3; set this task to in-place".into(),
            ));
        }
        let provider = req
            .provider
            .or(task.provider.clone())
            .unwrap_or(ProviderId::ClaudeCode);
        self.adapter(&provider)?; // fail before creating a session row
        let project = store.get_project(task.project_id)?;
        let prompt = if task.prompt.trim().is_empty() {
            task.title.clone()
        } else {
            task.prompt.clone()
        };
        let session =
            store.create_session(task.id, provider, req.model, req.options, &project.root)?;
        self.launch(&session, None, Vec::new(), prompt, true)
            .await?;
        Ok(session)
    }

    /// Sends a user message. If the session's agent is no longer running (it
    /// was stopped, crashed, or the app restarted), a new agent process is
    /// started that resumes the provider-side conversation.
    pub async fn send(&self, id: SessionId, text: String) -> Result<()> {
        let session = self.shared.store.get_session(id)?;
        if self.is_live(id) {
            self.shared
                .record(id, AgentEvent::User { text: text.clone() });
            let delivered = self
                .state()
                .live
                .get(&id)
                .is_some_and(|l| l.input.send(AgentInput::Message(text.clone())).is_ok());
            if delivered {
                self.shared
                    .set_task_status(session.task_id, TaskStatus::Running);
                return Ok(());
            }
            // The process ended in between: relaunch, the message is logged.
            let history = self.history_without_last_user(id)?;
            let resume = self.shared.store.native_session_id(id)?;
            return self.launch(&session, resume, history, text, false).await;
        }
        // Read the history before logging the new message: the adapter gets
        // the message separately as its first input.
        let history = self.shared.store.list_events(id)?;
        let history = history.into_iter().map(|(_, e)| e).collect();
        self.shared
            .record(id, AgentEvent::User { text: text.clone() });
        let resume = self.shared.store.native_session_id(id)?;
        self.launch(&session, resume, history, text, false).await
    }

    fn history_without_last_user(&self, id: SessionId) -> Result<Vec<AgentEvent>> {
        let mut h: Vec<AgentEvent> = self
            .shared
            .store
            .list_events(id)?
            .into_iter()
            .map(|(_, e)| e)
            .collect();
        if let Some(i) = h.iter().rposition(|e| matches!(e, AgentEvent::User { .. })) {
            h.remove(i);
        }
        Ok(h)
    }

    /// Answers an `ApprovalRequest` of a running session.
    pub fn approve(&self, id: SessionId, request_id: String, approved: bool) -> Result<()> {
        self.input(
            id,
            AgentInput::Approve {
                request_id,
                approved,
            },
        )
    }

    /// Stops the current turn; the agent stays alive.
    pub fn interrupt(&self, id: SessionId) -> Result<()> {
        self.input(id, AgentInput::Interrupt)
    }

    /// Ends the agent process. The conversation can be resumed with `send`.
    pub fn stop(&self, id: SessionId) -> Result<()> {
        self.state().stopping.insert(id);
        self.input(id, AgentInput::Shutdown)
    }

    /// Stops every running agent (app shutdown).
    pub fn stop_all(&self) {
        let mut st = self.state();
        let ids: Vec<_> = st.live.keys().copied().collect();
        for id in ids {
            st.stopping.insert(id);
            if let Some(l) = st.live.get(&id) {
                let _ = l.input.send(AgentInput::Shutdown);
            }
        }
    }

    pub fn is_live(&self, id: SessionId) -> bool {
        self.state().live.contains_key(&id)
    }

    /// Live events of a session. Subscribe *before* reading history from the
    /// store, then skip live envelopes whose `seq` is already in that history.
    pub fn subscribe(&self, id: SessionId) -> broadcast::Receiver<Envelope> {
        self.shared.stream(id).subscribe()
    }

    // ---- internals --------------------------------------------------------

    fn state(&self) -> MutexGuard<'_, State> {
        self.shared.state()
    }

    fn adapter(&self, p: &ProviderId) -> Result<Arc<dyn AgentAdapter>> {
        self.shared
            .adapters()
            .get(p)
            .cloned()
            .ok_or_else(|| OrchestratorError::NoAdapter(p.display_name()))
    }

    fn input(&self, id: SessionId, input: AgentInput) -> Result<()> {
        let st = self.state();
        let live = st.live.get(&id).ok_or(OrchestratorError::NotRunning(id))?;
        live.input
            .send(input)
            .map_err(|_| OrchestratorError::NotRunning(id))
    }

    /// Starts an agent process for `session` and sends `first` as its first
    /// message (`record_user`: whether that message still needs logging).
    async fn launch(
        &self,
        session: &Session,
        resume: Option<String>,
        history: Vec<AgentEvent>,
        first: String,
        record_user: bool,
    ) -> Result<()> {
        let adapter = self.adapter(&session.provider)?;
        let spec = SessionSpec {
            cwd: session.cwd.clone(),
            model: session.model.clone(),
            options: session.options.clone(),
            resume,
            history,
        };
        let shared = &self.shared;
        let AgentSession { input, events } = match adapter.start(spec).await {
            Ok(a) => a,
            Err(e) => {
                shared.record(
                    session.id,
                    AgentEvent::Error {
                        message: e.to_string(),
                    },
                );
                shared.set_session_status(session.id, SessionStatus::Errored);
                return Err(e.into());
            }
        };
        shared.set_session_status(session.id, SessionStatus::Active);
        shared.set_task_status(session.task_id, TaskStatus::Running);
        if record_user {
            shared.record(
                session.id,
                AgentEvent::User {
                    text: first.clone(),
                },
            );
        }
        let _ = input.send(AgentInput::Message(first));
        let generation = {
            let mut st = shared.state();
            st.next_generation += 1;
            let generation = st.next_generation;
            st.stopping.remove(&session.id);
            // Replacing an older entry drops its sender, which ends that process.
            st.live.insert(session.id, Live { generation, input });
            generation
        };
        tokio::spawn(pump(
            shared.clone(),
            session.id,
            session.task_id,
            generation,
            events,
        ));
        Ok(())
    }
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn adapters(&self) -> MutexGuard<'_, HashMap<ProviderId, Arc<dyn AgentAdapter>>> {
        self.adapters.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn stream(&self, id: SessionId) -> broadcast::Sender<Envelope> {
        self.state()
            .streams
            .entry(id)
            .or_insert_with(|| broadcast::channel(STREAM_CAPACITY).0)
            .clone()
    }

    /// Persists (unless a delta) and broadcasts one event.
    fn record(&self, session_id: SessionId, event: AgentEvent) {
        let seq = if event.is_delta() {
            None
        } else {
            match self.store.append_event(session_id, &event) {
                Ok(seq) => Some(seq),
                Err(e) => {
                    tracing::error!(%session_id, "failed to persist event: {e}");
                    None
                }
            }
        };
        let _ = self.stream(session_id).send(Envelope {
            session_id,
            seq,
            event,
        });
    }

    fn set_task_status(&self, id: TaskId, status: TaskStatus) {
        if let Err(e) = self.store.set_task_status(id, status) {
            tracing::error!(%id, "failed to update task status: {e}");
        }
    }

    fn set_session_status(&self, id: SessionId, status: SessionStatus) {
        if let Err(e) = self.store.set_session_status(id, status) {
            tracing::error!(%id, "failed to update session status: {e}");
        }
    }
}

async fn pump(
    shared: Arc<Shared>,
    session_id: SessionId,
    task_id: TaskId,
    generation: u64,
    mut events: mpsc::Receiver<AgentEvent>,
) {
    let mut exit_code = None;
    while let Some(ev) = events.recv().await {
        match &ev {
            AgentEvent::Done { .. } => {
                shared.set_task_status(task_id, TaskStatus::AwaitingReview);
            }
            AgentEvent::Exited { code } => exit_code = Some(*code),
            _ => {}
        }
        let exited = matches!(ev, AgentEvent::Exited { .. });
        shared.record(session_id, ev);
        if exited {
            break;
        }
    }

    // Only the current run may update shared state; a newer run of this
    // session may already have replaced us.
    let stopped = {
        let mut st = shared.state();
        if st.live.get(&session_id).map(|l| l.generation) != Some(generation) {
            return;
        }
        st.live.remove(&session_id);
        st.stopping.remove(&session_id)
    };
    let clean = stopped || matches!(exit_code, Some(Some(0)));
    shared.set_session_status(
        session_id,
        if clean {
            SessionStatus::Finished
        } else {
            SessionStatus::Errored
        },
    );
    // If a turn was still in progress it never completed.
    let running = shared
        .store
        .get_task(task_id)
        .is_ok_and(|t| t.status == TaskStatus::Running);
    if !clean {
        shared.set_task_status(task_id, TaskStatus::Failed);
    } else if running {
        shared.set_task_status(task_id, TaskStatus::AwaitingReview);
    }
}
