//! Session commands and the live event bridge to the webview.
//!
//! `attach_session` streams a session over a Tauri `Channel`: first the
//! stored history (`reset: true`), then live envelopes coalesced into one
//! message per ~16 ms frame so token streaming doesn't flood IPC.

use crate::AppState;
use crate::commands::{CmdError, CmdResult};
use omni_adapters::Detection;
use omni_core::{ProviderId, Session, SessionId, SessionOptions, TaskId};
use omni_orchestrator::{Envelope, PendingApproval, StartRequest};
use serde::Serialize;
use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tauri::State;
use tauri::async_runtime::JoinHandle;
use tauri::ipc::Channel;
use tokio::sync::broadcast::error::RecvError;

const FRAME: Duration = Duration::from_millis(16);
const MAX_BATCH: usize = 512;
const END_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Default)]
pub struct Subscriptions {
    next: AtomicU64,
    tasks: Mutex<HashMap<u64, JoinHandle<()>>>,
}

impl Subscriptions {
    fn add(&self, task: JoinHandle<()>) -> u64 {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let mut tasks = self.tasks.lock().unwrap_or_else(|p| p.into_inner());
        tasks.retain(|_, t| !t.inner().is_finished());
        tasks.insert(id, task);
        id
    }
}

#[derive(Serialize, Clone)]
pub struct StreamBatch {
    /// The UI must drop what it has and rebuild from `events`.
    reset: bool,
    events: Vec<Envelope>,
}

#[derive(Serialize)]
pub struct SessionView {
    #[serde(flatten)]
    session: Session,
    live: bool,
}

#[tauri::command]
pub async fn detect_providers(state: State<'_, AppState>) -> CmdResult<Vec<Detection>> {
    Ok(state.manager.detect_all().await)
}

#[tauri::command]
pub fn list_sessions(state: State<'_, AppState>, task_id: TaskId) -> CmdResult<Vec<SessionView>> {
    let sessions = state.store().list_sessions(task_id)?;
    Ok(sessions
        .into_iter()
        .map(|s| SessionView {
            live: state.manager.is_live(s.id),
            session: s,
        })
        .collect())
}

#[tauri::command]
pub async fn start_session(
    state: State<'_, AppState>,
    task_id: TaskId,
    provider: Option<ProviderId>,
    model: Option<String>,
    permission_mode: Option<String>,
) -> CmdResult<Session> {
    Ok(state
        .manager
        .start(StartRequest {
            task_id,
            provider,
            model: model.filter(|m| !m.is_empty()),
            options: SessionOptions {
                permission_mode: permission_mode.filter(|p| !p.is_empty()),
            },
        })
        .await?)
}

#[tauri::command]
pub async fn send_message(
    state: State<'_, AppState>,
    session_id: SessionId,
    text: String,
) -> CmdResult<()> {
    let text = text.trim().to_string();
    if text.is_empty() {
        return Ok(());
    }
    Ok(state.manager.send(session_id, text).await?)
}

#[tauri::command]
pub fn interrupt_session(state: State<'_, AppState>, session_id: SessionId) -> CmdResult<()> {
    Ok(state.manager.interrupt(session_id)?)
}

#[tauri::command]
pub fn stop_session(state: State<'_, AppState>, session_id: SessionId) -> CmdResult<()> {
    Ok(state.manager.stop(session_id)?)
}

/// Ends every running agent of a task and its subtasks, and waits until their processes are gone.
#[tauri::command]
pub async fn end_task_sessions(state: State<'_, AppState>, task_id: TaskId) -> CmdResult<()> {
    let mut sessions = state.store().list_sessions(task_id)?;
    for t in state.store().list_subtasks(task_id)? {
        sessions.extend(state.store().list_sessions(t.id)?);
    }
    let ids: Vec<SessionId> = sessions.into_iter().map(|s| s.id).collect();
    if state.manager.stop_and_wait(&ids, END_TIMEOUT).await {
        Ok(())
    } else {
        Err(CmdError::Invalid(
            "The agent is still stopping. Try again in a moment".into(),
        ))
    }
}

