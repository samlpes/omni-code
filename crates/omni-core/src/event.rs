use crate::{ProviderId, SessionId, Timestamp};
use serde::{Deserialize, Serialize};

/// Normalized stream event. Every adapter (CLI or API) translates its native
/// output into this shape; the UI, store, policy and usage layers only see these.
///
/// Streaming contract: `delta: true` events are ephemeral UI updates and are
/// never persisted. Every streamed block is followed by the same content with
/// `delta: false`, which replaces the accumulated deltas and is what history keeps.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AgentEvent {
    /// The agent process is up. `native_session_id` is the provider's own
    /// conversation id, used to resume the conversation later.
    Started {
        native_session_id: Option<String>,
        model: Option<String>,
    },
    /// A message the user sent to the agent.
    User {
        text: String,
    },
    /// Assistant text.
    Text {
        text: String,
        delta: bool,
    },
    Thinking {
        text: String,
        delta: bool,
    },
    ToolCall {
        call_id: String,
        name: String,
        input: serde_json::Value,
    },
    ToolResult {
        call_id: String,
        output: String,
        is_error: bool,
    },
    FileEdit {
        path: String,
        diff: Option<String>,
    },
    /// The agent waits for the user to allow or deny an action. Answered
    /// with `AgentInput::Approve`; the answer is logged as `ApprovalResolved`.
    ApprovalRequest {
        request_id: String,
        kind: ApprovalKind,
        summary: String,
        /// The exact shell command, when the request is about one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        command: Option<String>,
        /// Set if the policy answered instead of the user.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        decided: Option<bool>,
    },
    /// An approval request was answered (or cancelled, `approved: false`).
    ApprovalResolved {
        request_id: String,
        approved: bool,
    },
    Usage(TokenUsage),
    /// Provider signalled a rate/quota limit. `resets_at` is RFC 3339 when known.
    RateLimit {
        message: String,
        resets_at: Option<String>,
    },
    /// How much of the provider's quota is used. Kept per provider, not in
    /// the session's log, and not shown in the chat.
    Quota {
        windows: Vec<QuotaWindow>,
    },
    /// Another agent took over this session's task in a new session.
    SwitchedTo {
        session_id: SessionId,
        provider: ProviderId,
    },
    /// The current turn finished; the agent is idle and waiting for input.
    Done {
        summary: Option<String>,
    },
    Error {
        message: String,
    },
    /// The agent process ended. No further events follow for this run.
    Exited {
        code: Option<i32>,
    },
}

impl AgentEvent {
    /// Ephemeral streaming fragments: shown live, never persisted.
    pub fn is_delta(&self) -> bool {
        matches!(
            self,
            Self::Text { delta: true, .. } | Self::Thinking { delta: true, .. }
        )
    }

    /// Short stable tag, used as an indexed column in the event log.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Started { .. } => "started",
            Self::User { .. } => "user",
            Self::Exited { .. } => "exited",
            Self::Text { .. } => "text",
            Self::Thinking { .. } => "thinking",
            Self::ToolCall { .. } => "tool_call",
            Self::ToolResult { .. } => "tool_result",
            Self::FileEdit { .. } => "file_edit",
            Self::ApprovalRequest { .. } => "approval_request",
            Self::ApprovalResolved { .. } => "approval_resolved",
            Self::Usage(_) => "usage",
            Self::RateLimit { .. } => "rate_limit",
            Self::Quota { .. } => "quota",
            Self::SwitchedTo { .. } => "switched_to",
            Self::Done { .. } => "done",
            Self::Error { .. } => "error",
        }
    }
}

/// Permission categories understood by the unified policy layer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalKind {
    Read,
    WriteInProject,
    WriteOutside,
    Shell,
    Network,
    GitPush,
    /// Add to the project's shared notes, which live in the app.
    Memory,
    Other,
}

/// One rolling quota window of a subscription.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QuotaWindow {
    /// The provider's name for it, e.g. `five_hour` or `seven_day`.
    pub name: String,
    /// Used share: 0 to 1, more if the provider allows going over.
    pub used: f64,
    pub resets_at: Option<Timestamp>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TokenUsage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    /// Reported or estimated cost; `None` for subscription usage with no price.
    pub cost_usd: Option<f64>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serializes_with_type_tag() {
        let e = AgentEvent::Text {
            text: "hi".into(),
            delta: true,
        };
        let v = serde_json::to_value(&e).unwrap();
        assert_eq!(v["type"], "text");
        assert_eq!(serde_json::from_value::<AgentEvent>(v).unwrap(), e);

        let u = AgentEvent::Usage(TokenUsage {
            input_tokens: 3,
            ..Default::default()
        });
        let v = serde_json::to_value(&u).unwrap();
        assert_eq!(v["type"], "usage");
        assert_eq!(v["input_tokens"], 3);
        assert_eq!(u.kind(), "usage");
    }

    #[test]
    fn reads_approval_requests_logged_before_the_policy_fields() {
        let old = r#"{"type":"approval_request","request_id":"r","kind":"shell","summary":"ls"}"#;
        let e: AgentEvent = serde_json::from_str(old).unwrap();
        assert_eq!(serde_json::to_string(&e).unwrap(), old);
    }
}
