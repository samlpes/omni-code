use crate::AppState;
use crate::commands::{CmdError, CmdResult};
use omni_core::{Isolation, TaskId};
use omni_workspace::WorkspaceReview;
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
