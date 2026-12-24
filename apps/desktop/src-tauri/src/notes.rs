//! The notes a project's agents share, as the user sees and edits them.

use crate::AppState;
use crate::commands::CmdResult;
use omni_core::{Note, NoteId, NoteKind, ProjectId};
use tauri::State;

#[tauri::command]
pub fn list_notes(state: State<'_, AppState>, project_id: ProjectId) -> CmdResult<Vec<Note>> {
    Ok(state.store().list_notes(project_id)?)
}

#[tauri::command]
pub fn add_note(
    state: State<'_, AppState>,
    project_id: ProjectId,
    kind: NoteKind,
    text: String,
) -> CmdResult<Note> {
    Ok(state.store().add_note(project_id, kind, &text, None)?)
}

#[tauri::command]
pub fn edit_note(
    state: State<'_, AppState>,
    id: NoteId,
    kind: NoteKind,
    text: String,
) -> CmdResult<()> {
    Ok(state.store().edit_note(id, kind, &text)?)
}

#[tauri::command]
pub fn delete_note(state: State<'_, AppState>, id: NoteId) -> CmdResult<()> {
    Ok(state.store().delete_note(id)?)
}
