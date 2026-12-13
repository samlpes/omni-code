//! End-to-end ACP session (process driver + ACP client + session manager)
//! against a fake agent that replays the recorded Kimi session: it waits for
//! one client message per recorded `>>` line and prints the recorded `<<` lines.
#![cfg(unix)]

use omni_adapters::{AgentAdapter, acp::AcpAdapter};
use omni_core::{AgentEvent, Isolation, ProviderId, SessionStatus, TaskStatus};
use omni_orchestrator::{Envelope, SessionManager, StartRequest};
use omni_store::Store;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::broadcast;

fn fake_agent(dir: &Path) -> PathBuf {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/streams/acp/kimi_turns.jsonl")
        .canonicalize()
        .unwrap();
    let script = dir.join("kimi");
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh\n\
             while IFS= read -r line <&3; do\n\
               case \"$line\" in\n\
                 '>> '*) IFS= read -r _msg || exit 0 ;;\n\
                 '<< '*) printf '%s\\n' \"${{line#<< }}\" ;;\n\
               esac\n\
             done 3< '{fx}'\n\
             cat > /dev/null\n",
            fx = fixture.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    script
}

async fn next_matching(
    rx: &mut broadcast::Receiver<Envelope>,
    what: &str,
    pred: impl Fn(&AgentEvent) -> bool,
) -> AgentEvent {
    loop {
        let env = tokio::time::timeout(Duration::from_secs(10), rx.recv())
            .await
            .unwrap_or_else(|_| panic!("timed out waiting for {what}"))
            .unwrap();
        if pred(&env.event) {
            return env.event;
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn acp_session_with_approval_turns_and_cancel() {
    let dir = tempfile::tempdir().unwrap();
    let script = fake_agent(dir.path());
    let store = Arc::new(Store::open_in_memory().unwrap());
    let adapter: Arc<dyn AgentAdapter> = Arc::new(AcpAdapter::kimi().with_binary(&script));
    let mgr = SessionManager::new(store.clone(), vec![adapter]);

    let project = store.add_project("p", dir.path()).unwrap();
    let task = store
        .create_task(
            project.id,
            "Secret",
            "Read hello.txt and tell me the secret word in one short sentence. Then create out.txt containing exactly: ok",
            Some(ProviderId::Kimi),
            Isolation::InPlace,
        )
        .unwrap();
    let session = mgr
        .start(StartRequest {
            task_id: task.id,
            ..Default::default()
        })
        .await
        .unwrap();
    let mut rx = mgr.subscribe(session.id);

    // Turn 1 pauses on the write approval until we answer it.
    let AgentEvent::ApprovalRequest { request_id, .. } = next_matching(&mut rx, "approval", |e| {
        matches!(e, AgentEvent::ApprovalRequest { .. })
    })
    .await
    else {
        unreachable!()
    };
    mgr.approve(session.id, request_id, true).unwrap();
    let done = next_matching(&mut rx, "turn 1", |e| matches!(e, AgentEvent::Done { .. })).await;
    assert!(matches!(done, AgentEvent::Done { summary: Some(s) } if s.contains("pineapple")));
    assert_eq!(
        store.get_task(task.id).unwrap().status,
        TaskStatus::AwaitingReview
    );

    // Turn 2 in the same process.
    mgr.send(session.id, "Reply with just the word: done".into())
        .await
        .unwrap();
    let done = next_matching(&mut rx, "turn 2", |e| matches!(e, AgentEvent::Done { .. })).await;
    assert_eq!(
        done,
        AgentEvent::Done {
            summary: Some("done".into())
        }
    );

    // Turn 3 is cancelled mid-thought.
    mgr.send(session.id, "Write a 300 word essay about rivers.".into())
        .await
        .unwrap();
    next_matching(&mut rx, "thinking", |e| {
        matches!(e, AgentEvent::Thinking { delta: true, .. })
    })
    .await;
    mgr.interrupt(session.id).unwrap();
    let done = next_matching(&mut rx, "cancel", |e| matches!(e, AgentEvent::Done { .. })).await;
    assert_eq!(done, AgentEvent::Done { summary: None });

    mgr.stop(session.id).unwrap();
    next_matching(&mut rx, "exit", |e| matches!(e, AgentEvent::Exited { .. })).await;
    for _ in 0..100 {
        if !mgr.is_live(session.id) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(
        store.get_session(session.id).unwrap().status,
        SessionStatus::Finished
    );

    let kinds: Vec<&str> = store
        .list_events(session.id)
        .unwrap()
        .iter()
        .map(|(_, e)| e.kind())
        .collect();
    for k in [
        "user",
        "started",
        "tool_call",
        "tool_result",
        "approval_request",
        "approval_resolved",
        "text",
        "done",
        "exited",
    ] {
        assert!(kinds.contains(&k), "missing {k} in {kinds:?}");
    }
    assert_eq!(kinds.iter().filter(|k| **k == "user").count(), 3);
    assert_eq!(kinds.iter().filter(|k| **k == "done").count(), 3);
}
