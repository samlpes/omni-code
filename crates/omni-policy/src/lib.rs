//! One permission policy for every managed agent.
//!
//! Adapters run their agent in a mode where it asks, and turn each question
//! into an `ApprovalRequest`. The orchestrator passes it to
//! [`ProjectPolicy::decide`] and only bothers the user with `Ask`. A session
//! picks a [`Preset`]; the project can override single categories and list
//! commands that may always run.
//!
//! Policies live in the app's database, not in the project: an agent that can
//! edit project files must not be able to grant itself permissions.

mod path;

pub use path::{Scope, read_kind, scope, write_kind};

use omni_core::ApprovalKind;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Decision {
    Allow,
    Ask,
    Deny,
}

/// The starting point for a session, stored as `SessionOptions::permission_mode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Preset {
    /// Ask before anything but reading the project.
    #[default]
    Ask,
    /// Edit project files freely, ask for the rest.
    AutoEdit,
    /// No writes and no commands, whatever the project allows.
    ReadOnly,
    /// Never ask.
    FullAuto,
}

impl Preset {
    /// The preset a stored permission mode names. `None` for provider-native
    /// modes (`plan`, and what sessions stored before presets existed).
    pub fn parse(mode: &str) -> Option<Self> {
        Some(match mode {
            "ask" => Self::Ask,
            "auto_edit" => Self::AutoEdit,
            "read_only" => Self::ReadOnly,
            "full_auto" => Self::FullAuto,
            _ => return None,
        })
    }

    /// The preset that decides a session's requests.
    pub fn of_session(mode: Option<&str>) -> Self {
        match mode {
            Some("plan") => Self::ReadOnly,
            Some(m) => Self::parse(m).unwrap_or_default(),
            None => Self::default(),
        }
    }

    fn decide(self, kind: ApprovalKind) -> Decision {
        use ApprovalKind::*;
        match (self, kind) {
            (_, Read | Memory) | (Self::FullAuto, _) | (Self::AutoEdit, WriteInProject) => {
                Decision::Allow
            }
            (Self::ReadOnly, WriteInProject | WriteOutside | Shell | GitPush) => Decision::Deny,
            _ => Decision::Ask,
        }
    }
}

/// What a project allows, on top of each session's preset.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProjectPolicy {
    /// Preselected for new sessions.
    pub preset: Preset,
    /// Categories decided the same way in every session.
    pub overrides: BTreeMap<ApprovalKind, Decision>,
    /// Commands that run without asking: `cargo test` also covers
    /// `cargo test -p x`, but never a line that runs anything else as well.
    pub allowed_commands: Vec<String>,
}

impl ProjectPolicy {
    pub fn decide(&self, preset: Preset, kind: ApprovalKind, command: Option<&str>) -> Decision {
        let base = preset.decide(kind);
        if preset == Preset::ReadOnly && base == Decision::Deny {
            return Decision::Deny;
        }
        let decision = self.overrides.get(&kind).copied().unwrap_or(base);
        let is_command = matches!(kind, ApprovalKind::Shell | ApprovalKind::GitPush);
        if decision == Decision::Ask
            && is_command
            && command.is_some_and(|c| self.allows_command(c))
        {
            return Decision::Allow;
        }
        decision
    }

    fn allows_command(&self, command: &str) -> bool {
        // Anything that could chain, substitute, redirect or expand to another
        // command disqualifies the line, on POSIX shells, cmd and PowerShell.
        if command.contains(|c: char| ";&|<>$`(){}%^\\\"'#!*?[]~".contains(c) || c.is_control()) {
            return false;
        }
        let words: Vec<&str> = command.split_whitespace().collect();
        self.allowed_commands.iter().any(|allowed| {
            let allowed: Vec<&str> = allowed.split_whitespace().collect();
            !allowed.is_empty() && words.starts_with(&allowed)
        })
    }
}

