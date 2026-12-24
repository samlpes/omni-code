//! Agents get the project's notes, and may add to them only while they run.
#![cfg(unix)]

use omni_adapters::{AdapterError, AgentAdapter, AgentInput, AgentSession, Detection, SessionSpec};
use omni_core::{AgentEvent, Isolation, NoteKind, ProviderId};
use omni_orchestrator::{SessionManager, StartRequest};
use omni_store::Store;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::mpsc;

/// Keeps what it was started with and the messages it got.
#[derive(Default)]
struct Recorder {
    specs: Mutex<Vec<SessionSpec>>,
    messages: Arc<Mutex<Vec<String>>>,
}

#[async_trait::async_trait]
impl AgentAdapter for Recorder {
    fn provider(&self) -> ProviderId {
        ProviderId::Kimi
    }

    async fn detect(&self) -> Detection {
        unimplemented!()
    }

    async fn start(&self, spec: SessionSpec) -> Result<AgentSession, AdapterError> {
        self.specs.lock().unwrap().push(spec);
        let (input, mut inputs) = mpsc::unbounded_channel();
        let (tx, events) = mpsc::channel(8);
        let messages = self.messages.clone();
        tokio::spawn(async move {
            while let Some(AgentInput::Message(m)) = inputs.recv().await {
                messages.lock().unwrap().push(m);
                let _ = tx.send(AgentEvent::Done { summary: None }).await;
            }
            let _ = tx.send(AgentEvent::Exited { code: Some(0) }).await;
        });
        Ok(AgentSession { input, events })
    }
}

#[tokio::test]
async fn notes_reach_the_agent_but_not_the_log() {
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open_in_memory().unwrap());
    let agent = Arc::new(Recorder::default());
    let mgr = SessionManager::new(store.clone(), vec![agent.clone()]);
    let project = store.add_project("p", dir.path()).unwrap().id;
    store
        .add_note(project, NoteKind::Fact, "Uses tabs", None)
        .unwrap();
    let task = store
        .create_task(project, "Title", "Do it", None, Isolation::InPlace)
        .unwrap();
    let session = mgr
        .start(StartRequest {
            task_id: task.id,
            provider: Some(ProviderId::Kimi),
            ..Default::default()
        })
        .await
        .unwrap();
    let got = |n: usize| agent.messages.lock().unwrap().get(n).cloned();
    let wait = async |n: usize| {
        for _ in 0..200 {
            if let Some(m) = got(n) {
                return m;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("message {n} did not arrive");
    };
    let first = wait(0).await;
    assert!(first.contains("- fact by the user: Uses tabs"), "{first}");
    assert!(first.contains("memory_save") && first.ends_with("\nDo it"));
    let logged = &store.list_events(session.id).unwrap()[0].1;
    assert!(matches!(logged, AgentEvent::User { text } if text == "Do it"));

    // A running agent already has the notes; a restarted one gets them anew.
    mgr.send(session.id, "More".into()).await.unwrap();
    assert_eq!(wait(1).await, "More");
    let tools = agent.specs.lock().unwrap()[0].tools.clone().unwrap();
    let status = async || {
        let msg = serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "ping"});
        let post = reqwest::Client::new().post(&tools.url).json(&msg);
        let reply = post.bearer_auth(&tools.token).send().await.unwrap();
        reply.status().as_u16()
    };
    assert_eq!(status().await, 200);
    assert!(
        mgr.stop_and_wait(&[session.id], Duration::from_secs(5))
            .await
    );
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(status().await, 401);
    mgr.send(session.id, "/compact".into()).await.unwrap();
    assert_eq!(wait(2).await, "/compact");
}
