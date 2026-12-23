//! Usage totals, provider limits and routing settings.

use crate::{Result, Store, parse_ts, ts};
use chrono::TimeDelta;
use omni_core::{ProjectId, ProviderId, QuotaWindow, Timestamp, TokenUsage};
use omni_usage::{Limit, ProviderState, ProviderUsage, Routing, Totals};
use rusqlite::{OptionalExtension, Row, params};
use std::collections::BTreeMap;

const STATE: &str = "windows, windows_at, limit_message, limited_at, limit_until";

type RawState = [Option<String>; 5];

fn raw_state(r: &Row, first: usize) -> rusqlite::Result<RawState> {
    Ok([
        r.get(first)?,
        r.get(first + 1)?,
        r.get(first + 2)?,
        r.get(first + 3)?,
        r.get(first + 4)?,
    ])
}

fn parse_state([windows, windows_at, message, since, until]: RawState) -> Result<ProviderState> {
    let time = |t: Option<String>| t.map(|t| parse_ts(&t)).transpose();
    Ok(ProviderState {
        windows: match windows {
            Some(w) => serde_json::from_str(&w)?,
            None => Vec::new(),
        },
        windows_at: time(windows_at)?,
        limit: match (message, time(since)?) {
            (Some(message), Some(since)) => Some(Limit {
                message,
                since,
                until: time(until)?,
            }),
            _ => None,
        },
    })
}

impl Store {
    /// Adds one turn to the totals. Kept apart from the event log, so that
    /// removing a project does not make its usage disappear.
    pub fn log_usage(
        &self,
        provider: &ProviderId,
        model: Option<&str>,
        u: &TokenUsage,
        at: Timestamp,
    ) -> Result<()> {
        self.conn().execute(
            "INSERT INTO usage_log (provider, model, at, input_tokens, output_tokens, cost_usd)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                provider.to_string(),
                model,
                ts(&at),
                u.input_tokens + u.cache_read_tokens + u.cache_write_tokens,
                u.output_tokens,
                u.cost_usd,
            ],
        )?;
        Ok(())
    }

    pub fn set_quota(
        &self,
        provider: &ProviderId,
        windows: &[QuotaWindow],
        at: Timestamp,
    ) -> Result<()> {
        self.conn().execute(
            "INSERT INTO provider_state (provider, windows, windows_at) VALUES (?1, ?2, ?3)
             ON CONFLICT (provider) DO UPDATE
             SET windows = excluded.windows, windows_at = excluded.windows_at",
            params![
                provider.to_string(),
                serde_json::to_string(windows)?,
                ts(&at)
            ],
        )?;
        Ok(())
    }

    pub fn set_limit(&self, provider: &ProviderId, limit: &Limit) -> Result<()> {
        self.conn().execute(
            "INSERT INTO provider_state (provider, limit_message, limited_at, limit_until)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (provider) DO UPDATE
             SET limit_message = excluded.limit_message, limited_at = excluded.limited_at,
                 limit_until = excluded.limit_until",
            params![
                provider.to_string(),
                limit.message,
                ts(&limit.since),
                limit.until.as_ref().map(ts)
            ],
        )?;
        Ok(())
    }

    /// The provider works (again).
    pub fn clear_limit(&self, provider: &ProviderId) -> Result<()> {
        self.conn().execute(
            "UPDATE provider_state SET limit_message = NULL, limited_at = NULL, limit_until = NULL
             WHERE provider = ?1 AND limit_message IS NOT NULL",
            [provider.to_string()],
        )?;
        Ok(())
    }

    /// The provider's quota and limit as they are `now`.
    pub fn provider_state(&self, provider: &ProviderId, now: Timestamp) -> Result<ProviderState> {
        let raw = self
            .conn()
            .query_row(
                &format!("SELECT {STATE} FROM provider_state WHERE provider = ?1"),
                [provider.to_string()],
                |r| raw_state(r, 0),
            )
            .optional()?;
        Ok(match raw {
            Some(raw) => parse_state(raw)?.at(now),
            None => ProviderState::default(),
        })
    }

    /// Every provider with recorded usage in the last 30 days or a known quota.
    pub fn usage_report(&self, now: Timestamp) -> Result<Vec<ProviderUsage>> {
        let mut report: BTreeMap<String, ProviderUsage> = BTreeMap::new();
        let conn = self.conn();
        let mut stmt = conn.prepare(&format!("SELECT provider, {STATE} FROM provider_state"))?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, raw_state(r, 1)?)))?;
        for row in rows {
            let (provider, raw) = row?;
            let entry = entry(&mut report, provider)?;
            entry.state = parse_state(raw)?.at(now);
        }
        let mut stmt = conn.prepare(
            "SELECT provider, COUNT(*), SUM(input_tokens), SUM(output_tokens), TOTAL(cost_usd)
             FROM usage_log WHERE at > ?1 AND at <= ?2 GROUP BY provider",
        )?;
        for days in [1, 7, 30] {
            let since = ts(&(now - TimeDelta::days(days)));
            let rows = stmt.query_map([since, ts(&now)], |r| {
                let totals = Totals {
                    turns: r.get(1)?,
                    input_tokens: r.get(2)?,
                    output_tokens: r.get(3)?,
                    cost_usd: r.get(4)?,
                };
                Ok((r.get::<_, String>(0)?, totals))
            })?;
            for row in rows {
                let (provider, totals) = row?;
                let entry = entry(&mut report, provider)?;
                match days {
                    1 => entry.day = totals,
                    7 => entry.week = totals,
                    _ => entry.month = totals,
                }
            }
        }
        Ok(report.into_values().collect())
    }

    /// The project's routing settings; the default if none were saved.
    pub fn routing(&self, id: ProjectId) -> Result<Routing> {
        let json: Option<String> = self
            .conn()
            .query_row(
                "SELECT routing FROM routing WHERE project_id = ?1",
                [id.to_string()],
                |r| r.get(0),
            )
            .optional()?;
        Ok(match json {
            Some(j) => serde_json::from_str(&j)?,
            None => Routing::default(),
        })
    }

    pub fn save_routing(&self, id: ProjectId, routing: &Routing) -> Result<()> {
        self.conn().execute(
            "INSERT INTO routing (project_id, routing) VALUES (?1, ?2)
             ON CONFLICT (project_id) DO UPDATE SET routing = excluded.routing",
            params![id.to_string(), serde_json::to_string(routing)?],
        )?;
        Ok(())
    }
}

