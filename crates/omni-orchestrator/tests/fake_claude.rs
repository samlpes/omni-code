//! End-to-end session lifecycle against a fake `claude` that replays a
//! recorded stream-json fixture for every user message it receives.
#![cfg(unix)]

use omni_adapters::{AgentAdapter, claude::ClaudeAdapter};
use omni_core::{AgentEvent, Isolation, ProviderId, SessionOptions, SessionStatus, TaskStatus};
use omni_orchestrator::{SessionManager, StartRequest};
use omni_store::Store;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

fn fake_claude(dir: &Path) -> std::path::PathBuf {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/streams/claude/read_file.jsonl")
        .canonicalize()
        .unwrap();
    let args_log = dir.join("args.log");
    let cwd_log = dir.join("cwd.log");
    let script = dir.join("claude");
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh\n\
             [ \"$1\" = --version ] && exit 0\n\
             echo \"$@\" >> '{log}'\n\
             echo \"$PWD\" >> '{cwd}'\n\
             while IFS= read -r line; do\n\
               case \"$line\" in *'\"type\":\"user\"'*) cat '{fx}' ;; esac\n\
             done\n",
            log = args_log.display(),
            cwd = cwd_log.display(),
            fx = fixture.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    script
}

fn git(repo: &Path, args: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .output()
        .unwrap();
    assert!(output.status.success(), "git {args:?} failed");
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn init_repo(repo: &Path) {
    git(repo, &["init", "--quiet"]);
    git(repo, &["config", "user.name", "Omni Test"]);
    git(repo, &["config", "user.email", "omni@example.invalid"]);
    std::fs::write(repo.join("tracked.txt"), "from HEAD\n").unwrap();
    git(repo, &["add", "tracked.txt"]);
    git(repo, &["commit", "--quiet", "-m", "initial"]);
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
async fn start_stream_persist_stop_resume() {
    let dir = tempfile::tempdir().unwrap();
    let script = fake_claude(dir.path());
    let store = Arc::new(Store::open_in_memory().unwrap());
    let adapter: Arc<dyn AgentAdapter> = Arc::new(ClaudeAdapter::with_binary(&script));
    let mgr = SessionManager::new(store.clone(), vec![adapter]);

    let detections = mgr.detect_all().await;
    assert_eq!(detections.len(), 1);

    let project = store.add_project("p", dir.path()).unwrap();
    let task = store
        .create_task(
            project.id,
            "Read note",
            "what is the number?",
            None,
            Isolation::InPlace,
        )
        .unwrap();

    let session = mgr
        .start(StartRequest {
            task_id: task.id,
            provider: None,
            model: Some("haiku".into()),
            options: SessionOptions {
                permission_mode: Some("auto_edit".into()),
            },
        })
        .await
        .unwrap();
    assert_eq!(session.provider, ProviderId::ClaudeCode);
    let mut live = mgr.subscribe(session.id);

    let done_count = |s: &Store| {
        s.list_events(session.id)
            .unwrap()
            .iter()
            .filter(|(_, e)| matches!(e, AgentEvent::Done { .. }))
            .count()
    };
    wait_until("first turn", || done_count(&store) == 1).await;
    assert_eq!(
        store.get_task(task.id).unwrap().status,
        TaskStatus::AwaitingReview
    );
    assert_eq!(
        store.get_session(session.id).unwrap().status,
        SessionStatus::Active
    );

    let history = store.list_events(session.id).unwrap();
    let kinds: Vec<_> = history.iter().map(|(_, e)| e.kind()).collect();
    assert_eq!(
        kinds,
        [
            "user",
            "started",
            "tool_call",
            "tool_result",
            "text",
            "usage",
            "done"
        ]
    );
    assert!(matches!(&history[0].1, AgentEvent::User { text } if text == "what is the number?"));
    assert!(
        history
            .iter()
            .enumerate()
            .all(|(i, (seq, _))| *seq == i as u64)
    );

    // second turn on the same process
    mgr.send(session.id, "again".into()).await.unwrap();
    wait_until("second turn", || done_count(&store) == 2).await;

    // live stream carried deltas (no seq) and persisted events (with seq)
    let mut saw_delta = false;
    let mut saw_seq = false;
    while let Ok(env) = live.try_recv() {
        saw_delta |= env.seq.is_none() && env.event.is_delta();
        saw_seq |= env.seq.is_some();
    }
    assert!(saw_delta && saw_seq);

    // stop -> process exits, session finished, conversation resumable
    mgr.stop(session.id).unwrap();
    wait_until("exit", || !mgr.is_live(session.id)).await;
    assert_eq!(
        store.get_session(session.id).unwrap().status,
        SessionStatus::Finished
    );
    assert!(mgr.interrupt(session.id).is_err());

    mgr.send(session.id, "resume please".into()).await.unwrap();
    wait_until("resumed turn", || done_count(&store) == 3).await;
    assert!(mgr.is_live(session.id));
    let args = std::fs::read_to_string(dir.path().join("args.log")).unwrap();
    let runs: Vec<_> = args.lines().collect();
    assert_eq!(runs.len(), 2, "one process per launch: {args}");
    assert!(runs[0].contains("--model haiku --mcp-config {\"mcpServers\":{\"omni-code\":"));
    assert!(runs[0].contains("}}} --permission-prompt-tool stdio"));
    assert!(!runs[0].contains("--resume"));
    assert!(runs[1].ends_with("--resume 81e4cbd0-ffe5-4a98-a79d-507574bce376"));

    mgr.stop_all();
    wait_until("final exit", || !mgr.is_live(session.id)).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn worktree_session_runs_in_task_checkout() {
    let dir = tempfile::tempdir().unwrap();
    let script = fake_claude(dir.path());
    init_repo(dir.path());
    let store = Arc::new(Store::open_in_memory().unwrap());
    let adapter: Arc<dyn AgentAdapter> = Arc::new(ClaudeAdapter::with_binary(&script));
    let mgr = SessionManager::new(store.clone(), vec![adapter]);
    let project = store.add_project("p", dir.path()).unwrap();
    let task = store
        .create_task(
            project.id,
            "isolated",
            "work here",
            None,
            Isolation::Worktree,
        )
        .unwrap();

    let session = mgr
        .start(StartRequest {
            task_id: task.id,
            ..Default::default()
        })
        .await
        .unwrap();
    let expected = dir
        .path()
        .join(".omni")
        .join("worktrees")
        .join(task.id.to_string())
        .canonicalize()
        .unwrap();
    assert_eq!(session.cwd, expected);
    assert_eq!(store.get_session(session.id).unwrap().cwd, expected);
    assert_eq!(
        store.get_task(task.id).unwrap().base_commit,
        Some(git(dir.path(), &["rev-parse", "HEAD"]).trim().to_owned())
    );
    assert_eq!(
        std::fs::read_to_string(expected.join("tracked.txt")).unwrap(),
        "from HEAD\n"
    );
    assert_eq!(
        git(&expected, &["symbolic-ref", "--short", "HEAD"]).trim(),
        format!("omni/{}", task.id)
    );
    wait_until("worktree turn", || {
        store
            .list_events(session.id)
            .unwrap()
            .iter()
            .any(|(_, e)| matches!(e, AgentEvent::Done { .. }))
    })
    .await;
    assert_eq!(
        std::fs::read_to_string(dir.path().join("cwd.log"))
            .unwrap()
            .trim(),
        expected.to_string_lossy()
    );

    mgr.stop_all();
    wait_until("worktree exit", || !mgr.is_live(session.id)).await;

    // Once the worktree is gone, neither the session nor the task may restart.
    mgr.workspace().discard(dir.path(), task.id).await.unwrap();
    let error = mgr.send(session.id, "more".into()).await.unwrap_err();
    assert!(error.to_string().contains("closed"), "{error}");
    let again = StartRequest {
        task_id: task.id,
        ..Default::default()
    };
    assert!(mgr.start(again).await.is_err());
    assert!(!expected.exists());
}

#[tokio::test]
async fn missing_binary_marks_session_errored() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open_in_memory().unwrap());
    let adapter: Arc<dyn AgentAdapter> = Arc::new(ClaudeAdapter::with_binary(
        dir.path().join("no-such-claude"),
    ));
    let mgr = SessionManager::new(store.clone(), vec![adapter]);
    let d = mgr.detect_all().await;
    assert!(!d[0].installed && d[0].error.is_some());

    let project = store.add_project("p", dir.path()).unwrap();
    let task = store
        .create_task(project.id, "t", "hi", None, Isolation::InPlace)
        .unwrap();
    let err = mgr
        .start(StartRequest {
            task_id: task.id,
            ..Default::default()
        })
        .await
        .unwrap_err();
    assert!(err.to_string().contains("Is it installed"), "{err}");
    let sessions = store.list_sessions(task.id).unwrap();
    assert_eq!(sessions[0].status, SessionStatus::Errored);
    let events = store.list_events(sessions[0].id).unwrap();
    assert!(matches!(events[0].1, AgentEvent::Error { .. }));
}

#[tokio::test(flavor = "multi_thread")]
async fn quick_messages_to_a_stopped_session_start_one_agent() {
    let dir = tempfile::tempdir().unwrap();
    let script = fake_claude(dir.path());
    let store = Arc::new(Store::open_in_memory().unwrap());
    let adapter: Arc<dyn AgentAdapter> = Arc::new(ClaudeAdapter::with_binary(&script));
    let mgr = SessionManager::new(store.clone(), vec![adapter]);
    let project = store.add_project("p", dir.path()).unwrap();
    let task = store
        .create_task(project.id, "t", "hi", None, Isolation::InPlace)
        .unwrap();
    let req = StartRequest {
        task_id: task.id,
        ..Default::default()
    };
    let session = mgr.start(req).await.unwrap();
    assert!(
        mgr.stop_and_wait(&[session.id], Duration::from_secs(10))
            .await
    );

    let sends: Vec<_> = (0..4)
        .map(|i| {
            let mgr = mgr.clone();
            tokio::spawn(async move { mgr.send(session.id, format!("m{i}")).await })
        })
        .collect();
    for s in sends {
        s.await.unwrap().unwrap();
    }
    wait_until("all turns", || {
        let events = store.list_events(session.id).unwrap();
        events
            .iter()
            .filter(|(_, e)| matches!(e, AgentEvent::Done { .. }))
            .count()
            >= 4
    })
    .await;
    let args = std::fs::read_to_string(dir.path().join("args.log")).unwrap();
    // At most the first launch (it may have been stopped before logging) and one more.
    assert!(args.lines().count() <= 2, "{args}");

    mgr.remove_project(project.id).await.unwrap();
    assert!(!mgr.is_live(session.id));
    assert!(store.get_session(session.id).is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_task_stays_running_until_all_its_sessions_are_done() {
    let dir = tempfile::tempdir().unwrap();
    let script = fake_claude(dir.path());
    let silent = dir.path().join("silent");
    std::fs::write(&silent, "#!/bin/sh\ncat > /dev/null\n").unwrap();
    std::fs::set_permissions(&silent, std::fs::Permissions::from_mode(0o755)).unwrap();
    let store = Arc::new(Store::open_in_memory().unwrap());
    let mgr = SessionManager::new(
        store.clone(),
        vec![
            Arc::new(ClaudeAdapter::with_binary(&script)) as Arc<dyn AgentAdapter>,
            Arc::new(omni_adapters::acp::AcpAdapter::kimi().with_binary(&silent)),
        ],
    );
    let project = store.add_project("p", dir.path()).unwrap();
    let task = store
        .create_task(project.id, "t", "hi", None, Isolation::InPlace)
        .unwrap();
    let start = |provider| {
        mgr.start(StartRequest {
            task_id: task.id,
            provider: Some(provider),
            ..Default::default()
        })
    };
    let busy = start(ProviderId::Kimi).await.unwrap();
    let quick = start(ProviderId::ClaudeCode).await.unwrap();
    wait_until("the quick session's turn", || {
        let events = store.list_events(quick.id).unwrap();
        events
            .iter()
            .any(|(_, e)| matches!(e, AgentEvent::Done { .. }))
    })
    .await;
    let status = || store.get_task(task.id).unwrap().status;
    assert_eq!(status(), TaskStatus::Running);
    let wait = Duration::from_secs(10);
    assert!(mgr.stop_and_wait(&[quick.id], wait).await);
    assert_eq!(status(), TaskStatus::Running);
    assert!(mgr.stop_and_wait(&[busy.id], wait).await);
    wait_until("the task to settle", || {
        status() == TaskStatus::AwaitingReview
    })
    .await;
}

/// A `claude` that asks to run one command per message and waits for the answer.
fn asking_claude(dir: &Path) -> std::path::PathBuf {
    let script = dir.join("asking");
    std::fs::write(
        &script,
        r#"#!/bin/sh
[ "$1" = --version ] && exit 0
n=0
while IFS= read -r line; do
  case "$line" in
    *'"type":"user"'*)
      n=$((n+1))
      case "$line" in *PUSH*) c='git push' ;; *) c='cargo test' ;; esac
      echo '{"type":"control_request","request_id":"r'$n'","request":{"subtype":"can_use_tool","tool_name":"Bash","input":{"command":"'$c'"}}}' ;;
    *control_response*)
      case "$line" in *'"allow"'*) a=allowed ;; *) a=denied ;; esac
      echo '{"type":"result","result":"'$a'"}' ;;
  esac