/// Streams a session's history and live events to `on_event`. Returns a
/// subscription id for `detach_session`.
#[tauri::command(async)]
pub fn attach_session(
    state: State<'_, AppState>,
    session_id: SessionId,
    on_event: Channel<StreamBatch>,
) -> CmdResult<u64> {
    // Subscribe before reading history so nothing falls in between.
    let mut rx = state.manager.subscribe(session_id);
    let history = history(&state, session_id)?;
    let mut last_seq = history.iter().filter_map(|e| e.seq).max();
    on_event
        .send(StreamBatch {
            reset: true,
            events: history,
        })
        .map_err(|e| CmdError::Invalid(e.to_string()))?;

    let manager = state.manager.clone();
    let task = tauri::async_runtime::spawn(async move {
        let mut batch: Vec<Envelope> = Vec::new();
        let mut tick = tokio::time::interval(FRAME);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                msg = rx.recv() => match msg {
                    Ok(env) => {
                        // Already delivered as part of the history snapshot?
                        if let (Some(seq), Some(last)) = (env.seq, last_seq)
                            && seq <= last
                        {
                            continue;
                        }
                        if env.seq.is_some() {
                            last_seq = env.seq;
                        }
                        batch.push(env);
                        if batch.len() < MAX_BATCH {
                            continue;
                        }
                    }
                    Err(RecvError::Lagged(_)) => {
                        // Fell behind: resend the full persisted history.
                        let Ok(events) = manager.store().list_events(session_id) else { break };
                        let events: Vec<Envelope> = events
                            .into_iter()
                            .map(|(seq, event)| Envelope { session_id, seq: Some(seq), event })
                            .collect();
                        last_seq = events.iter().filter_map(|e| e.seq).max();
                        batch.clear();
                        if on_event.send(StreamBatch { reset: true, events }).is_err() {
                            break;
                        }
                        continue;
                    }
                    Err(RecvError::Closed) => break,
                },
                _ = tick.tick() => {
                    if batch.is_empty() {
                        continue;
                    }
                }
            }
            let events = std::mem::take(&mut batch);
            if on_event
                .send(StreamBatch {
                    reset: false,
                    events,
                })
                .is_err()
            {
                break; // webview went away
            }
        }
    });

    Ok(state.subscriptions.add(task))
}

/// Streams the approvals inbox: the full list now and after every change.
/// Returns a subscription id for `detach_session`.
#[tauri::command]
pub fn watch_approvals(
    state: State<'_, AppState>,
    on_change: Channel<Vec<PendingApproval>>,
) -> u64 {
    let mut rx = state.manager.watch_approvals();
    rx.mark_changed();
    let task = tauri::async_runtime::spawn(async move {
        while rx.changed().await.is_ok() {
            let list = rx.borrow_and_update().clone();
            if on_change.send(list).is_err() {
                break; // webview went away
            }
        }
    });
    state.subscriptions.add(task)
}

#[tauri::command]
pub fn detach_session(state: State<'_, AppState>, subscription: u64) {
    let task = state
        .subscriptions
        .tasks
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .remove(&subscription);
    if let Some(t) = task {
        t.abort();
    }
}

fn history(state: &AppState, session_id: SessionId) -> CmdResult<Vec<Envelope>> {
    Ok(state
        .store()
        .list_events(session_id)?
        .into_iter()
        .map(|(seq, event)| Envelope {
            session_id,
            seq: Some(seq),
            event,
        })
        .collect())
}

#[tauri::command]
pub fn approve_request(
    state: State<'_, AppState>,
    session_id: SessionId,
    request_id: String,
    approved: bool,
) -> CmdResult<()> {
    Ok(state.manager.approve(session_id, request_id, approved)?)
}
