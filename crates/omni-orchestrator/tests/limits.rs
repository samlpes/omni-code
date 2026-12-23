//! What happens when a provider reaches its limit, with fake CLIs.
#![cfg(unix)]

use omni_adapters::{AgentAdapter, claude::ClaudeAdapter, codex::CodexAdapter};
use omni_core::{Isolation, ProviderId, Session, SessionOptions, Task, TaskStatus};
use omni_orchestrator::{SessionManager, StartRequest};
use omni_store::Store;
use omni_usage::{OnLimit, Routing, Rule};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

/// A `claude` whose five-hour window is used up, unless `ok` exists.
const CLAUDE: &str = r#"#!/bin/sh
[ "$1" = --version ] && exit 0
while IFS= read -r line; do
  case "$line" in *'"type":"user"'*)
    if [ -e "$(dirname "$0")/ok" ]; then
      echo '{"type":"rate_limit_event","rate_limit_info":{"status":"allowed","unifiedWindows":{"five_hour":{"utilization":0.25,"resetsAt":4102444800}}}}'
      echo '{"type":"result","result":"fine","usage":{"input_tokens":5,"output_tokens":7},"total_cost_usd":0.5}'
    else
      echo '{"type":"rate_limit_event","rate_limit_info":{"status":"rejected","rateLimitType":"five_hour","resetsAt":4102444800}}'
      echo '{"type":"result","is_error":true,"result":"limit reached"}'
    fi ;;
  esac
done
"#;

/// A `codex` that is signed in if `signed-in` exists, and keeps its prompts.
const CODEX: &str = r#"#!/bin/sh
dir="$(dirname "$0")"
[ "$1" = --version ] && exit 0
[ "$1" = login ] && { [ -e "$dir/signed-in" ]; exit; }
echo "$@" >> "$dir/codex-args"
cat >> "$dir/codex-prompt"
echo '{"type":"thread.started","thread_id":"t1"}'
echo '{"type":"turn.completed","usage":{"input_tokens":1,"cached_input_tokens":0,"output_tokens":2}}'
"#;

struct Setup {
    dir: tempfile::TempDir,
    store: Arc<Store>,
    mgr: SessionManager,
    task: Task,
}

fn script(dir: &Path, name: &str, text: &str) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, text).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

fn setup(routing: Routing) -> Setup {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("signed-in"), "").unwrap();
    let store = Arc::new(Store::open_in_memory().unwrap());
    let claude = ClaudeAdapter::with_binary(script(dir.path(), "claude", CLAUDE));
    let codex = CodexAdapter::with_binary(script(dir.path(), "codex", CODEX));
    let adapters: Vec<Arc<dyn AgentAdapter>> = vec![Arc::new(claude), Arc::new(codex)];
    let mgr = SessionManager::new(store.clone(), adapters);
    let project = store.add_project("p", dir.path()).unwrap();
    store.save_routing(project.id, &routing).unwrap();
    let task = store
        .create_task(project.id, "Title", "Do it", None, Isolation::InPlace)
        .unwrap();
    Setup {
        dir,
        store,
        mgr,
        task,
    }
}

impl Setup {
    async fn start(&self, mode: &str) -> Session {
        let req = StartRequest {
            task_id: self.task.id,
            options: SessionOptions {
                permission_mode: Some(mode.into()),
            },
            ..Default::default()
        };
        self.mgr.start(req).await.unwrap()
    }

    fn sessions(&self) -> Vec<Session> {
        self.store.list_sessions(self.task.id).unwrap()
    }

    fn count(&self, s: &Session, kind: &str) -> usize {
        let events = self.store.list_events(s.id).unwrap();
        events.iter().filter(|(_, e)| e.kind() == kind).count()
    }

    fn limited(&self, p: ProviderId) -> bool {
        let state = self.store.provider_state(&p, omni_core::now()).unwrap();
        state.limit.is_some()
    }
}

