use crate::{CoreError, NoteId, ProjectId, ProviderId, SessionId, TaskId, Timestamp};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Project {
    pub id: ProjectId,
    pub name: String,
    pub root: PathBuf,
    pub created_at: Timestamp,
}

/// Where a task's agent makes its changes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Isolation {
    /// Edit the project checkout directly (default for quick chats).
    #[default]
    InPlace,
    /// Dedicated git worktree + branch, reviewed and merged afterwards.
    Worktree,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    #[default]
    Draft,
    Running,
    AwaitingReview,
    Done,
    Failed,
    Cancelled,
}

/// How a task is worked on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskKind {
    #[default]
    Single,
    /// Its subtasks are attempts at the same work; the user keeps one.
    Race,
    /// Its agent proposes subtasks, whose work is merged into its worktree.
    Lead,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Task {
    pub id: TaskId,
    pub project_id: ProjectId,
    pub parent_id: Option<TaskId>,
    pub kind: TaskKind,
    pub title: String,
    pub prompt: String,
    pub provider: Option<ProviderId>,
    pub isolation: Isolation,
    pub status: TaskStatus,
    /// Commit from which a worktree task started; set once at creation.
    pub base_commit: Option<String>,
    /// Branch from which a worktree task started; set once at creation.
    pub target_branch: Option<String>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionStatus {
    #[default]
    Starting,
    Active,
    Finished,
    Errored,
}

/// Per-session launch options, persisted so a session can be resumed with
/// the same settings.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionOptions {
    /// A permission preset (`ask`, `auto_edit`, `read_only`, `full_auto`; see
    /// `omni-policy`) or a provider-native mode such as `plan`, which is
    /// passed to the agent as is. `None` = ask.
    #[serde(default)]
    pub permission_mode: Option<String>,
}

/// One conversation of one agent on one task.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Session {
    pub id: SessionId,
    pub task_id: TaskId,
    pub provider: ProviderId,
    pub model: Option<String>,
    pub options: SessionOptions,
    pub cwd: PathBuf,
    pub status: SessionStatus,
    pub started_at: Timestamp,
    pub ended_at: Option<Timestamp>,
}

/// A user-configured OpenAI-compatible API (DeepSeek, Moonshot, OpenRouter,
/// Ollama, ...). Its API key lives in the OS keyring under `name`, never here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Endpoint {
    /// Stable id, also the `ProviderId::OpenAiCompat` value: `[a-z0-9_-]+`.
    pub name: String,
    /// Base URL up to and including the version, e.g. `https://api.deepseek.com/v1`.
    pub base_url: String,
    /// Model ids offered in the UI; the first is the default.
    pub models: Vec<String>,
}

impl Endpoint {
    pub fn valid_name(name: &str) -> bool {
        !name.is_empty()
            && name.len() <= 40
            && name
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
    }
}

/// Lowercase snake_case string form for enums stored as TEXT.
macro_rules! str_enum {
    ($ty:ident, $kind:literal, { $($variant:ident => $s:literal),+ $(,)? }) => {
        impl $ty {
            pub fn as_str(self) -> &'static str {
                match self { $(Self::$variant => $s),+ }
            }
        }
        impl std::str::FromStr for $ty {
            type Err = CoreError;
            fn from_str(s: &str) -> Result<Self, Self::Err> {
                match s {
                    $($s => Ok(Self::$variant),)+
                    _ => Err(CoreError::UnknownVariant { kind: $kind, value: s.into() }),
                }
            }
        }
    };
}

/// Something agents should know in later tasks of a project.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Note {
    pub id: NoteId,
    pub project_id: ProjectId,
    pub kind: NoteKind,
    pub text: String,
    /// The agent that wrote it; `None` once the user wrote or edited it.
    pub author: Option<ProviderId>,
    /// The task it comes from, while that exists.
    pub task_id: Option<TaskId>,
    pub updated_at: Timestamp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NoteKind {
    /// What was chosen, and why.
    Decision,
    /// How something is or works.
    Fact,
}

str_enum!(TaskKind, "task kind", { Single => "single", Race => "race", Lead => "lead" });
str_enum!(NoteKind, "note kind", { Decision => "decision", Fact => "fact" });
str_enum!(Isolation, "isolation", { InPlace => "in_place", Worktree => "worktree" });
str_enum!(TaskStatus, "task status", {
    Draft => "draft", Running => "running", AwaitingReview => "awaiting_review",
    Done => "done", Failed => "failed", Cancelled => "cancelled",
});
str_enum!(SessionStatus, "session status", {
    Starting => "starting", Active => "active", Finished => "finished", Errored => "errored",
});
