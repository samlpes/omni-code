use crate::CoreError;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::str::FromStr;

/// Which agent backend runs a session.
///
/// CLI providers use the user's subscription through the vendor's own CLI;
/// `OpenAiCompat` calls an OpenAI-compatible HTTP API (DeepSeek, Moonshot/Kimi,
/// OpenRouter, Ollama, ...) identified by a user-defined endpoint name.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", content = "endpoint", rename_all = "snake_case")]
pub enum ProviderId {
    ClaudeCode,
    Codex,
    Gemini,
    Kimi,
    OpenAiCompat(String),
    /// Any CLI run raw in a terminal pane (unmanaged).
    Pty(String),
}

impl ProviderId {
    pub fn display_name(&self) -> String {
        match self {
            Self::ClaudeCode => "Claude Code".into(),
            Self::Codex => "Codex".into(),
            Self::Gemini => "Gemini".into(),
            Self::Kimi => "Kimi".into(),
            Self::OpenAiCompat(e) => format!("API: {e}"),
            Self::Pty(cmd) => format!("Terminal: {cmd}"),
        }
    }
}

/// Compact string form used for storage: `claude_code`, `openai_compat:deepseek`, ...
impl fmt::Display for ProviderId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ClaudeCode => f.write_str("claude_code"),
            Self::Codex => f.write_str("codex"),
            Self::Gemini => f.write_str("gemini"),
            Self::Kimi => f.write_str("kimi"),
            Self::OpenAiCompat(e) => write!(f, "openai_compat:{e}"),
            Self::Pty(c) => write!(f, "pty:{c}"),
        }
    }
}

impl FromStr for ProviderId {
    type Err = CoreError;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ok(match s.split_once(':') {
            None => match s {
                "claude_code" => Self::ClaudeCode,
                "codex" => Self::Codex,
                "gemini" => Self::Gemini,
                "kimi" => Self::Kimi,
                _ => return Err(unknown(s)),
            },
            Some(("openai_compat", e)) if !e.is_empty() => Self::OpenAiCompat(e.into()),
            Some(("pty", c)) if !c.is_empty() => Self::Pty(c.into()),
            Some(_) => return Err(unknown(s)),
        })
    }
}

fn unknown(s: &str) -> CoreError {
    CoreError::UnknownVariant {
        kind: "provider",
        value: s.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn string_round_trip() {
        for p in [
            ProviderId::ClaudeCode,
            ProviderId::Codex,
            ProviderId::Gemini,
            ProviderId::Kimi,
            ProviderId::OpenAiCompat("deepseek".into()),
            ProviderId::Pty("kimi".into()),
        ] {
            assert_eq!(p.to_string().parse::<ProviderId>().unwrap(), p);
        }
        assert!("nope".parse::<ProviderId>().is_err());
        assert!("openai_compat:".parse::<ProviderId>().is_err());
    }
}