async fn wait_until(what: &str, mut cond: impl FnMut() -> bool) {
    for _ in 0..200 {
        if cond() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("timed out waiting for {what}");
}

#[tokio::test(flavor = "multi_thread")]
async fn asking_waits_for_the_user_and_the_limit_ends_with_a_good_turn() {
    let s = setup(Routing::default());
    let first = s.start("ask").await;
    assert_eq!(first.provider, ProviderId::ClaudeCode);
    wait_until("the limit", || s.count(&first, "done") == 1).await;
    assert!(s.limited(ProviderId::ClaudeCode));
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(s.sessions().len(), 1, "nobody asked for a switch");
    assert_eq!(
        s.mgr.alternatives(first.id).await.unwrap(),
        [ProviderId::Codex]
    );

    // It works again earlier than announced.
    std::fs::write(s.dir.path().join("ok"), "").unwrap();
    s.mgr.send(first.id, "again".into()).await.unwrap();
    wait_until("the good turn", || s.count(&first, "done") == 2).await;
    wait_until("the limit's end", || !s.limited(ProviderId::ClaudeCode)).await;
    assert_eq!(s.count(&first, "quota"), 0, "kept out of the chat log");
    let report = s.store.usage_report(omni_core::now()).unwrap();
    assert_eq!(report[0].state.windows[0].used, 0.25);
    assert_eq!(
        (report[0].day.output_tokens, report[0].day.cost_usd),
        (7, 0.5)
    );

    // The user hands over by choice; only once from the same point.
    let options = SessionOptions {
        permission_mode: Some("read_only".into()),
    };
    let take_over = || {
        s.mgr
            .continue_with(first.id, ProviderId::Codex, None, options.clone())
    };
    let next = take_over().await.unwrap();
    assert!(!s.mgr.is_live(first.id));
    assert_eq!((next.task_id, &next.cwd), (first.task_id, &first.cwd));
    assert_eq!(s.count(&first, "switched_to"), 1);
    assert!(take_over().await.is_err());
    wait_until("the new turn", || s.count(&next, "done") == 1).await;
    let prompt = std::fs::read_to_string(s.dir.path().join("codex-prompt")).unwrap();
    assert!(
        prompt.contains("Do it") && prompt.contains("User: again"),
        "{prompt}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn switching_continues_with_the_next_provider() {
    let s = setup(Routing {
        on_limit: OnLimit::Switch,
        ..Default::default()
    });
    let first = s.start("auto_edit").await;
    wait_until("the switch", || s.count(&first, "switched_to") == 1).await;
    let next = s.sessions().pop().unwrap();
    assert_eq!(next.provider, ProviderId::Codex);
    wait_until("the new turn", || s.count(&next, "done") == 1).await;
    let args = std::fs::read_to_string(s.dir.path().join("codex-args")).unwrap();
    assert!(args.contains("--sandbox workspace-write"), "{args}");
    wait_until("the task to settle", || {
        s.store.get_task(s.task.id).unwrap().status == TaskStatus::AwaitingReview
    })
    .await;

    // New tasks skip the provider that is out of quota.
    let another = s.start("auto_edit").await;
    assert_eq!(another.provider, ProviderId::Codex);
}

#[tokio::test(flavor = "multi_thread")]
async fn switching_never_loosens_permissions_or_picks_the_signed_out() {
    let routing = || Routing {
        on_limit: OnLimit::Switch,
        ..Default::default()
    };
    // Codex cannot ask, so an "Ask first" session stays where it is.
    let s = setup(routing());
    let first = s.start("ask").await;
    wait_until("the limit", || s.count(&first, "done") == 1).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(s.sessions().len(), 1);

    let s = setup(routing());
    std::fs::remove_file(s.dir.path().join("signed-in")).unwrap();
    let first = s.start("auto_edit").await;
    wait_until("the limit", || s.count(&first, "done") == 1).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(s.sessions().len(), 1);
    assert!(s.mgr.alternatives(first.id).await.unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn rules_choose_before_the_order() {
    let s = setup(Routing {
        rules: vec![Rule {
            words: vec!["do it".into()],
            provider: ProviderId::Codex,
        }],
        ..Default::default()
    });
    assert_eq!(s.start("ask").await.provider, ProviderId::Codex);
}
