//! Session lifecycle.
//!
//! Every agent event flows through one pump task per running session:
//! completed events are appended to the store (which assigns `seq`), then
//! everything, including ephemeral deltas, is broadcast to subscribers.
//! Subscribers combine `Store::list_events` with the live stream and drop
//! duplicates by `seq` (see `Envelope`).

use omni_adapters::{AgentAdapter, AgentInput, AgentSession, Detection, SessionSpec, ToolServer};
use omni_core::{
    AgentEvent, ApprovalKind, Isolation, ProjectId, ProviderId, Session, SessionId, SessionOptions,
    SessionStatus, Task, TaskId, TaskKind, TaskStatus,
};
use omni_policy::{Decision, Preset};
use omni_store::{Store, StoreError};
use omni_usage::Limit;
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use tokio::sync::{broadcast, mpsc, watch};

const STREAM_CAPACITY: usize = 4096;
const STOP_TIMEOUT: Duration = Duration::from_secs(10);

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
    /// Overrides the task's provider; `None` uses the task's, then the
    /// project's routing settings.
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
    #[error(transparent)]
    Workspace(#[from] omni_workspace::WorkspaceError),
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
    pub(crate) shared: Arc<Shared>,
}

pub(crate) struct Shared {
    pub(crate) store: Arc<Store>,
    adapters: Mutex<HashMap<ProviderId, Arc<dyn AgentAdapter>>>,
    /// Whether a provider could be used when it was last probed.
    pub(crate) usable: Mutex<HashMap<ProviderId, bool>>,
    workspace: omni_workspace::Workspace,
    /// Started with the first agent.
    memory: tokio::sync::OnceCell<omni_memory::Server>,
    /// Held while subtasks are started, combined or removed.
    pub(crate) teams: tokio::sync::Mutex<()>,
    /// Leads that have not been told about ended subtasks.
    waiting: Mutex<HashSet<TaskId>>,
    state: Mutex<State>,
    /// Every open request, oldest first.
    approvals: watch::Sender<Vec<PendingApproval>>,
}

#[derive(Default)]
struct State {
    /// Running agents. The generation tells a finishing pump whether the
    /// entry is still its own, or a newer run of the same session.
    live: HashMap<SessionId, Live>,
    streams: HashMap<SessionId, Arc<SessionStream>>,
    stopping: HashSet<SessionId>,
    next_generation: u64,
}

/// A request the policy left to the user, with what the inbox shows about it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PendingApproval {
    pub session_id: SessionId,
    pub request_id: String,
    pub kind: ApprovalKind,
    pub summary: String,
    pub provider: ProviderId,
    pub task_id: TaskId,
    pub task_title: String,
    pub project_id: ProjectId,
    pub project_name: String,
}

struct Live {
    generation: u64,
    task_id: TaskId,
    /// A turn is in progress.
    busy: bool,
    input: mpsc::UnboundedSender<AgentInput>,
}

struct SessionStream {
    sender: broadcast::Sender<Envelope>,
    recording: Mutex<()>,
    /// Held while a message is sent, so that two quick messages to a stopped
    /// session cannot each start an agent.
    sending: tokio::sync::Mutex<()>,
}

impl State {
    /// Whether another session of `task` than `id` is in the middle of a turn.
    fn others_busy(&self, task: TaskId, id: SessionId) -> bool {
        self.live
            .iter()
            .any(|(other, l)| *other != id && l.task_id == task && l.busy)
    }
}

impl SessionManager {
    pub fn new(store: Arc<Store>, adapters: Vec<Arc<dyn AgentAdapter>>) -> Self {
        let adapters = adapters.into_iter().map(|a| (a.provider(), a)).collect();
        Self {
            shared: Arc::new(Shared {
                store,
                adapters: Mutex::new(adapters),
                usable: Mutex::default(),
                workspace: Default::default(),
                memory: Default::default(),
                teams: Default::default(),
                waiting: Default::default(),
                state: Mutex::default(),
                approvals: watch::Sender::default(),
            }),
        }
    }

    pub fn store(&self) -> &Store {
        &self.shared.store
    }