fn entry(
    report: &mut BTreeMap<String, ProviderUsage>,
    provider: String,
) -> Result<&mut ProviderUsage> {
    let id: ProviderId = provider.parse()?;
    Ok(report.entry(provider).or_insert_with(|| ProviderUsage {
        provider: id,
        state: Default::default(),
        day: Default::default(),
        week: Default::default(),
        month: Default::default(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use omni_core::now;
    use std::path::Path;

    #[test]
    fn totals_outlive_the_project_and_split_by_period() {
        let s = Store::open_in_memory().unwrap();
        let now = now();
        let turn = |days, cost_usd| {
            let u = TokenUsage {
                input_tokens: 10,
                output_tokens: 5,
                cache_read_tokens: 100,
                cache_write_tokens: 1,
                cost_usd,
            };
            let at = now - TimeDelta::days(days);
            s.log_usage(&ProviderId::ClaudeCode, Some("haiku"), &u, at)
                .unwrap();
        };
        turn(0, Some(0.5));
        turn(3, None);
        turn(20, Some(1.0));
        turn(40, Some(9.0));
        let report = s.usage_report(now).unwrap();
        assert_eq!(report.len(), 1);
        let r = &report[0];
        let turns = [r.day.turns, r.week.turns, r.month.turns];
        assert_eq!(turns, [1, 2, 3]);
        assert_eq!((r.day.input_tokens, r.week.output_tokens), (111, 10));
        assert_eq!((r.week.cost_usd, r.month.cost_usd), (0.5, 1.5));
    }

    #[test]
    fn quota_and_limit_are_kept_apart() {
        let s = Store::open_in_memory().unwrap();
        let p = ProviderId::OpenAiCompat("deepseek".into());
        let now = parse_ts(&ts(&now())).unwrap();
        let later = now + TimeDelta::hours(1);
        let limit = Limit {
            message: "limit".into(),
            since: now,
            until: Some(later),
        };
        let windows = [QuotaWindow {
            name: "five_hour".into(),
            used: 0.4,
            resets_at: Some(later),
        }];
        assert_eq!(s.provider_state(&p, now).unwrap(), Default::default());
        s.set_limit(&p, &limit).unwrap();
        s.set_quota(&p, &windows, now).unwrap();
        let state = s.provider_state(&p, now).unwrap();
        assert_eq!(state.limit, Some(limit));
        assert_eq!(state.windows, windows);
        assert_eq!(s.usage_report(now).unwrap()[0].state, state);
        assert!(s.provider_state(&p, later).unwrap().limit.is_none());
        s.clear_limit(&p).unwrap();
        let state = s.provider_state(&p, now).unwrap();
        assert!(state.limit.is_none() && state.windows.len() == 1);
    }

    #[test]
    fn routing_is_saved_per_project() {
        let s = Store::open_in_memory().unwrap();
        let p = s.add_project("p", Path::new("/tmp/p")).unwrap();
        assert_eq!(s.routing(p.id).unwrap(), Routing::default());
        let routing = Routing {
            order: vec![ProviderId::Kimi],
            on_limit: omni_usage::OnLimit::Switch,
            rules: Vec::new(),
        };
        s.save_routing(p.id, &routing).unwrap();
        assert_eq!(s.routing(p.id).unwrap(), routing);
    }
}
