//! How much of each provider is used up, and which one to use next.
//!
//! Pure data and rules. `omni-store` keeps the numbers, `omni-orchestrator`
//! feeds and applies them.

mod routing;

pub use routing::{OnLimit, Routing, Rule};

use chrono::TimeDelta;
use omni_core::{ProviderId, QuotaWindow, Timestamp};
use serde::{Deserialize, Serialize};

/// How long a limit without a known end keeps a provider out of the choice.
const UNKNOWN_LIMIT: TimeDelta = TimeDelta::minutes(15);

/// A provider refused work because its quota is used up.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Limit {
    pub message: String,
    pub since: Timestamp,
    /// When the provider said it works again.
    pub until: Option<Timestamp>,
}

impl Limit {
    fn over(&self, now: Timestamp) -> bool {
        now >= self.until.unwrap_or(self.since + UNKNOWN_LIMIT)
    }
}

/// The last known quota of a provider, shared by all its sessions.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ProviderState {
    /// Empty if the provider does not report its quota.
    pub windows: Vec<QuotaWindow>,
    pub windows_at: Option<Timestamp>,
    pub limit: Option<Limit>,
}

impl ProviderState {
    /// The state as it is `now`: windows that have reset since are empty
    /// again, and a limit that has ended is gone.
    pub fn at(mut self, now: Timestamp) -> Self {
        for w in &mut self.windows {
            if w.resets_at.is_some_and(|t| t <= now) {
                w.used = 0.0;
                w.resets_at = None;
            }
        }
        self.limit = self.limit.filter(|l| !l.over(now));
        self
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct Totals {
    pub turns: u64,
    /// Including tokens read from and written to the provider's cache.
    pub input_tokens: u64,
    pub output_tokens: u64,
    /// As reported. For a subscription this is the value, not a bill.
    pub cost_usd: f64,
}

/// Everything the usage screen shows about one provider.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ProviderUsage {
    pub provider: ProviderId,
    #[serde(flatten)]
    pub state: ProviderState,
    pub day: Totals,
    pub week: Totals,
    pub month: Totals,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_reset_and_limits_end() {
        let now = omni_core::now();
        let hour = TimeDelta::hours(1);
        let window = |used, resets_at| QuotaWindow {
            name: "five_hour".into(),
            used,
            resets_at,
        };
        let limit = |since, until| Limit {
            message: "limit".into(),
            since,
            until,
        };
        let state = ProviderState {
            windows: vec![
                window(1.0, Some(now - hour)),
                window(0.6, Some(now + hour)),
                window(0.3, None),
            ],
            windows_at: Some(now - hour),
            limit: Some(limit(now - hour, Some(now + hour))),
        };
        let current = state.clone().at(now);
        let used: Vec<_> = current.windows.iter().map(|w| w.used).collect();
        assert_eq!(used, [0.0, 0.6, 0.3]);
        assert!(current.limit.is_some());
        assert!(state.at(now + hour).limit.is_none());

        let unknown = |age| ProviderState {
            limit: Some(limit(now - age, None)),
            ..Default::default()
        };
        assert!(unknown(TimeDelta::minutes(5)).at(now).limit.is_some());
        assert!(unknown(hour).at(now).limit.is_none());
    }
}
