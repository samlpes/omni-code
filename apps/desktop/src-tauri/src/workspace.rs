use crate::AppState;
use crate::commands::{CmdError, CmdResult};
use omni_core::{Isolation, TaskId, TaskStatus};
use omni_workspace::{WorkspaceMerge, WorkspaceReview};
use tauri::State;

#[tauri::command]
pub async fn review_worktree(
    state: State<'_, AppState>,
    task_id: TaskId,
) -> CmdResult<WorkspaceReview> {
    let task = state.store().get_task(task_id)?;
    if task.isolation != Isolation::Worktree {
        return Err(CmdError::Invalid(
            "Change review is available only for worktree tasks".into(),
        ));
    }
    let base = task.base_commit.ok_or_else(|| {
        CmdError::Invalid(
            "This worktree predates base tracking, so its changes cannot be reviewed safely".into(),
        )
    })?;
    let project = state.store().get_project(task.project_id)?;
    Ok(state
        .manager
        .workspace()
        .review(&project.root, task.id, &base)
        .await?)
}

#[tauri::command]
pub async fn merge_worktree(
    state: State<'_, AppState>,
    task_id: TaskId,
) -> CmdResult<WorkspaceMerge> {
    let task = state.store().get_task(task_id)?;
    if task.isolation != Isolation::Worktree {
        return Err(CmdError::Invalid(
            "Merging is available only for worktree tasks".into(),
        ));
    }
    let (Some(base), Some(target)) = (task.base_commit, task.target_branch) else {
        return Err(CmdError::Invalid(
            "This worktree predates merge tracking, so it cannot be merged safely".into(),
        ));
    };
    if state
        .store()
        .list_sessions(task.id)?
        .iter()
        .any(|session| state.manager.is_live(session.id))
    {
        return Err(CmdError::Invalid(
            "End all agent sessions for this task before merging".into(),
        ));
    }
    let project = state.store().get_project(task.project_id)?;
    let result = state
        .manager
        .workspace()
        .merge(&project.root, task.id, &base, &target)
        .await?;
    state.store().set_task_status(task.id, TaskStatus::Done)?;
    Ok(result)
}
