//! Chooses providers by the project's routing settings and what is available.

use crate::sessions::{Result, SessionManager, Shared};
use omni_core::{ProviderId, Session, SessionId, SessionOptions, Task};
use omni_policy::Preset;
use omni_usage::OnLimit;
use std::pin::Pin;
use std::sync::Arc;

impl SessionManager {
    /// The provider for a task that leaves the choice to Omni-Code.
    pub(crate) async fn choose(&self, task: &Task, mode: Option<&str>) -> Result<ProviderId> {
        let routing = self.store().routing(task.project_id)?;
        let text = format!("{}\n{}", task.title, task.prompt);
        let rule = routing.rule_for(&text).cloned();
        if let Some(p) = &rule
            && self.available(p).await?
        {
            return Ok(p.clone());
        }
        for p in &routing.order {
            if can_work_in(p, mode) && self.available(p).await? {
                return Ok(p.clone());
            }
        }
        // Nothing is available: let the first choice explain why.
        Ok(rule
            .into_iter()
            .chain(routing.order)
            .find(|p| self.adapter(p).is_ok())
            .unwrap_or(ProviderId::ClaudeCode))
    }

    /// Providers that could take over a session now, best first. Those
    /// outside the routing order come last; only the user may pick them.
    pub async fn alternatives(&self, id: SessionId) -> Result<Vec<ProviderId>> {
        let session = self.store().get_session(id)?;
        let task = self.store().get_task(session.task_id)?;
        let mut all = self.store().routing(task.project_id)?.order;
        let mut others: Vec<_> = self.shared.adapters().keys().cloned().collect();
        others.sort_by_key(ToString::to_string);
        all.extend(others);
        let mut out = Vec::new();
        for p in all {
            if p != session.provider && !out.contains(&p) && self.available(&p).await? {
                out.push(p);
            }
        }
        Ok(out)
    }

    /// Whether a provider is installed, signed in and below its limit, as far
    /// as known.
    async fn available(&self, p: &ProviderId) -> Result<bool> {
        let Ok(adapter) = self.adapter(p) else {
            return Ok(false);
        };
        let state = self.store().provider_state(p, omni_core::now())?;
        if state.limit.is_some() {
            return Ok(false);
        }
        let known = self.shared.usable().get(p).copied();
        if let Some(usable) = known {
            return Ok(usable);
        }
        let usable = adapter.detect().await.usable();
        self.shared.usable().insert(p.clone(), usable);
        Ok(usable)
    }
}

/// Continues the task of a session that hit its limit with the next provider,
/// if the project wants that. Otherwise the chat offers the alternatives.
///
/// Boxed because a new session's pump may switch again.
pub(crate) fn switch(
    shared: Arc<Shared>,
    session: Session,
) -> Pin<Box<dyn Future<Output = ()> + Send>> {
    Box::pin(async move {
        let mgr = SessionManager { shared };
        if let Err(e) = mgr.try_switch(&session).await {
            tracing::error!(session = %session.id, "could not switch the provider: {e}");
        }
    })
}

impl SessionManager {
    async fn try_switch(&self, session: &Session) -> Result<()> {
        let task = self.store().get_task(session.task_id)?;
        let routing = self.store().routing(task.project_id)?;
        if routing.on_limit != OnLimit::Switch {
            return Ok(());
        }
        let mode = session.options.permission_mode.as_deref();
        for p in routing.order {
            if p == session.provider || !can_work_in(&p, mode) || !self.available(&p).await? {
                continue;
            }
            let options = SessionOptions {
                permission_mode: carry_mode(&p, mode),
            };
            self.continue_with(session.id, p, None, options).await?;
            break;
        }
        Ok(())
    }
}

/// Codex cannot ask, so "Ask first" would leave it unable to change anything.
/// It is not chosen for such a session, rather than given more freedom.
pub(crate) fn can_work_in(p: &ProviderId, mode: Option<&str>) -> bool {
    *p != ProviderId::Codex || mode == Some("plan") || Preset::of_session(mode) != Preset::Ask
}

/// The permission mode for another provider: never freer than before.
fn carry_mode(to: &ProviderId, mode: Option<&str>) -> Option<String> {
    use ProviderId::{ClaudeCode, Gemini, Kimi};
    let mode = match mode? {
        "plan" if matches!(to, ClaudeCode | Gemini | Kimi) => "plan",
        "plan" => "read_only",
        m if Preset::parse(m).is_some() => m,
        // Another provider's own mode means nothing here.
        _ => "ask",
    };
    Some(mode.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn another_provider_never_gets_more_freedom() {
        use ProviderId::{Codex, Kimi, OpenAiCompat};
        let carry = |p: &ProviderId, m| carry_mode(p, Some(m)).unwrap();
        assert_eq!(carry(&Kimi, "plan"), "plan");
        assert_eq!(carry(&Codex, "plan"), "read_only");
        assert_eq!(carry(&OpenAiCompat("x".into()), "plan"), "read_only");
        assert_eq!(carry(&Kimi, "auto_edit"), "auto_edit");
        assert_eq!(carry(&Kimi, "bypassPermissions"), "ask");
        assert_eq!(carry_mode(&Kimi, None), None);

        assert!(!can_work_in(&Codex, None) && !can_work_in(&Codex, Some("ask")));
        assert!(can_work_in(&Codex, Some("auto_edit")) && can_work_in(&Codex, Some("plan")));
        assert!(can_work_in(&Kimi, None));
    }
}
