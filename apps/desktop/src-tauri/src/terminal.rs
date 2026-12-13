//! Raw terminal panes (PTY). Output streams to the webview over a Channel.

use crate::AppState;
use crate::commands::{CmdError, CmdResult};
use omni_pty::{Output, Spec};
use serde::Serialize;
use std::path::PathBuf;
use tauri::State;
use tauri::ipc::Channel;

#[derive(Serialize, Clone)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TermOutput {
    Data { data: String },
    Exit { code: Option<u32> },
}

/// Resolves a terminal preset to a program: `shell` or a known agent CLI.
fn program(preset: &str) -> CmdResult<(PathBuf, Vec<String>)> {
    if preset == "shell" {
        return Ok(if cfg!(windows) {
            ("powershell.exe".into(), vec!["-NoLogo".into()])
        } else {
            let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".into());
            (shell.into(), vec!["-l".into()])
        });
    }
    let extra: &[&str] = match preset {
        "claude" => &[".local/bin", ".claude/local"],
        "kimi" => &[".kimi-code/bin"],
        "codex" | "gemini" => &[".local/bin"],
        other => {
            return Err(CmdError::Invalid(format!(
                "unknown terminal preset {other}"
            )));
        }
    };
    omni_adapters::locate_binary(preset, extra)
        .map(|p| (p, Vec::new()))
        .ok_or_else(|| CmdError::Invalid(format!("`{preset}` was not found on this machine")))
}

#[tauri::command]
pub fn open_terminal(
    state: State<'_, AppState>,
    cwd: String,
    preset: String,
    cols: u16,
    rows: u16,
    on_output: Channel<TermOutput>,
) -> CmdResult<u64> {
    let cwd = PathBuf::from(cwd);
    if !cwd.is_dir() {
        return Err(CmdError::Invalid(format!(
            "{} is not a folder",
            cwd.display()
        )));
    }
    let (program, args) = program(&preset)?;
    let spec = Spec {
        program,
        args,
        cwd,
        cols,
        rows,
    };
    Ok(state.terminals.open(spec, move |out| {
        let _ = on_output.send(match out {
            Output::Data(data) => TermOutput::Data { data },
            Output::Exit(code) => TermOutput::Exit { code },
        });
    })?)
}

#[tauri::command]
pub fn write_terminal(state: State<'_, AppState>, id: u64, data: String) -> CmdResult<()> {
    Ok(state.terminals.write(id, &data)?)
}

#[tauri::command]
pub fn resize_terminal(state: State<'_, AppState>, id: u64, cols: u16, rows: u16) -> CmdResult<()> {
    Ok(state.terminals.resize(id, cols, rows)?)
}

#[tauri::command]
pub fn close_terminal(state: State<'_, AppState>, id: u64) -> CmdResult<()> {
    Ok(state.terminals.close(id)?)
}
