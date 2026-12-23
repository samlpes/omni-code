//! The MCP protocol: one JSON-RPC message in, one out. Stateless; who is
//! asking comes from the [`Scope`] of the connection's token.

use crate::search;
use omni_core::{ApprovalKind, NoteKind, ProjectId, ProviderId, TaskId};
use omni_policy::{Decision, Preset};
use omni_store::{Store, StoreError};
use serde_json::{Value, json};

const VERSIONS: [&str; 3] = ["2025-06-18", "2025-03-26", "2024-11-05"];

/// The agent session a token belongs to, and thereby what it can reach.
#[derive(Debug, Clone)]
pub struct Scope {
    pub project: ProjectId,
    pub task: TaskId,
    pub provider: ProviderId,
    pub preset: Preset,
}

/// The answer to `msg`, or `None` if it needs none (a notification).
pub fn handle(store: &Store, scope: &Scope, msg: &Value) -> Option<Value> {
    let id = msg.get("id")?;
    let result = match msg["method"].as_str() {
        Some("initialize") => {
            let asked = msg.pointer("/params/protocolVersion");
            let version = VERSIONS.iter().find(|v| asked == Some(&json!(v)));
            Ok(json!({
                "protocolVersion": version.unwrap_or(&VERSIONS[0]),
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "omni-code", "version": env!("CARGO_PKG_VERSION")},
            }))
        }
        Some("ping") => Ok(json!({})),
        Some("tools/list") => Ok(json!({"tools": definitions()})),
        Some("tools/call") => {
            let args = &msg["params"]["arguments"];
            match msg.pointer("/params/name").and_then(Value::as_str) {
                Some("memory_search") => Ok(outcome(find(store, scope, args))),
                Some("memory_save") => Ok(outcome(save(store, scope, args))),
                _ => Err((-32602, "Unknown tool")),
            }
        }
        _ => Err((-32601, "Method not found")),
    };
    Some(match result {
        Ok(r) => json!({"jsonrpc": "2.0", "id": id, "result": r}),
        Err((code, message)) => {
            json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
        }
    })
}

fn definitions() -> Value {
    json!([
        {
            "name": "memory_search",
            "description": "Search the notes shared by the agents of this project: decisions and \
                facts from earlier tasks. They are background and may be outdated.",
            "inputSchema": {"type": "object", "properties": {
                "query": {"type": "string", "description": "Words to look for; empty for the latest notes"},
            }},
            "annotations": {"readOnlyHint": true, "openWorldHint": false},
        },
        {
            "name": "memory_save",
            "description": "Save a decision or lasting fact that agents need in later tasks of \
                this project. Short, one thing per note. Never save progress or secrets.",
            "inputSchema": {"type": "object", "properties": {
                "kind": {"type": "string", "enum": ["decision", "fact"]},
                "text": {"type": "string", "description": "One or two sentences; for a decision, include the reason"},
                "replaces": {"type": "string", "description": "Id of an outdated note (from memory_search) to replace"},
            }, "required": ["kind", "text"]},
            "annotations": {"readOnlyHint": false, "destructiveHint": false, "openWorldHint": false},
        },
    ])
}

fn outcome(result: Result<String, String>) -> Value {
    let is_error = result.is_err();
    let text = result.unwrap_or_else(|e| e);
    json!({"content": [{"type": "text", "text": text}], "isError": is_error})
}

fn message(e: StoreError) -> String {
    match e {
        StoreError::Invalid(m) => m,
        e => {
            tracing::error!("memory tool failed: {e}");
            "The notes are not available right now".into()
        }
    }
}

fn find(store: &Store, scope: &Scope, args: &Value) -> Result<String, String> {
    let notes = store.list_notes(scope.project).map_err(message)?;
    let hits = search(&notes, args["query"].as_str().unwrap_or_default());
    if hits.is_empty() {
        return Ok("No notes found.".into());
    }
    let lines = hits
        .iter()
        .map(|n| format!("{} ({})", crate::line(n).trim_end(), n.id));
    Ok(lines.collect::<Vec<_>>().join("\n"))
}

