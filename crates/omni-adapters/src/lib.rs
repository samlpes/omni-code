//! Agent adapters. Each provider is a compiled-in Rust adapter behind
//! [`AgentAdapter`]; it starts the agent and translates the provider's native
//! output into [`AgentEvent`]s.

pub mod acp;
mod bin;
pub mod claude;
pub mod codex;
mod process;

pub use bin::{detect_binary, locate_binary};

use async_trait::async_trait;
use omni_core::{AgentEvent, ApprovalKind, ProviderId, SessionOptions};
use serde::Serialize;
use std::path::PathBuf;
use tokio::sync::mpsc;

/// What to start: where, with which model and options, and optionally which
/// provider-native conversation to resume.
#[derive(Debug, Clone, Default)]
pub struct SessionSpec {
    pub cwd: PathBuf,
    pub model: Option<String>,
    pub options: SessionOptions,
    /// Provider-native conversation id to continue (see `AgentEvent::Started`).
    pub resume: Option<String>,
    /// The session's logged events when resuming. Adapters whose provider
    /// keeps no server-side conversation (HTTP APIs) rebuild context from it;
    /// CLI adapters ignore it.
    pub history: Vec<AgentEvent>,
    /// Our own tools (the project's notes) for this session.
    pub tools: Option<ToolServer>,
}

/// An MCP server on this computer.
#[derive(Clone)]
pub struct ToolServer {
    pub url: String,
    pub token: String,
}

/// What agents call our [`ToolServer`], and with it the prefix of its tools.
pub const TOOL_SERVER: &str = "omni-code";
/// Carries the token to CLIs: arguments are visible to other programs.
pub(crate) const TOKEN_ENV: &str = "OMNI_MCP_TOKEN";

// The token must not end up in logs.
impl std::fmt::Debug for ToolServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "ToolServer({})", self.url)
    }
}

/// The permission category and summary of a call to one of our own tools.
pub(crate) fn own_tool(name: &str, input: &serde_json::Value) -> Option<(ApprovalKind, String)> {
    let tool = name
        .strip_prefix("mcp__")?
        .strip_prefix(TOOL_SERVER)?
        .strip_prefix("__")?;
    match tool {
        "memory_search" => Some((ApprovalKind::Read, "Search the project's notes".into())),
        "memory_save" => {
            let text = input["text"].as_str().unwrap_or_default();
            Some((ApprovalKind::Memory, format!("Save a note: {text}")))
        }
        // Nothing starts before the user agrees.
        "subtask_propose" => {
            let title = input["title"].as_str().unwrap_or_default();
            Some((ApprovalKind::Read, format!("Propose a subtask: {title}")))
        }
        "subtask_list" => Some((ApprovalKind::Read, "List the subtasks".into())),
        _ => None,
    }
}

/// Input sent to a running agent.
#[derive(Debug, Clone)]
pub enum AgentInput {
    /// A user message (starts a turn, or is queued after the current one).
    Message(String),
    /// Stop the current turn; the agent stays alive for the next message.
    Interrupt,
    /// Answer an `AgentEvent::ApprovalRequest`.
    Approve { request_id: String, approved: bool },
    /// End the agent process.
    Shutdown,
}

/// A running agent. The event stream ends with `AgentEvent::Exited`, after
/// which the receiver yields `None`.
pub struct AgentSession {
    pub input: mpsc::UnboundedSender<AgentInput>,
    pub events: mpsc::Receiver<AgentEvent>,
}

/// Result of probing whether a provider can be used on this machine.
#[derive(Debug, Clone, Serialize)]
pub struct Detection {
    pub provider: ProviderId,
    pub installed: bool,
    /// `None` if the provider offers no quick way to tell.
    pub signed_in: Option<bool>,
    pub version: Option<String>,
    /// The executable or endpoint that was probed.
    pub target: String,
    pub error: Option<String>,
}

impl Detection {
    pub fn usable(&self) -> bool {
        self.installed && self.signed_in != Some(false)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum AdapterError {
    #[error("could not start `{program}`: {source}. Is it installed and on PATH?")]
    Spawn {
        program: String,
        #[source]
        source: std::io::Error,
    },
    #[error("{0}")]
    Other(String),
}

#[async_trait]
pub trait AgentAdapter: Send + Sync {
    fn provider(&self) -> ProviderId;
    async fn detect(&self) -> Detection;
    async fn start(&self, spec: SessionSpec) -> Result<AgentSession, AdapterError>;
}
