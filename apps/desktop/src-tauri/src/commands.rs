//! Tauri commands: thin wrappers that validate input and call the engine.

use crate::AppState;
use omni_core::{Isolation, Project, ProjectId, ProviderId, Task, TaskKind};
use omni_policy::ProjectPolicy;
use serde::{Serialize, Serializer};
use std::path::PathBuf;
use tauri::State;

/// Errors cross IPC as plain strings; the UI shows them as-is.
#[derive(Debug, thiserror::Error)]
pub enum CmdError {
    #[error(transparent)]
    Store(#[from] omni_store::StoreError),
    #[error(transparent)]
    Orchestrator(#[from] omni_orchestrator::OrchestratorError),
    #[error(transparent)]
    Terminal(#[from] omni_pty::PtyError),
    #[error(transparent)]
    Workspace(#[from] omni_workspace::WorkspaceError),
    #[error("{0}")]
    Invalid(String),
}

impl Serialize for CmdError {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.to_string())
    }
}

pub type CmdResult<T> = Result<T, CmdError>;

#[derive(Serialize)]
pub struct AppInfo {
    version: &'static str,
    db_path: String,
    schema_version: usize,
}

#[tauri::command]
pub fn app_info(state: State<'_, AppState>) -> CmdResult<AppInfo> {
    Ok(AppInfo {
        version: env!("CARGO_PKG_VERSION"),
        db_path: state.db_path.display().to_string(),
        schema_version: state.store().schema_version()?,
    })
}

#[tauri::command]
pub fn list_projects(state: State<'_, AppState>) -> CmdResult<Vec<Project>> {
    Ok(state.store().list_projects()?)
}

#[tauri::command]
pub fn add_project(state: State<'_, AppState>, root: String) -> CmdResult<Project> {
    let root = PathBuf::from(root.trim());
    if !root.is_dir() {
        return Err(CmdError::Invalid(format!(
            "{} is not a directory",
            root.display()
        )));
    }
    let root = omni_workspace::canonicalize(&root).map_err(|e| CmdError::Invalid(e.to_string()))?;
    let name = root
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| root.display().to_string());
    Ok(state.store().add_project(&name, &root)?)
}

#[tauri::command]
pub async fn remove_project(state: State<'_, AppState>, id: ProjectId) -> CmdResult<()> {
    let root = state.store().get_project(id)?.root;
    state.terminals.close_under(&root);
    Ok(state.manager.remove_project(id).await?)
}

#[tauri::command]
pub fn get_project_policy(state: State<'_, AppState>, id: ProjectId) -> CmdResult<ProjectPolicy> {
    Ok(state.store().project_policy(id)?)
}

/// Applies to running sessions too, from their next request on.
#[tauri::command]
pub fn save_project_policy(
    state: State<'_, AppState>,
    id: ProjectId,
    policy: ProjectPolicy,
) -> CmdResult<()> {
    Ok(state.store().save_project_policy(id, &policy)?)
}

#[tauri::command]
pub fn list_tasks(state: State<'_, AppState>, project_id: ProjectId) -> CmdResult<Vec<Task>> {
    Ok(state.store().list_tasks(project_id)?)
}

#[derive(serde::Deserialize)]
pub struct NewTask {
    project_id: ProjectId,
    title: String,
    prompt: String,
    provider: Option<ProviderId>,
    #[serde(default)]
    isolation: Isolation,
    /// Give the task to a lead agent, which may propose subtasks.
    #[serde(default)]
    lead: bool,
}

#[tauri::command]
pub fn create_task(state: State<'_, AppState>, task: NewTask) -> CmdResult<Task> {
    let title = task.title.trim();
    if title.is_empty() {
        return Err(CmdError::Invalid("title is required".into()));
    }
    let (kind, isolation) = if task.lead {
        (TaskKind::Lead, Isolation::Worktree) // where subtasks are combined
    } else {
        (TaskKind::Single, task.isolation)
    };
    Ok(state.store().add_task(omni_store::NewTask {
        project_id: task.project_id,
        parent_id: None,
        kind,
        title,
        prompt: task.prompt.trim(),
        provider: task.provider,
        isolation,
    })?)
}
