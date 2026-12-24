//! Orchestration: the [`SessionManager`] runs sessions, chooses providers and
//! hands tasks over; `team` runs races and the subtasks of lead agents.

mod handoff;
mod routing;
mod sessions;
mod team;

pub use sessions::{Envelope, OrchestratorError, PendingApproval, SessionManager, StartRequest};
pub use team::{RaceRequest, SubtaskReport};
