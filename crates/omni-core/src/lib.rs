//! Domain types shared across the Omni-Code engine and UI.
//!
//! Everything here is plain data (serde-serializable) so it can cross the
//! Tauri IPC boundary and be persisted by `omni-store` unchanged.

mod event;
mod ids;
mod model;
mod provider;

pub use event::{AgentEvent, ApprovalKind, QuotaWindow, TokenUsage};
pub use ids::{NoteId, ProjectId, SessionId, TaskId};
pub use model::{
    Endpoint, Isolation, Note, NoteKind, Project, Session, SessionOptions, SessionStatus, Task,
    TaskKind, TaskStatus,
};
pub use provider::ProviderId;

/// Timestamp type used throughout the engine.
pub type Timestamp = chrono::DateTime<chrono::Utc>;

/// Current UTC time.
pub fn now() -> Timestamp {
    chrono::Utc::now()
}

#[derive(Debug, thiserror::Error)]
pub enum CoreError {
    #[error("unknown {kind}: {value}")]
    UnknownVariant { kind: &'static str, value: String },
}
