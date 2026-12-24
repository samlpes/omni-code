//! Races and lead agents, with scripted agents in real Git worktrees.

use omni_adapters::{AdapterError, AgentAdapter, AgentInput, AgentSession, Detection, SessionSpec};
use omni_core::{
    AgentEvent, Isolation, ProviderId, SessionOptions, Task, TaskId, TaskKind, TaskStatus,
};
use omni_orchestrator::{RaceRequest, SessionManager, StartRequest};
use omni_store::{NewTask, Store};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::mpsc;

/// Obeys messages whose last line is `write <file> <text>`, `limit` or `wait`;
/// says "ok" to the rest. Keeps every message.
struct Scripted {
    provider: ProviderId,
    messages: Arc<Mutex<Vec<String>>>,
}

#[async_trait::async_trait]
impl AgentAdapter for Scripted {
    fn provider(&self) -> ProviderId {
        self.provider.clone()
    }

    async fn detect(&self) -> Detection {
        Detection {
            provider: self.provider(),
            installed: true,
            signed_in: None,
            version: None,
            target: String::new(),
            error: None,
        }
    }

    async fn start(&self, spec: SessionSpec) -> Result<AgentSession, AdapterError> {
        let (input, mut inputs) = mpsc::unbounded_channel();
        let (tx, events) = mpsc::channel(8);
        let messages = self.messages.clone();
        tokio::spawn(async move {
            while let Some(AgentInput::Message(m)) = inputs.recv().await {
                messages.lock().unwrap().push(m.clone());
                let words: Vec<&str> = m.lines().last().unwrap().splitn(3, ' ').collect();
                match words[..] {
                    ["write", file, text] => std::fs::write(spec.cwd.join(file), text).unwrap(),
                    ["limit"] => {
                        let limit = AgentEvent::RateLimit {
                            message: "limit".into(),
                            resets_at: None,
                        };
                        let _ = tx.send(limit).await;
                    }
                    ["wait"] => continue,
                    _ => {}
                }
                let summary = Some("ok".to_string());
                let _ = tx.send(AgentEvent::Done { summary }).await;
            }
            let _ = tx.send(AgentEvent::Exited { code: Some(0) }).await;
        });
        Ok(AgentSession { input, events })
    }
}