done
"#,
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    script
}

#[tokio::test(flavor = "multi_thread")]
async fn the_policy_answers_and_the_inbox_gets_the_rest() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open_in_memory().unwrap());
    let adapter: Arc<dyn AgentAdapter> =
        Arc::new(ClaudeAdapter::with_binary(asking_claude(dir.path())));
    let mgr = SessionManager::new(store.clone(), vec![adapter]);
    let project = store.add_project("p", dir.path()).unwrap();
    let task = store
        .create_task(project.id, "t", "go", None, Isolation::InPlace)
        .unwrap();
    let inbox = mgr.watch_approvals();
    let start = StartRequest {
        task_id: task.id,
        ..Default::default()
    };
    let session = mgr.start(start).await.unwrap();
    let answers = || -> Vec<String> {
        let events = store.list_events(session.id).unwrap();
        events
            .into_iter()
            .filter_map(|(_, e)| match e {
                AgentEvent::Done { summary } => summary,
                _ => None,
            })
            .collect()
    };

    // "Ask first": the request waits in the inbox until the user answers.
    wait_until("the request", || inbox.borrow().len() == 1).await;
    let pending = inbox.borrow()[0].clone();
    assert_eq!(pending.summary, "Run: cargo test");
    assert_eq!((pending.task_id, pending.project_id), (task.id, project.id));
    mgr.approve(session.id, pending.request_id, true).unwrap();
    wait_until("turn 1", || answers() == ["allowed"]).await;
    assert!(inbox.borrow().is_empty());

    // A policy change applies to the running session, without asking.
    let policy = omni_policy::ProjectPolicy {
        allowed_commands: vec!["cargo test".into()],
        overrides: [(
            omni_core::ApprovalKind::GitPush,
            omni_policy::Decision::Deny,
        )]
        .into(),
        ..Default::default()
    };
    store.save_project_policy(project.id, &policy).unwrap();
    mgr.send(session.id, "again".into()).await.unwrap();
    wait_until("turn 2", || answers() == ["allowed", "allowed"]).await;
    mgr.send(session.id, "PUSH".into()).await.unwrap();
    wait_until("turn 3", || answers().len() == 3).await;
    assert_eq!(answers()[2], "denied");
    assert!(inbox.borrow().is_empty());
    let decided: Vec<_> = store
        .list_events(session.id)
        .unwrap()
        .into_iter()
        .filter_map(|(_, e)| match e {
            AgentEvent::ApprovalRequest { decided, kind, .. } => Some((kind, decided)),
            _ => None,
        })
        .collect();
    use omni_core::ApprovalKind::{GitPush, Shell};
    assert_eq!(
        decided,
        [(Shell, None), (Shell, Some(true)), (GitPush, Some(false))]
    );

    // Requests of an ended session leave the inbox.
    store
        .save_project_policy(project.id, &Default::default())
        .unwrap();
    mgr.send(session.id, "more".into()).await.unwrap();
    wait_until("the last request", || inbox.borrow().len() == 1).await;
    assert!(
        mgr.stop_and_wait(&[session.id], Duration::from_secs(10))
            .await
    );
    assert!(inbox.borrow().is_empty());
}
