//! Orchestration: the [`SessionManager`] runs sessions, chooses providers and
//! hands tasks over. Delegation and racing arrive in later milestones.

mod handoff;
mod routing;
mod sessions;

pub use sessions::{Envelope, OrchestratorError, PendingApproval, SessionManager, StartRequest};