fn git(repo: &Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

struct Setup {
    dir: tempfile::TempDir,
    store: Arc<Store>,
    mgr: SessionManager,
    messages: Arc<Mutex<Vec<String>>>,
    project: omni_core::ProjectId,
}

fn options(mode: &str) -> SessionOptions {
    SessionOptions {
        permission_mode: Some(mode.into()),
    }
}

fn setup() -> Setup {
    let dir = tempfile::tempdir().unwrap();
    git(dir.path(), &["init", "--quiet", "-b", "main"]);
    git(dir.path(), &["config", "user.name", "Omni Test"]);
    git(
        dir.path(),
        &["config", "user.email", "omni@example.invalid"],
    );
    git(dir.path(), &["config", "core.autocrlf", "false"]);
    std::fs::write(dir.path().join("base.txt"), "base").unwrap();
    git(dir.path(), &["add", "."]);
    git(dir.path(), &["commit", "--quiet", "-m", "base"]);
    let messages = Arc::new(Mutex::new(Vec::new()));
    let agent = |provider| -> Arc<dyn AgentAdapter> {
        Arc::new(Scripted {
            provider,
            messages: messages.clone(),
        })
    };
    let store = Arc::new(Store::open_in_memory().unwrap());
    let agents = vec![agent(ProviderId::ClaudeCode), agent(ProviderId::Kimi)];
    let mgr = SessionManager::new(store.clone(), agents);
    let project = store.add_project("p", dir.path()).unwrap().id;
    Setup {
        dir,
        store,
        mgr,
        messages,
        project,
    }
}

impl Setup {
    fn status(&self, id: TaskId) -> TaskStatus {
        self.store.get_task(id).unwrap().status
    }

    /// A lead whose first turn is over.
    async fn lead(&self) -> Task {
        let lead = self
            .store
            .add_task(NewTask {
                project_id: self.project,
                parent_id: None,
                kind: TaskKind::Lead,
                title: "Lead",
                prompt: "write lead.txt plan",
                provider: Some(ProviderId::ClaudeCode),
                isolation: Isolation::Worktree,
            })
            .unwrap();
        let request = StartRequest {
            task_id: lead.id,
            options: options("ask"),
            ..Default::default()
        };
        self.mgr.start(request).await.unwrap();
        self.wait("lead", || {
            self.status(lead.id) == TaskStatus::AwaitingReview
        })
        .await;
        self.store.get_task(lead.id).unwrap()
    }

    fn propose(&self, lead: &Task, title: &str, prompt: &str) -> TaskId {
        let new = NewTask {
            project_id: self.project,
            parent_id: Some(lead.id),
            kind: TaskKind::Single,
            title,
            prompt,
            provider: None,
            isolation: Isolation::Worktree,
        };
        self.store.add_task(new).unwrap().id
    }

    fn results(&self) -> Vec<String> {
        let all = self.messages.lock().unwrap();
        let results = all
            .iter()
            .filter(|m| m.contains("Your subtasks have ended"));
        results.cloned().collect()
    }

    async fn wait(&self, what: &str, mut cond: impl FnMut() -> bool) {
        for _ in 0..600 {
            if cond() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("timed out waiting for {what}: {:?}", self.messages);
    }

    fn lead_dir(&self, lead: &Task) -> std::path::PathBuf {
        let worktrees = self.dir.path().join(".omni").join("worktrees");
        worktrees.join(lead.id.to_string())
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn attempts_run_apart_and_can_be_compared() {
    let s = setup();
    let race = |providers: Vec<ProviderId>, mode: &str| RaceRequest {
        project_id: s.project,
        title: "Greeting".into(),
        prompt: "write hi.txt hello".into(),
        providers,
        options: options(mode),
    };
    let two = || vec![ProviderId::ClaudeCode, ProviderId::Kimi];
    assert!(
        s.mgr
            .start_race(race(vec![ProviderId::Kimi], "ask"))
            .await
            .is_err()
    );
    let codex = vec![ProviderId::Kimi, ProviderId::Codex];
    assert!(s.mgr.start_race(race(codex, "ask")).await.is_err());
    assert!(s.store.list_tasks(s.project).unwrap().is_empty());

    let race = s.mgr.start_race(race(two(), "ask")).await.unwrap();
    s.wait("race", || s.status(race.id) == TaskStatus::AwaitingReview)
        .await;
    let reports = s.mgr.subtask_reports(race.id).await.unwrap();
    assert_eq!(reports.len(), 2);
    for r in &reports {
        assert!(r.finished);
        assert_eq!((&r.files[..], r.added), (&["hi.txt".to_string()][..], 1));
    }
    assert!(!s.dir.path().join("hi.txt").exists());

    s.mgr.judge(race.id, ProviderId::Kimi).await.unwrap();
    let asked = || s.messages.lock().unwrap().last().cloned().unwrap();
    s.wait("judge", || asked().contains("## Attempt 2")).await;
    assert!(asked().contains("+hello"));
    assert!(!asked().contains("Claude"), "the judge does not know who");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_race_that_cannot_start_leaves_nothing_behind() {
    let s = setup();
    let plain = tempfile::tempdir().unwrap();
    let project = s.store.add_project("plain", plain.path()).unwrap().id;
    let race = RaceRequest {
        project_id: project,
        title: "x".into(),
        prompt: String::new(),
        providers: vec![ProviderId::ClaudeCode, ProviderId::Kimi],
        options: options("ask"),
    };
    assert!(s.mgr.start_race(race).await.is_err());
    assert!(s.store.list_tasks(project).unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn subtasks_are_combined_in_the_leads_folder() {
    let s = setup();
    let lead = s.lead().await;
    let first = s.messages.lock().unwrap()[0].clone();
    assert!(first.contains("[You lead this task."), "{first}");
    let a = s.propose(&lead, "A", "write a.txt from A");
    let b = s.propose(&lead, "B", "write b.txt from B");
    s.mgr
        .start_subtasks(
            lead.id,
            vec![(a, Some(ProviderId::Kimi)), (b, None)],
            options("ask"),
        )
        .await
        .unwrap();
    s.wait("results", || !s.results().is_empty()).await;
    s.wait("lead", || s.status(lead.id) == TaskStatus::AwaitingReview)
        .await;

    assert_eq!([s.status(a), s.status(b)], [TaskStatus::Done; 2]);
    let results = s.results();
    assert_eq!(results.len(), 1, "told once: {results:?}");
    assert!(results[0].contains("## A (Kimi)\nIts changes are now in your folder."));
    let dir = s.lead_dir(&lead);
    let read = |f: &str| std::fs::read_to_string(dir.join(f)).unwrap();
    assert_eq!([read("a.txt"), read("b.txt")], ["from A", "from B"]);
    assert!(!s.dir.path().join("a.txt").exists(), "main is untouched");
    assert_eq!(git(s.dir.path(), &["status", "--porcelain"]), "");
    let branches = git(s.dir.path(), &["branch", "--list", "omni/*"]);
    assert_eq!(branches.lines().count(), 1, "{branches}");

    // Started subtasks cannot be started again.
    let again = s
        .mgr
        .start_subtasks(lead.id, vec![(a, None)], options("ask"));
    assert!(again.await.is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn conflicts_are_left_to_the_lead_once() {
    let s = setup();
    let lead = s.lead().await;
    let a = s.propose(&lead, "A", "write same.txt from A");
    let b = s.propose(&lead, "B", "write same.txt from B");
    s.mgr
        .start_subtasks(lead.id, vec![(a, None), (b, None)], options("ask"))
        .await
        .unwrap();
    s.wait("results", || !s.results().is_empty()).await;
    tokio::time::sleep(Duration::from_millis(400)).await;
    let results = s.results();
    assert_eq!(results.len(), 1, "no endless loop: {results:?}");
    let branch = format!("git merge omni/{b}");
    assert!(results[0].contains(&branch) && results[0].contains("same.txt"));
    assert_eq!(s.status(b), TaskStatus::AwaitingReview);

    // The unfinished copy keeps the lead from being cleaned up, but not from
    // being discarded.
    let lead_now = s.store.get_task(lead.id).unwrap();
    let sessions = s.mgr.live_sessions();
    assert!(s.mgr.stop_and_wait(&sessions, Duration::from_secs(5)).await);
    assert!(s.mgr.clean_up(&lead_now, "omni/none").await.is_err());
    s.mgr.discard(&lead_now).await.unwrap();
    assert_eq!(s.status(b), TaskStatus::Cancelled);
    assert_eq!(git(s.dir.path(), &["branch", "--list", "omni/*"]), "");
    assert_eq!(git(s.dir.path(), &["worktree", "list"]).lines().count(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_conflict_solved_by_the_lead_can_be_cleaned_up() {
    let s = setup();
    let lead = s.lead().await;
    let a = s.propose(&lead, "A", "write same.txt from A");
    let b = s.propose(&lead, "B", "write same.txt from B");
    s.mgr
        .start_subtasks(lead.id, vec![(a, None), (b, None)], options("ask"))
        .await
        .unwrap();
    s.wait("results", || !s.results().is_empty()).await;
    let sessions = s.mgr.live_sessions();
    assert!(s.mgr.stop_and_wait(&sessions, Duration::from_secs(5)).await);
    let lead = s.store.get_task(lead.id).unwrap();
    let (base, target) = (lead.base_commit.clone(), lead.target_branch.clone());
    let (base, target) = (base.unwrap(), target.unwrap());
    let merge_lead = || {
        s.mgr
            .workspace()
            .merge(s.dir.path(), lead.id, &base, &target)
    };

    // Merged without B's work: that must not be lost.
    merge_lead().await.unwrap();
    assert!(s.mgr.clean_up(&lead, &target).await.is_err());
    assert!(s.lead_dir(&lead).exists());

    let branch = format!("omni/{b}");
    git(
        &s.lead_dir(&lead),
        &["merge", "--quiet", "-X", "ours", &branch],
    );
    merge_lead().await.unwrap();
    s.mgr.clean_up(&lead, &target).await.unwrap();
    assert_eq!(s.status(b), TaskStatus::Done);
    assert!(!s.lead_dir(&lead).exists());
    assert_eq!(git(s.dir.path(), &["branch", "--list", "omni/*"]), "");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_subtask_in_trouble_waits_for_the_user() {
    let s = setup();
    let lead = s.lead().await;
    let a = s.propose(&lead, "A", "write a.txt from A");
    let b = s.propose(&lead, "B", "limit");
    s.mgr
        .start_subtasks(
            lead.id,
            vec![(a, None), (b, Some(ProviderId::Kimi))],
            options("ask"),
        )
        .await
        .unwrap();
    s.wait("both", || {
        [s.status(a), s.status(b)] == [TaskStatus::AwaitingReview; 2]
    })
    .await;
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(s.results().is_empty());

    // The user has another agent finish it; then the results go out.
    let session = s.store.list_sessions(b).unwrap().pop().unwrap();
    s.mgr
        .send(session.id, "write b.txt fixed".into())
        .await
        .unwrap();
    s.wait("results", || !s.results().is_empty()).await;
    s.wait("done", || s.status(b) == TaskStatus::Done).await;
    assert!(s.lead_dir(&lead).join("b.txt").exists());

    // Or the user sends what there is.
    s.wait("lead", || s.status(lead.id) == TaskStatus::AwaitingReview)
        .await;
    let c = s.propose(&lead, "C", "limit");
    let start = vec![(c, Some(ProviderId::ClaudeCode))];
    s.mgr
        .start_subtasks(lead.id, start, options("ask"))
        .await
        .unwrap();
    s.wait("c", || s.status(c) == TaskStatus::AwaitingReview)
        .await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    s.mgr.hand_in(lead.id).await.unwrap();
    s.wait("second results", || s.results().len() == 2).await;
    assert!(s.results()[1].contains("did not finish normally"));
}
