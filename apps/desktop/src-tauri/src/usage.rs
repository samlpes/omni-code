//! Usage totals, routing settings and handing a task to another provider.

use crate::AppState;
use crate::commands::CmdResult;
use omni_core::{ProjectId, ProviderId, Session, SessionId, SessionOptions};
use omni_usage::{ProviderUsage, Routing};
use tauri::State;

#[tauri::command]
pub fn usage_report(state: State<'_, AppState>) -> CmdResult<Vec<ProviderUsage>> {
    Ok(state.store().usage_report(omni_core::now())?)
}

#[tauri::command]
pub fn get_routing(state: State<'_, AppState>, id: ProjectId) -> CmdResult<Routing> {
    Ok(state.store().routing(id)?)
}

#[tauri::command]
pub fn save_routing(state: State<'_, AppState>, id: ProjectId, routing: Routing) -> CmdResult<()> {
    Ok(state.store().save_routing(id, &routing)?)
}

/// Providers that could take over a session now, best first.
#[tauri::command]
pub async fn alternatives(
    state: State<'_, AppState>,
    session_id: SessionId,
) -> CmdResult<Vec<ProviderId>> {
    Ok(state.manager.alternatives(session_id).await?)
}

/// Continues a session's task with another provider, in a new session.
#[tauri::command]
pub async fn continue_with(
    state: State<'_, AppState>,
    session_id: SessionId,
    provider: ProviderId,
    permission_mode: String,
) -> CmdResult<Session> {
    let options = SessionOptions {
        permission_mode: Some(permission_mode),
    };
    Ok(state
        .manager
        .continue_with(session_id, provider, None, options)
        .await?)
}
