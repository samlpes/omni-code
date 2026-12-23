//! Orchestration. M1 provides the [`SessionManager`]; routing, delegation and
//! racing arrive in later milestones.

mod sessions;

pub use sessions::{Envelope, OrchestratorError, PendingApproval, SessionManager, StartRequest};
