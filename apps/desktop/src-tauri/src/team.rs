//! Races (several agents, one task) and the subtasks of lead agents.

use crate::AppState;
use crate::commands::{CmdError, CmdResult};
use omni_core::{ProjectId, ProviderId, Session, SessionOptions, Task, TaskId};
use omni_orchestrator::{RaceRequest, SubtaskReport};
use tauri::State;

fn options(permission_mode: String) -> SessionOptions {
    SessionOptions {
        permission_mode: Some(permission_mode),
    }
}

/// Creates the task and starts every agent at once.
#[tauri::command]
pub async fn start_race(
    state: State<'_, AppState>,
    project_id: ProjectId,
    title: String,
    prompt: String,
    providers: Vec<ProviderId>,
    permission_mode: String,
) -> CmdResult<Task> {
    let title = title.trim().to_string();
    if title.is_empty() {
        return Err(CmdError::Invalid("title is required".into()));
    }
    Ok(state
        .manager
        .start_race(RaceRequest {
            project_id,
            title,
            prompt,
            providers,
            options: options(permission_mode),
        })
        .await?)
}

#[tauri::command]
pub async fn subtask_reports(
    state: State<'_, AppState>,
    task_id: TaskId,
) -> CmdResult<Vec<SubtaskReport>> {
    Ok(state.manager.subtask_reports(task_id).await?)
}

#[tauri::command]
pub async fn judge_race(
    state: State<'_, AppState>,
    task_id: TaskId,
    provider: ProviderId,
) -> CmdResult<Session> {
    Ok(state.manager.judge(task_id, provider).await?)
}

#[derive(serde::Deserialize)]
pub struct ChosenSubtask {
    id: TaskId,
    provider: Option<ProviderId>,
}

#[tauri::command]
pub async fn start_subtasks(
    state: State<'_, AppState>,
    lead_id: TaskId,
    subtasks: Vec<ChosenSubtask>,
    permission_mode: String,
) -> CmdResult<()> {
    let chosen = subtasks.into_iter().map(|s| (s.id, s.provider)).collect();
    let options = options(permission_mode);
    Ok(state
        .manager
        .start_subtasks(lead_id, chosen, options)
        .await?)
}

/// Combines what the subtasks have done and tells the lead, even if not all
/// of them ended normally.
#[tauri::command]
pub async fn hand_in_subtasks(state: State<'_, AppState>, lead_id: TaskId) -> CmdResult<()> {
    Ok(state.manager.hand_in(lead_id).await?)
}

/// Removes a proposed subtask that was not started.
#[tauri::command]
pub fn remove_subtask(state: State<'_, AppState>, id: TaskId) -> CmdResult<()> {
    Ok(state.store().delete_unstarted_task(id)?)
}