fn save(store: &Store, scope: &Scope, args: &Value) -> Result<String, String> {
    // Not every agent asks before it calls a tool, so a ban holds here.
    let policy = store.project_policy(scope.project).map_err(message)?;
    if policy.decide(scope.preset, ApprovalKind::Memory, None) == Decision::Deny {
        return Err("The user does not allow agents to save notes in this project".into());
    }
    let kind: NoteKind = args["kind"]
        .as_str()
        .and_then(|k| k.parse().ok())
        .ok_or("kind must be `decision` or `fact`")?;
    let text = args["text"].as_str().ok_or("text is required")?;
    let from = (&scope.provider, scope.task);
    match args["replaces"].as_str().filter(|r| !r.is_empty()) {
        Some(old) => {
            let old = old.parse().map_err(|_| "`replaces` is not a note id")?;
            store.replace_note(scope.project, old, kind, text, from)
        }
        None => store
            .add_note(scope.project, kind, text, Some(from))
            .map(drop),
    }
    .map_err(message)?;
    Ok("Saved.".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use omni_core::Isolation;
    use omni_policy::ProjectPolicy;
    use std::path::Path;

    #[test]
    fn speaks_mcp() {
        let store = Store::open_in_memory().unwrap();
        let project = store.add_project("p", Path::new("/tmp/p")).unwrap().id;
        let task = store
            .create_task(project, "t", "", None, Isolation::InPlace)
            .unwrap()
            .id;
        let scope = Scope {
            project,
            task,
            provider: ProviderId::Kimi,
            preset: Preset::Ask,
        };
        let ask = |method: &str, params: Value| {
            let msg = json!({"jsonrpc": "2.0", "id": "a", "method": method, "params": params});
            handle(&store, &scope, &msg).unwrap()
        };
        let init = |v: &str| {
            let r = ask("initialize", json!({"protocolVersion": v}));
            r["result"]["protocolVersion"].as_str().unwrap().to_string()
        };
        assert_eq!(init("2025-03-26"), "2025-03-26");
        assert_eq!(init("2999-01-01"), VERSIONS[0]);
        let note = json!({"jsonrpc": "2.0", "method": "notifications/initialized"});
        assert!(handle(&store, &scope, &note).is_none());
        assert_eq!(ask("nope", json!({}))["error"]["code"], -32601);
        let tools = ask("tools/list", json!({}));
        assert_eq!(tools["result"]["tools"].as_array().unwrap().len(), 2);

        let call = |name: &str, args: Value| {
            let r = ask("tools/call", json!({"name": name, "arguments": args}));
            let r = &r["result"];
            let text = r["content"][0]["text"].as_str().unwrap().to_string();
            (text, r["isError"] == true)
        };
        let save = |text: &str, replaces: &str| {
            call(
                "memory_save",
                json!({"kind": "decision", "text": text, "replaces": replaces}),
            )
        };
        assert!(!save("Use SQLite", "").1);
        let id = store.list_notes(project).unwrap()[0].id.to_string();
        let (found, _) = call("memory_search", json!({"query": "sqlite"}));
        assert_eq!(found, format!("- decision by Kimi: Use SQLite ({id})"));
        assert!(!save("Use Postgres", &id).1);
        assert_eq!(store.list_notes(project).unwrap()[0].text, "Use Postgres");
        assert!(save("x", "nonsense").1);
        assert!(call("memory_save", json!({"kind": "poem", "text": "x"})).1);

        let policy = ProjectPolicy {
            overrides: [(ApprovalKind::Memory, Decision::Deny)].into(),
            ..Default::default()
        };
        store.save_project_policy(project, &policy).unwrap();
        assert!(save("Another", "").1);
        assert_eq!(store.list_notes(project).unwrap().len(), 1);
    }
}