    pub fn workspace(&self) -> &omni_workspace::Workspace {
        &self.shared.workspace
    }

    /// Adds or replaces the adapter for its provider (e.g. an API endpoint
    /// configured at runtime). Running sessions keep their old adapter.
    pub fn set_adapter(&self, adapter: Arc<dyn AgentAdapter>) {
        self.shared.usable().remove(&adapter.provider());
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
                let usable = d.usable();
                self.shared.usable().insert(d.provider.clone(), usable);
                out.push(d);
            }
        }
        out.sort_by_key(|d| d.provider.to_string());
        out
    }

    /// Creates a session for a task and starts the agent with the task prompt.
    pub async fn start(&self, req: StartRequest) -> Result<Session> {
        self.start_with(req, None).await
    }

    /// `prompt` replaces the task's own.
    pub(crate) async fn start_with(
        &self,
        req: StartRequest,
        prompt: Option<String>,
    ) -> Result<Session> {
        let store = &self.shared.store;
        let task = store.get_task(req.task_id)?;
        let provider = match req.provider.or(task.provider.clone()) {
            Some(p) => p,
            None => {
                self.choose(&task, req.options.permission_mode.as_deref())
                    .await?
            }
        };
        self.adapter(&provider)?; // fail before creating a session row
        let home = self.home(&task)?;
        check_open(&task, &home)?;
        let prompt = if let Some(p) = prompt {
            p
        } else if task.prompt.trim().is_empty() {
            task.title.clone()
        } else {
            task.prompt.clone()
        };
        let cwd = match task.isolation {
            Isolation::InPlace => home,
            Isolation::Worktree => {
                let prepared = self.shared.workspace.prepare(&home, task.id).await?;
                if let (Some(base), Some(target)) = (prepared.base_commit, prepared.target_branch) {
                    store.set_task_worktree_origin(task.id, &base, &target)?;
                }
                prepared.path
            }
        };
        let session = store.create_session(task.id, provider, req.model, req.options, &cwd)?;
        self.launch(&session, None, Vec::new(), prompt, true)
            .await?;
        Ok(session)
    }

    /// Sends a user message. If the session's agent is no longer running (it
    /// was stopped, crashed, or the app restarted), a new agent process is
    /// started that resumes the provider-side conversation.
    pub async fn send(&self, id: SessionId, text: String) -> Result<()> {
        let stream = self.shared.stream(id);
        let _sending = stream.sending.lock().await;
        let session = self.shared.store.get_session(id)?;
        let task = self.shared.store.get_task(session.task_id)?;
        check_open(&task, &self.home(&task)?)?;
        if self.is_live(id) {
            self.shared
                .record(id, AgentEvent::User { text: text.clone() });
            let delivered = self.state().live.get_mut(&id).is_some_and(|l| {
                l.busy = l.input.send(AgentInput::Message(text.clone())).is_ok();
                l.busy
            });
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

    /// Lets `provider` take over the task of session `id` in a new session,
    /// which starts with a summary of what happened so far.
    pub async fn continue_with(
        &self,
        id: SessionId,
        provider: ProviderId,
        model: Option<String>,
        options: SessionOptions,
    ) -> Result<Session> {
        let stream = self.shared.stream(id);
        let _sending = stream.sending.lock().await;
        let store = &self.shared.store;
        let old = store.get_session(id)?;
        let task = store.get_task(old.task_id)?;
        check_open(&task, &self.home(&task)?)?;
        self.adapter(&provider)?;
        let mut events: Vec<_> = store.list_events(id)?.into_iter().map(|(_, e)| e).collect();
        let last = events
            .iter()
            .rfind(|e| matches!(e, AgentEvent::User { .. } | AgentEvent::SwitchedTo { .. }));
        if let Some(AgentEvent::SwitchedTo { provider, .. }) = last {
            return Err(OrchestratorError::Unsupported(format!(
                "{} has already taken over from here",
                provider.display_name()
            )));
        }
        // Two agents must not work on the same files.
        if !self.stop_and_wait(&[id], STOP_TIMEOUT).await {
            return Err(OrchestratorError::Unsupported(
                "The agent is still stopping. Try again in a moment".into(),
            ));
        }
        events.retain(|e| !matches!(e, AgentEvent::SwitchedTo { .. }));
        let first = crate::handoff::message(&task, &old.provider.display_name(), &events);
        let session = store.create_session(task.id, provider, model, options, &old.cwd)?;
        self.launch(&session, None, Vec::new(), first, true).await?;
        self.shared.record(
            id,
            AgentEvent::SwitchedTo {
                session_id: session.id,
                provider: session.provider.clone(),
            },
        );
        Ok(session)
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

    /// Every request waiting for the user, across all sessions.
    pub fn watch_approvals(&self) -> watch::Receiver<Vec<PendingApproval>> {
        self.shared.approvals.subscribe()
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

    /// Stops the given sessions and waits until their processes have ended.
    /// `false` if some are still running after `timeout`.
    pub async fn stop_and_wait(&self, ids: &[SessionId], timeout: Duration) -> bool {
        for &id in ids {
            if self.is_live(id) {
                let _ = self.stop(id);
            }
        }
        let deadline = tokio::time::Instant::now() + timeout;
        while ids.iter().any(|&id| self.is_live(id)) {
            if tokio::time::Instant::now() >= deadline {
                return false;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        true
    }

    /// Stops a project's agents, then removes it with its tasks and sessions.
    pub async fn remove_project(&self, id: ProjectId) -> Result<()> {
        let store = &self.shared.store;
        let mut sessions = Vec::new();
        for task in store.list_tasks(id)? {
            sessions.extend(store.list_sessions(task.id)?.into_iter().map(|s| s.id));
        }
        if !self.stop_and_wait(&sessions, STOP_TIMEOUT).await {
            return Err(OrchestratorError::Unsupported(
                "Some agents of this project are still stopping. Try again in a moment.".into(),
            ));
        }
        store.remove_project(id)?;
        let mut st = self.state();
        for id in sessions {
            st.streams.remove(&id);
        }
        Ok(())
    }

    /// Ids of every running session.
    pub fn live_sessions(&self) -> Vec<SessionId> {
        self.state().live.keys().copied().collect()
    }

    pub fn is_live(&self, id: SessionId) -> bool {
        self.state().live.contains_key(&id)
    }

    /// Live events of a session. Subscribe *before* reading history from the
    /// store, then skip live envelopes whose `seq` is already in that history.
    pub fn subscribe(&self, id: SessionId) -> broadcast::Receiver<Envelope> {
        self.shared.stream(id).sender.subscribe()
    }

    // ---- internals --------------------------------------------------------

    fn state(&self) -> MutexGuard<'_, State> {
        self.shared.state()
    }

    pub(crate) fn adapter(&self, p: &ProviderId) -> Result<Arc<dyn AgentAdapter>> {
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
        let grant = self.shared.grant(session).await;
        let message = self.shared.with_notes(session, grant.is_some(), &first);
        let spec = SessionSpec {
            tools: grant.as_ref().map(|g| ToolServer {
                url: g.url.clone(),
                token: g.token.clone(),
            }),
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
            shared.record(session.id, AgentEvent::User { text: first });
        }
        let _ = input.send(AgentInput::Message(message));
        let generation = {
            let mut st = shared.state();
            st.next_generation += 1;
            let generation = st.next_generation;
            st.stopping.remove(&session.id);
            // Replacing an older entry drops its sender, which ends that process.
            st.live.insert(
                session.id,
                Live {
                    generation,
                    task_id: session.task_id,
                    busy: true,
                    input,
                },
            );
            generation
        };
        let pump = pump(shared.clone(), session.clone(), generation, events);
        tokio::spawn(async move {
            pump.await;
            drop(grant);
        });
        Ok(())
    }
}

/// A worktree task ends when its worktree is removed: the stored base commit
/// is write-once and would not match a newly created one.
fn check_open(task: &Task, home: &Path) -> Result<()> {
    let removed = || {
        let worktrees = home.join(".omni").join("worktrees");
        task.base_commit.is_some() && !worktrees.join(task.id.to_string()).exists()
    };
    if task.status == TaskStatus::Cancelled || removed() {
        return Err(OrchestratorError::Unsupported(
            "This task is closed. Create a new task to continue".into(),
        ));
    }
    Ok(())
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Whether an agent of `task` is in the middle of a turn.
    pub(crate) fn is_busy(&self, task: TaskId) -> bool {
        let st = self.state();
        st.live.values().any(|l| l.task_id == task && l.busy)
    }

    pub(crate) fn waiting(&self) -> MutexGuard<'_, HashSet<TaskId>> {
        self.waiting.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub(crate) fn adapters(&self) -> MutexGuard<'_, HashMap<ProviderId, Arc<dyn AgentAdapter>>> {
        self.adapters.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub(crate) fn usable(&self) -> MutexGuard<'_, HashMap<ProviderId, bool>> {
        self.usable.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Keeps the numbers of the usage screen and the router up to date.
    fn track_usage(&self, session: &Session, ev: &AgentEvent, turn: &mut Turn) {
        let (store, provider) = (&self.store, &session.provider);
        let result = match ev {
            AgentEvent::Usage(u) => {
                turn.counted = true;
                store.log_usage(provider, session.model.as_deref(), u, omni_core::now())
            }
            AgentEvent::Quota { windows } => store.set_quota(provider, windows, omni_core::now()),
            AgentEvent::RateLimit { message, resets_at } => {
                turn.limited = true;
                let limit = Limit {
                    message: message.clone(),
                    since: omni_core::now(),
                    until: resets_at
                        .as_deref()
                        .and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok())
                        .map(|t| t.to_utc()),
                };
                store.set_limit(provider, &limit)
            }
            AgentEvent::Error { .. } => {
                turn.failed = true;
                Ok(())
            }
            // It went on working, so the limit was only a short pause.
            AgentEvent::ToolCall { .. } if turn.limited => {
                turn.limited = false;
                store.clear_limit(provider)
            }
            AgentEvent::Done { .. } if !turn.limited && !turn.failed => {
                // Some CLIs do not report tokens; the turn still counts.
                let log = if turn.counted {
                    Ok(())
                } else {
                    let none = Default::default();
                    store.log_usage(provider, session.model.as_deref(), &none, omni_core::now())
                };
                log.and_then(|()| store.clear_limit(provider))
            }
            _ => Ok(()),
        };
        if let Err(e) = result {
            tracing::error!("failed to record usage: {e}");
        }
    }

    /// Access to the project's notes for one run of `session`. Agents work
    /// without it too, so a failure is only logged.
    async fn grant(&self, session: &Session) -> Option<omni_memory::Grant> {
        let task = self.store.get_task(session.task_id).ok()?;
        let start = || omni_memory::Server::start(self.store.clone());
        match self.memory.get_or_try_init(start).await {
            Ok(server) => Some(server.grant(omni_memory::Scope {
                project: task.project_id,
                task: task.id,
                provider: session.provider.clone(),
                preset: Preset::of_session(session.options.permission_mode.as_deref()),
                lead: task.kind == TaskKind::Lead,
            })),
            Err(e) => {
                tracing::error!("cannot start the memory server: {e}");
                None
            }
        }
    }

    /// What the agent gets for `message`, the first one of a run. The log
    /// keeps only the message itself.
    fn with_notes(&self, session: &Session, tools: bool, message: &str) -> String {
        if message.starts_with('/') {
            return message.into(); // a command of the CLI
        }
        let notes = self
            .store
            .get_task(session.task_id)
            .and_then(|t| Ok((self.store.project_policy(t.project_id)?, t)))
            .and_then(|(policy, t)| Ok((policy, self.store.list_notes(t.project_id)?, t)));
        match notes {
            Ok((policy, notes, task)) => {
                let role = if tools && task.kind == TaskKind::Lead {
                    let mut agents = self
                        .store
                        .routing(task.project_id)
                        .unwrap_or_default()
                        .order;
                    agents.retain(|p| self.usable().get(p) != Some(&false));
                    crate::team::lead_role(&agents)
                } else {
                    String::new()
                };
                let preset = Preset::of_session(session.options.permission_mode.as_deref());
                let save = policy.decide(preset, ApprovalKind::Memory, None);
                omni_memory::briefing(&notes, tools && save != Decision::Deny, &role, message)
            }
            Err(e) => {
                tracing::error!("cannot read the notes: {e}");
                message.into()
            }
        }
    }

    fn stream(&self, id: SessionId) -> Arc<SessionStream> {
        self.state()
            .streams
            .entry(id)
            .or_insert_with(|| {
                Arc::new(SessionStream {
                    sender: broadcast::channel(STREAM_CAPACITY).0,
                    recording: Mutex::new(()),
                    sending: Default::default(),
                })
            })
            .clone()
    }

    /// Persists (unless a delta) and broadcasts one event.
    fn record(&self, session_id: SessionId, event: AgentEvent) {
        let stream = self.stream(session_id);
        let _recording = stream.recording.lock().unwrap_or_else(|p| p.into_inner());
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
        let _ = stream.sender.send(Envelope {
            session_id,
            seq,
            event,
        });
    }

    /// Lets the policy answer an approval request, or puts it in the inbox.
    /// Returns the event to log and the policy's answer, if it gave one.
    fn review(&self, session: &Session, ev: AgentEvent) -> (AgentEvent, Option<AgentInput>) {
        let AgentEvent::ApprovalRequest {
            request_id,
            mut kind,
            summary,
            command,
            ..
        } = ev
        else {
            return (ev, None);
        };
        if kind == ApprovalKind::Shell {
            kind = omni_policy::command_kind(command.as_deref().unwrap_or(&summary));
        }
        let context = self
            .store
            .get_task(session.task_id)
            .and_then(|t| Ok((self.store.get_project(t.project_id)?, t)));
        let decision = match &context {
            Ok((project, _)) => match self.store.project_policy(project.id) {
                Ok(policy) => policy.decide(
                    Preset::of_session(session.options.permission_mode.as_deref()),
                    kind,
                    command.as_deref(),
                ),
                Err(e) => {
                    tracing::error!("cannot read the project policy, asking: {e}");
                    Decision::Ask
                }
            },
            Err(_) => Decision::Ask,
        };
        let decided = match decision {
            Decision::Allow => Some(true),
            Decision::Deny => Some(false),
            Decision::Ask => None,
        };
        if decided.is_none()
            && let Ok((project, task)) = context
        {
            let pending = PendingApproval {
                session_id: session.id,
                request_id: request_id.clone(),
                kind,
                summary: summary.clone(),
                provider: session.provider.clone(),
                task_id: task.id,
                task_title: task.title,
                project_id: project.id,
                project_name: project.name,
            };
            self.approvals.send_modify(|a| a.push(pending));
        }
        let answer = decided.map(|approved| AgentInput::Approve {
            request_id: request_id.clone(),
            approved,
        });
        let event = AgentEvent::ApprovalRequest {
            request_id,
            kind,
            summary,
            command,
            decided,
        };
        (event, answer)
    }

    /// Takes answered requests out of the inbox: one, or all of a session's.
    fn close_approvals(&self, session: SessionId, request: Option<&str>) {
        self.approvals.send_if_modified(|a| {
            let before = a.len();
            a.retain(|p| p.session_id != session || request.is_some_and(|r| r != p.request_id));
            a.len() != before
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

/// What the current turn ran into.
#[derive(Default)]
struct Turn {
    limited: bool,
    failed: bool,
    /// The provider reported its tokens.
    counted: bool,
}

async fn pump(
    shared: Arc<Shared>,
    session: Session,
    generation: u64,
    mut events: mpsc::Receiver<AgentEvent>,
) {
    let (session_id, task_id) = (session.id, session.task_id);
    let mut exit_code = None;
    let mut turn = Turn::default();
    while let Some(ev) = events.recv().await {
        shared.track_usage(&session, &ev, &mut turn);
        if matches!(ev, AgentEvent::Quota { .. }) {
            continue;
        }
        let (ev, answer) = shared.review(&session, ev);
        match &ev {
            AgentEvent::ApprovalResolved { request_id, .. } => {
                shared.close_approvals(session_id, Some(request_id));
            }
            AgentEvent::Done { .. } => {
                let mut st = shared.state();
                if let Some(l) = st.live.get_mut(&session_id)
                    && l.generation == generation
                {
                    l.busy = false;
                }
                if !st.others_busy(task_id, session_id) {
                    shared.set_task_status(task_id, TaskStatus::AwaitingReview);
                }
            }
            AgentEvent::Exited { code } => exit_code = Some(*code),
            _ => {}
        }
        let exited = matches!(ev, AgentEvent::Exited { .. });
        let done = matches!(ev, AgentEvent::Done { .. });
        let turn_over = exited || done;
        shared.record(session_id, ev);
        if let Some(answer) = answer {
            let st = shared.state();
            if let Some(l) = st.live.get(&session_id)
                && l.generation == generation
            {
                let _ = l.input.send(answer);
            }
        }
        if turn_over && std::mem::take(&mut turn).limited {
            let stopping = shared.state().stopping.contains(&session_id);
            if !stopping {
                tokio::spawn(crate::routing::switch(shared.clone(), session.clone()));
            }
        }
        if done {
            tokio::spawn(crate::team::turn_ended(shared.clone(), task_id));
        }
        if exited {
            break;
        }
    }

    // Only the current run may update shared state; a newer run of this
    // session may already have replaced us. The final status is stored before
    // the session leaves `live`, so `is_live() == false` implies it is visible.
    let (clean, others_busy) = {
        let mut st = shared.state();
        if st.live.get(&session_id).map(|l| l.generation) != Some(generation) {
            return;
        }
        let clean = st.stopping.remove(&session_id) || matches!(exit_code, Some(Some(0)));
        shared.set_session_status(
            session_id,
            if clean {
                SessionStatus::Finished
            } else {
                SessionStatus::Errored
            },
        );
        st.live.remove(&session_id);
        shared.close_approvals(session_id, None);
        (clean, st.others_busy(task_id, session_id))
    };
    if others_busy {
        return; // the task is still being worked on
    }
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
    if !clean || running {
        // It ended in the middle of a turn.
        tokio::spawn(crate::team::turn_ended(shared.clone(), task_id));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn concurrent_records_broadcast_in_store_order() {
        const WRITERS: usize = 8;
        const EVENTS_PER_WRITER: usize = 50;

        let store = Arc::new(Store::open_in_memory().unwrap());
        let project = store.add_project("project", Path::new("project")).unwrap();
        let task = store
            .create_task(project.id, "task", "prompt", None, Isolation::InPlace)
            .unwrap();
        let session = store
            .create_session(
                task.id,
                ProviderId::ClaudeCode,
                None,
                SessionOptions::default(),
                Path::new("project"),
            )
            .unwrap();
        let manager = SessionManager::new(store.clone(), Vec::new());
        let mut live = manager.subscribe(session.id);

        let writers: Vec<_> = (0..WRITERS)
            .map(|writer| {
                let shared = manager.shared.clone();
                std::thread::spawn(move || {
                    for item in 0..EVENTS_PER_WRITER {
                        shared.record(
                            session.id,
                            AgentEvent::Text {
                                text: format!("{writer}:{item}"),
                                delta: false,
                            },
                        );
                    }
                })
            })
            .collect();
        for writer in writers {
            writer.join().unwrap();
        }

        let stored = store.list_events(session.id).unwrap();
        assert_eq!(stored.len(), WRITERS * EVENTS_PER_WRITER);
        for (expected, (stored_seq, stored_event)) in stored.iter().enumerate() {
            assert_eq!(*stored_seq, expected as u64);
            let envelope = live.try_recv().unwrap();
            assert_eq!(envelope.seq, Some(expected as u64));
            assert_eq!(&envelope.event, stored_event);
        }
        assert!(live.try_recv().is_err());
    }
}