/// `GitPush` for shell commands that seem to push, else `Shell`. Errs on the
/// side of `GitPush`; it cannot see through scripts or aliases.
pub fn command_kind(command: &str) -> ApprovalKind {
    let mut words = command
        .split(|c: char| c.is_whitespace() || ";&|()\"'`".contains(c))
        .filter(|w| !w.is_empty());
    let is_git = |w: &str| {
        let name = w.rsplit(['/', '\\']).next().unwrap_or(w);
        name.eq_ignore_ascii_case("git") || name.eq_ignore_ascii_case("git.exe")
    };
    if words.by_ref().any(is_git) && words.any(|w| w == "push" || w == "send-pack") {
        ApprovalKind::GitPush
    } else {
        ApprovalKind::Shell
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ApprovalKind::*;
    use Decision::*;

    #[test]
    fn presets() {
        let p = ProjectPolicy::default();
        let row = |preset| {
            [
                Read,
                WriteInProject,
                WriteOutside,
                Shell,
                Network,
                GitPush,
                Other,
            ]
            .map(|k| p.decide(preset, k, Some("ls")))
        };
        assert_eq!(row(Preset::Ask), [Allow, Ask, Ask, Ask, Ask, Ask, Ask]);
        assert_eq!(
            row(Preset::AutoEdit),
            [Allow, Allow, Ask, Ask, Ask, Ask, Ask]
        );
        assert_eq!(
            row(Preset::ReadOnly),
            [Allow, Deny, Deny, Deny, Ask, Deny, Ask]
        );
        assert_eq!(row(Preset::FullAuto), [Allow; 7]);
        // Notes are not project files; a project can still forbid them.
        assert_eq!(p.decide(Preset::ReadOnly, Memory, None), Allow);
        let p = ProjectPolicy {
            overrides: [(Memory, Deny)].into(),
            ..Default::default()
        };
        assert_eq!(p.decide(Preset::FullAuto, Memory, None), Deny);
    }

    #[test]
    fn session_modes() {
        assert_eq!(Preset::of_session(Some("full_auto")), Preset::FullAuto);
        assert_eq!(Preset::of_session(Some("plan")), Preset::ReadOnly);
        // Provider-native modes of older sessions never loosen the policy.
        for m in [None, Some("yolo"), Some("bypassPermissions"), Some("")] {
            assert_eq!(Preset::of_session(m), Preset::Ask);
        }
    }

    #[test]
    fn overrides_apply_except_to_read_only_sessions() {
        let p = ProjectPolicy {
            overrides: [(Network, Allow), (GitPush, Deny), (Shell, Allow)].into(),
            ..Default::default()
        };
        assert_eq!(p.decide(Preset::Ask, Network, None), Allow);
        assert_eq!(p.decide(Preset::FullAuto, GitPush, None), Deny);
        assert_eq!(p.decide(Preset::ReadOnly, Shell, None), Deny);
    }

    #[test]
    fn allowed_commands_match_whole_words_of_a_single_command() {
        let p = ProjectPolicy {
            allowed_commands: vec!["cargo test".into(), "ls".into(), "  ".into()],
            ..Default::default()
        };
        let d = |c| p.decide(Preset::Ask, Shell, Some(c));
        for ok in ["cargo test", "cargo  test -p omni-core", "ls src"] {
            assert_eq!(d(ok), Allow, "{ok}");
        }
        for no in [
            "cargo tests",
            "cargo",
            "lsof",
            "",
            "cargo test && rm -rf x",
            "cargo test; rm x",
            "cargo test | sh",
            "cargo test & rm x",
            "cargo test\nrm x",
            "cargo test $(rm x)",
            "cargo test `rm x`",
            "cargo test > src/lib.rs",
            "ls <(rm x)",
            "ls %COMSPEC%",
            "ls \"a\"",
            "FOO=1 ls",
        ] {
            assert_eq!(d(no), Ask, "{no:?}");
        }
        assert_eq!(p.decide(Preset::ReadOnly, Shell, Some("ls")), Deny);
        assert_eq!(p.decide(Preset::Ask, Shell, None), Ask);
        // An allowed command never decides another category.
        assert_eq!(p.decide(Preset::Ask, Other, Some("ls")), Ask);
    }

    #[test]
    fn an_explicit_deny_beats_allowed_commands() {
        let p = ProjectPolicy {
            overrides: [(Shell, Deny)].into(),
            allowed_commands: vec!["ls".into()],
            ..Default::default()
        };
        assert_eq!(p.decide(Preset::FullAuto, Shell, Some("ls")), Deny);
    }

    #[test]
    fn recognizes_pushes() {
        for c in [
            "git push",
            "cd x && git -C y push origin main",
            "/usr/bin/git push",
            "sh -c 'git push'",
        ] {
            assert_eq!(command_kind(c), GitPush, "{c}");
        }
        for c in ["git status", "push", "npm run push", "echo digit push"] {
            assert_eq!(command_kind(c), Shell, "{c}");
        }
    }

    #[test]
    fn stored_form() {
        let json = r#"{"preset":"auto_edit","overrides":{"git_push":"deny"}}"#;
        let p: ProjectPolicy = serde_json::from_str(json).unwrap();
        assert_eq!(p.preset, Preset::AutoEdit);
        assert_eq!(p.overrides[&GitPush], Deny);
        let again = serde_json::to_string(&p).unwrap();
        assert_eq!(serde_json::from_str::<ProjectPolicy>(&again).unwrap(), p);
    }
}
