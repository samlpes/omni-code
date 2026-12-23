//! Per-project rules for choosing a provider.

use omni_core::ProviderId;
use serde::{Deserialize, Serialize};

/// What happens to a task whose provider reaches its limit.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OnLimit {
    /// Offer the alternatives and wait for the user.
    #[default]
    Ask,
    /// Continue with the next available provider in `Routing::order`.
    Switch,
}

/// Tasks that mention one of `words` go to `provider`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rule {
    pub words: Vec<String>,
    pub provider: ProviderId,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Routing {
    /// Providers that may be chosen automatically, best first. An API
    /// endpoint costs money per use, so it is only here if the user added it.
    pub order: Vec<ProviderId>,
    pub on_limit: OnLimit,
    /// The first matching rule wins over `order`.
    pub rules: Vec<Rule>,
}

impl Default for Routing {
    fn default() -> Self {
        Self {
            order: vec![
                ProviderId::ClaudeCode,
                ProviderId::Codex,
                ProviderId::Gemini,
                ProviderId::Kimi,
            ],
            on_limit: OnLimit::Ask,
            rules: Vec::new(),
        }
    }
}

impl Routing {
    /// The provider a rule picks for a task with this text.
    pub fn rule_for(&self, text: &str) -> Option<&ProviderId> {
        let text = words(text);
        self.rules
            .iter()
            .find(|r| {
                r.words.iter().any(|w| {
                    let w = words(w);
                    !w.trim().is_empty() && text.contains(&w)
                })
            })
            .map(|r| &r.provider)
    }
}

/// Lowercase words separated and surrounded by single spaces, so that a
/// substring search only finds whole words.
fn words(s: &str) -> String {
    let lower = s.to_lowercase();
    let list: Vec<_> = lower
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect();
    format!(" {} ", list.join(" "))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rules_match_whole_words_and_phrases() {
        let rule = |words: &[&str], provider| Rule {
            words: words.iter().map(|w| w.to_string()).collect(),
            provider,
        };
        let r = Routing {
            rules: vec![
                rule(&["", " - "], ProviderId::Codex),
                rule(&["UI", "style sheet"], ProviderId::Gemini),
                rule(&["test", "ui"], ProviderId::Kimi),
            ],
            ..Default::default()
        };
        assert_eq!(r.rule_for("Fix the ui, please"), Some(&ProviderId::Gemini));
        assert_eq!(r.rule_for("new Style-Sheet"), Some(&ProviderId::Gemini));
        assert_eq!(r.rule_for("Add a TEST"), Some(&ProviderId::Kimi));
        assert_eq!(r.rule_for("build the latest guide"), None);
    }

    #[test]
    fn missing_fields_get_defaults() {
        let r: Routing = serde_json::from_str(r#"{"on_limit":"switch"}"#).unwrap();
        assert_eq!(r.on_limit, OnLimit::Switch);
        assert_eq!(r.order, Routing::default().order);
    }
}
