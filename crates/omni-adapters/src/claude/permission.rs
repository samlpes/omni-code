//! Turns Claude's `can_use_tool` requests into `ApprovalRequest`s.

use omni_core::{AgentEvent, ApprovalKind};
use omni_policy::{read_kind, write_kind};
use serde_json::Value;
use std::path::Path;

pub fn request(request_id: String, r: &Value, cwd: &Path) -> AgentEvent {
    let tool = r["tool_name"].as_str().unwrap_or("a tool");
    let input = &r["input"];
    let field = |k: &str| input[k].as_str();
    let path = field("file_path")
        .or_else(|| field("notebook_path"))
        .or_else(|| field("path"));
    let shown = path.map(|p| {
        Path::new(p)
            .strip_prefix(cwd)
            .map_or(p.to_string(), |rel| rel.display().to_string())
    });
    let with = |detail: Option<&str>| match detail {
        Some(d) => format!("{tool} {d}"),
        None => tool.to_string(),
    };
    let mut command = None;
    let (kind, summary) = match tool {
        "Bash" | "PowerShell" => {
            command = field("command").map(String::from);
            let line = command.as_deref().unwrap_or("a command");
            (ApprovalKind::Shell, format!("Run: {line}"))
        }
        "Write" | "Edit" | "MultiEdit" | "NotebookEdit" => (
            // Without a path there is nothing to judge: always ask.
            path.map_or(ApprovalKind::Other, |p| write_kind(p, cwd)),
            with(shown.as_deref()),
        ),
        "Read" | "Glob" | "Grep" | "LS" => (
            path.map_or(ApprovalKind::Other, |p| read_kind(p, cwd)),
            with(shown.as_deref().or(field("pattern"))),
        ),
        "WebFetch" | "WebSearch" => (
            ApprovalKind::Network,
            with(field("url").or_else(|| field("query"))),
        ),
        _ => crate::own_tool(tool, input)
            .unwrap_or_else(|| (ApprovalKind::Other, with(r["description"].as_str()))),
    };
    AgentEvent::ApprovalRequest {
        request_id,
        kind,
        summary,
        command,
        decided: None,
    }
}
