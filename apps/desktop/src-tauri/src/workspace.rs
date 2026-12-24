use crate::AppState;
use crate::commands::{CmdError, CmdResult};
use omni_core::{Isolation, Task, TaskId, TaskKind, TaskStatus};
use omni_workspace::{WorkspaceMerge, WorkspaceReview};
use std::path::{Path, PathBuf};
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
    let home = state.manager.home(&task)?;
    let base = task.base_commit.ok_or_else(|| {
        CmdError::Invalid(
            "This worktree predates base tracking, so its changes cannot be reviewed safely".into(),
        )
    })?;
    Ok(state
        .manager
        .workspace()
        .review(&home, task.id, &base)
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
    let home = state.manager.home(&task)?;
    let (Some(base), Some(target)) = (task.base_commit, task.target_branch) else {
        return Err(CmdError::Invalid(
            "This worktree predates merge tracking, so it cannot be merged safely".into(),
        ));
    };
    require_idle(&state, task.id)?;
    let result = state
        .manager
        .workspace()
        .merge(&home, task.id, &base, &target)
        .await?;
    if result.conflicts.is_empty() {
        state.store().set_task_status(task.id, TaskStatus::Done)?;
        if let Some(parent) = task.parent_id
            && state.store().get_task(parent)?.kind == TaskKind::Race
        {
            state.store().set_task_status(parent, TaskStatus::Done)?;
        }
    }
    Ok(result)
}

/// Commits the task's work to its own branch. Returns the new commit, or
/// `None` if there was nothing to save.
#[tauri::command]
pub async fn commit_worktree(
    state: State<'_, AppState>,
    task_id: TaskId,
    message: String,
) -> CmdResult<Option<String>> {
    let (task, home) = idle_worktree_task(&state, task_id)?;
    let message = match message.trim() {
        "" => task.title.as_str(),
        m => m,
    };
    Ok(state
        .manager
        .workspace()
        .commit(&home, task.id, message)
        .await?)
}

/// Deletes the task's worktree and branch and cancels the task.
#[tauri::command]
pub async fn discard_worktree(state: State<'_, AppState>, task_id: TaskId) -> CmdResult<()> {
    let (task, home) = idle_worktree_task(&state, task_id)?;
    close_terminals(&state, &home, &task);
    Ok(state.manager.discard(&task).await?)
}

/// Deletes a merged task's worktree and branch; its work stays in the project.
#[tauri::command]
pub async fn clean_up_worktree(state: State<'_, AppState>, task_id: TaskId) -> CmdResult<()> {
    let (task, home) = idle_worktree_task(&state, task_id)?;
    let target = task.target_branch.as_deref().ok_or_else(|| {
        CmdError::Invalid("This older worktree has no saved destination branch".into())
    })?;
    close_terminals(&state, &home, &task);
    Ok(state.manager.clean_up(&task, target).await?)
}

fn idle_worktree_task(state: &AppState, id: TaskId) -> CmdResult<(Task, PathBuf)> {
    let task = state.store().get_task(id)?;
    if task.isolation != Isolation::Worktree {
        return Err(CmdError::Invalid(
            "This is available only for worktree tasks".into(),
        ));
    }
    require_idle(state, id)?;
    let home = state.manager.home(&task)?;
    Ok((task, home))
}

fn require_idle(state: &AppState, id: TaskId) -> CmdResult<()> {
    let mut sessions = state.store().list_sessions(id)?;
    // A lead's copy contains those of its subtasks.
    for t in state.store().list_subtasks(id)? {
        sessions.extend(state.store().list_sessions(t.id)?);
    }
    if sessions.iter().any(|s| state.manager.is_live(s.id)) {
        return Err(CmdError::Invalid(
            "An agent of this task is still running. End it first".into(),
        ));
    }
    Ok(())
}

/// A shell inside the worktree would keep it from being deleted on Windows.
fn close_terminals(state: &AppState, home: &Path, task: &Task) {
    let worktrees = home.join(".omni").join("worktrees");
    let path = worktrees.join(task.id.to_string());
    // Terminals run in the session's canonical path.
    state
        .terminals
        .close_under(&omni_workspace::canonicalize(&path).unwrap_or(path));
}
