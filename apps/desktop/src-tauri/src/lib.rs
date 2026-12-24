mod commands;
mod notes;
mod providers;
mod sessions;
#[cfg(unix)]
mod shell_path;
mod team;
mod terminal;
mod usage;
mod workspace;

use omni_adapters::{AgentAdapter, acp::AcpAdapter, claude::ClaudeAdapter, codex::CodexAdapter};
use omni_agentloop::ApiAdapter;
use omni_orchestrator::SessionManager;
use omni_store::Store;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tauri::Manager;

/// How long quitting may wait for agents to end.
const EXIT_TIMEOUT: Duration = Duration::from_secs(3);

/// Shared engine state handed to every command.
pub struct AppState {
    pub manager: SessionManager,
    pub db_path: PathBuf,
    pub subscriptions: sessions::Subscriptions,
    pub terminals: omni_pty::PtyManager,
}

impl AppState {
    pub fn store(&self) -> &Store {
        self.manager.store()
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    #[cfg(unix)]
    shell_path::adopt();
    let app = tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_dialog::init())
        .setup(|app| {
            let db_path = app.path().app_data_dir()?.join("omni.db");
            let store = Arc::new(Store::open(&db_path)?);
            // No agent process survives a restart.
            store.recover_after_restart()?;
            let mut adapters: Vec<Arc<dyn AgentAdapter>> = vec![
                Arc::new(ClaudeAdapter::new()),
                Arc::new(CodexAdapter::new()),
                Arc::new(AcpAdapter::gemini()),
                Arc::new(AcpAdapter::kimi()),
            ];
            for endpoint in store.list_endpoints()? {
                adapters.push(Arc::new(ApiAdapter::new(endpoint, providers::key_lookup())));
            }
            app.manage(AppState {
                manager: SessionManager::new(store, adapters),
                db_path,
                subscriptions: Default::default(),
                terminals: Default::default(),
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            commands::app_info,
            commands::list_projects,
            commands::add_project,
            commands::remove_project,
            commands::get_project_policy,
            commands::save_project_policy,
            commands::list_tasks,
            commands::create_task,
            sessions::detect_providers,
            sessions::list_sessions,
            sessions::start_session,
            sessions::send_message,
            sessions::interrupt_session,
            sessions::stop_session,
            sessions::end_task_sessions,
            sessions::attach_session,
            sessions::detach_session,
            sessions::approve_request,
            sessions::watch_approvals,
            usage::usage_report,
            usage::get_routing,
            usage::save_routing,
            usage::alternatives,
            usage::continue_with,
            notes::list_notes,
            notes::add_note,
            notes::edit_note,
            notes::delete_note,
            providers::list_endpoints,
            providers::save_endpoint,
            providers::remove_endpoint,
            team::start_race,
            team::subtask_reports,
            team::judge_race,
            team::start_subtasks,
            team::hand_in_subtasks,
            team::remove_subtask,
            terminal::open_terminal,
            terminal::write_terminal,
            terminal::resize_terminal,
            terminal::close_terminal,
            workspace::review_worktree,
            workspace::merge_worktree,
            workspace::commit_worktree,
            workspace::discard_worktree,
            workspace::clean_up_worktree,
        ])
        .build(tauri::generate_context!())
        .expect("error while building Omni-Code");

    app.run(|handle, event| {
        if let tauri::RunEvent::Exit = event {
            let state = handle.state::<AppState>();
            // Agents end in the background; exiting earlier would orphan them.
            tauri::async_runtime::block_on(async {
                let live = state.manager.live_sessions();
                state.manager.stop_and_wait(&live, EXIT_TIMEOUT).await;
            });
            state.terminals.close_all();
        }
    });
}
