//! SQLite persistence for Omni-Code.
//!
//! One `Store` per app instance; the connection sits behind a mutex because
//! every call is short. If write contention shows up later, split into a
//! writer connection plus a read pool.

mod migrations;
mod notes;
mod usage;

use chrono::{DateTime, Utc};
use omni_core::{
    AgentEvent, CoreError, Endpoint, Isolation, Project, ProjectId, ProviderId, Session, SessionId,
    SessionOptions, SessionStatus, Task, TaskId, TaskKind, TaskStatus, Timestamp, now,
};
use omni_policy::ProjectPolicy;
use rusqlite::{Connection, OptionalExtension, Row, params};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("database error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("invalid stored value: {0}")]
    Core(#[from] CoreError),
    #[error("invalid stored JSON: {0}")]
    Json(#[from] serde_json::Error),
    #[error("corrupt row: {0}")]
    Corrupt(String),
    #[error("a project already exists at {0}")]
    DuplicateProject(PathBuf),
    #[error("not found: {0}")]
    NotFound(String),
    #[error("{0}")]
    Invalid(String),
}

pub type Result<T> = std::result::Result<T, StoreError>;

/// What [`Store::add_task`] needs.
pub struct NewTask<'a> {
    pub project_id: ProjectId,
    pub parent_id: Option<TaskId>,
    pub kind: TaskKind,
    pub title: &'a str,
    pub prompt: &'a str,
    pub provider: Option<ProviderId>,
    pub isolation: Isolation,
}

pub struct Store {
    conn: Mutex<Connection>,
}

impl Store {
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        if let Some(dir) = path.as_ref().parent() {
            std::fs::create_dir_all(dir).map_err(|e| {
                StoreError::Corrupt(format!("cannot create {}: {e}", dir.display()))
            })?;
        }
        Self::init(Connection::open(path)?)
    }

    pub fn open_in_memory() -> Result<Self> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(mut conn: Connection) -> Result<Self> {
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        migrations::run(&mut conn)?;
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    fn conn(&self) -> MutexGuard<'_, Connection> {
        // A panic while holding the lock cannot leave SQLite inconsistent
        // (statements are atomic), so recover from poisoning.
        self.conn.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub fn schema_version(&self) -> Result<usize> {
        Ok(self
            .conn()
            .pragma_query_value(None, "user_version", |r| r.get(0))?)
    }

    // ---- projects -------------------------------------------------------

    pub fn add_project(&self, name: &str, root: &Path) -> Result<Project> {
        let p = Project {
            id: ProjectId::new(),
            name: name.into(),
            root: root.into(),
            created_at: now(),
        };
        let res = self.conn().execute(
            "INSERT INTO projects (id, name, root, created_at) VALUES (?1, ?2, ?3, ?4)",
            params![
                p.id.to_string(),
                p.name,
                path_str(&p.root),
                ts(&p.created_at)
            ],
        );
        match res {
            Ok(_) => Ok(p),
            Err(rusqlite::Error::SqliteFailure(e, _))
                if e.code == rusqlite::ErrorCode::ConstraintViolation =>
            {
                Err(StoreError::DuplicateProject(root.into()))
            }
            Err(e) => Err(e.into()),
        }
    }

    pub fn list_projects(&self) -> Result<Vec<Project>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT id, name, root, created_at FROM projects ORDER BY name COLLATE NOCASE",
        )?;
        let rows = stmt.query_map([], |r| Ok(raw(r, 4)))?;
        rows.map(|r| project_from(r?)).collect()
    }

    pub fn get_project(&self, id: ProjectId) -> Result<Project> {
        let row = self
            .conn()
            .query_row(
                "SELECT id, name, root, created_at FROM projects WHERE id = ?1",
                [id.to_string()],
                |r| Ok(raw(r, 4)),
            )
            .optional()?
            .ok_or_else(|| StoreError::NotFound(format!("project {id}")))?;
        project_from(row)
    }

    pub fn remove_project(&self, id: ProjectId) -> Result<()> {
        let n = self
            .conn()
            .execute("DELETE FROM projects WHERE id = ?1", [id.to_string()])?;
        if n == 0 {
            return Err(StoreError::NotFound(format!("project {id}")));
        }
        Ok(())
    }

    /// The project's permission policy; the default if none was saved.
    pub fn project_policy(&self, id: ProjectId) -> Result<ProjectPolicy> {
        let json: Option<String> = self
            .conn()
            .query_row(
                "SELECT policy FROM policies WHERE project_id = ?1",
                [id.to_string()],
                |r| r.get(0),
            )
            .optional()?;
        Ok(match json {
            Some(j) => serde_json::from_str(&j)?,
            None => ProjectPolicy::default(),
        })
    }

    pub fn save_project_policy(&self, id: ProjectId, policy: &ProjectPolicy) -> Result<()> {
        self.conn().execute(
            "INSERT INTO policies (project_id, policy) VALUES (?1, ?2)
             ON CONFLICT (project_id) DO UPDATE SET policy = excluded.policy",
            params![id.to_string(), serde_json::to_string(policy)?],
        )?;
        Ok(())
    }

    // ---- tasks ----------------------------------------------------------

    pub fn create_task(
        &self,
        project_id: ProjectId,
        title: &str,
        prompt: &str,
        provider: Option<ProviderId>,
        isolation: Isolation,
    ) -> Result<Task> {
        self.add_task(NewTask {
            project_id,
            parent_id: None,
            kind: TaskKind::Single,
            title,
            prompt,
            provider,
            isolation,
        })
    }

    pub fn add_task(&self, new: NewTask) -> Result<Task> {
        let at = now();
        let t = Task {
            id: TaskId::new(),
            project_id: new.project_id,
            parent_id: new.parent_id,
            kind: new.kind,
            title: new.title.into(),
            prompt: new.prompt.into(),
            provider: new.provider,
            isolation: new.isolation,
            status: TaskStatus::Draft,
            base_commit: None,
            target_branch: None,
            created_at: at,
            updated_at: at,
        };
        self.conn().execute(
            "INSERT INTO tasks (id, project_id, parent_id, kind, title, prompt, provider, isolation, status, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?10)",
            params![
                t.id.to_string(),
                t.project_id.to_string(),
                t.parent_id.map(|p| p.to_string()),
                t.kind.as_str(),
                t.title,
                t.prompt,
                t.provider.as_ref().map(|p| p.to_string()),
                t.isolation.as_str(),
                t.status.as_str(),
                ts(&at),
            ],
        )?;
        Ok(t)
    }

    /// The subtasks of a race or lead task, oldest first.
    pub fn list_subtasks(&self, parent: TaskId) -> Result<Vec<Task>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(&format!(
            "SELECT {TASK_COLS} FROM tasks WHERE parent_id = ?1 ORDER BY created_at, id"
        ))?;
        let rows = stmt.query_map([parent.to_string()], |r| Ok(raw(r, 13)))?;
        rows.map(|r| task_from(r?)).collect()
    }

    pub fn set_task_provider(&self, id: TaskId, provider: Option<&ProviderId>) -> Result<()> {
        self.conn().execute(
            "UPDATE tasks SET provider = ?2 WHERE id = ?1",
            params![id.to_string(), provider.map(ToString::to_string)],
        )?;
        Ok(())
    }

    /// Removes a task on which no agent has worked yet.
    pub fn delete_unstarted_task(&self, id: TaskId) -> Result<()> {
        let n = self.conn().execute(
            "DELETE FROM tasks WHERE id = ?1 AND status = 'draft'
             AND NOT EXISTS (SELECT 1 FROM sessions WHERE task_id = ?1)
             AND NOT EXISTS (SELECT 1 FROM tasks c WHERE c.parent_id = ?1)",
            [id.to_string()],
        )?;
        if n == 0 {
            return Err(StoreError::Invalid(
                "Only a task that was never started can be removed".into(),
            ));
        }
        Ok(())
    }

    pub fn list_tasks(&self, project_id: ProjectId) -> Result<Vec<Task>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(&format!(
            "SELECT {TASK_COLS} FROM tasks WHERE project_id = ?1 ORDER BY created_at DESC"
        ))?;
        let rows = stmt.query_map([project_id.to_string()], |r| Ok(raw(r, 13)))?;
        rows.map(|r| task_from(r?)).collect()
    }

    pub fn get_task(&self, id: TaskId) -> Result<Task> {
        let row = self
            .conn()
            .query_row(
                &format!("SELECT {TASK_COLS} FROM tasks WHERE id = ?1"),
                [id.to_string()],
                |r| Ok(raw(r, 13)),
            )
            .optional()?
            .ok_or_else(|| StoreError::NotFound(format!("task {id}")))?;
        task_from(row)
    }

    pub fn set_task_worktree_origin(
        &self,
        id: TaskId,
        base_commit: &str,
        target_branch: &str,
    ) -> Result<()> {
        self.conn().execute(
            "UPDATE tasks SET base_commit = COALESCE(base_commit, ?2), target_branch = COALESCE(target_branch, ?3) WHERE id = ?1",
            params![id.to_string(), base_commit, target_branch],
        )?;
        Ok(())
    }

    pub fn set_task_status(&self, id: TaskId, status: TaskStatus) -> Result<()> {
        let n = self.conn().execute(
            "UPDATE tasks SET status = ?2, updated_at = ?3 WHERE id = ?1",
            params![id.to_string(), status.as_str(), ts(&now())],
        )?;
        if n == 0 {
            return Err(StoreError::NotFound(format!("task {id}")));
        }
        Ok(())
    }

    // ---- sessions & events ---------------------------------------------

    pub fn create_session(
        &self,
        task_id: TaskId,
        provider: ProviderId,
        model: Option<String>,
        options: SessionOptions,
        cwd: &Path,
    ) -> Result<Session> {
        let s = Session {
            id: SessionId::new(),
            task_id,
            provider,
            model,
            options,
            cwd: cwd.into(),
            status: SessionStatus::Starting,
            started_at: now(),
            ended_at: None,
        };
        self.conn().execute(
            "INSERT INTO sessions (id, task_id, provider, model, options, cwd, status, started_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                s.id.to_string(),
                s.task_id.to_string(),
                s.provider.to_string(),
                s.model,
                serde_json::to_string(&s.options)?,
                path_str(&s.cwd),
                s.status.as_str(),
                ts(&s.started_at),
            ],
        )?;
        Ok(s)
    }

    pub fn get_session(&self, id: SessionId) -> Result<Session> {
        let row = self
            .conn()
            .query_row(
                &format!("SELECT {SESSION_COLS} FROM sessions WHERE id = ?1"),
                [id.to_string()],
                |r| Ok(raw(r, 9)),
            )
            .optional()?
            .ok_or_else(|| StoreError::NotFound(format!("session {id}")))?;
        session_from(row)
    }

    /// Sessions of a task, oldest first.
    pub fn list_sessions(&self, task_id: TaskId) -> Result<Vec<Session>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(&format!(
            "SELECT {SESSION_COLS} FROM sessions WHERE task_id = ?1 ORDER BY started_at"
        ))?;
        let rows = stmt.query_map([task_id.to_string()], |r| Ok(raw(r, 9)))?;
        rows.map(|r| session_from(r?)).collect()
    }

    /// Updates a session's status. Terminal statuses stamp `ended_at`; going
    /// back to an active status (a resumed session) clears it.
    pub fn set_session_status(&self, id: SessionId, status: SessionStatus) -> Result<()> {
        let ended =
            matches!(status, SessionStatus::Finished | SessionStatus::Errored).then(|| ts(&now()));
        let n = self.conn().execute(
            "UPDATE sessions SET status = ?2, ended_at = ?3 WHERE id = ?1",
            params![id.to_string(), status.as_str(), ended],
        )?;
        if n == 0 {
            return Err(StoreError::NotFound(format!("session {id}")));
        }
        Ok(())
    }

    /// After an app restart no agent process survives: close sessions left
    /// open and move their running tasks to review.
    pub fn recover_after_restart(&self) -> Result<()> {
        let at = ts(&now());
        let exited = AgentEvent::Exited { code: None };
        let payload = serde_json::to_string(&exited)?;
        let conn = self.conn();
        let tx = conn.unchecked_transaction()?;
        tx.execute(
            "UPDATE tasks SET status = 'awaiting_review', updated_at = ?1
             WHERE status = 'running'",
            [&at],
        )?;
        // Close each interrupted run in its log too, so a reopened chat does
        // not show the last turn as still working.
        tx.execute(
            "INSERT INTO events (session_id, seq, kind, payload, at)
             SELECT s.id,
                    (SELECT COALESCE(MAX(e.seq) + 1, 0) FROM events e WHERE e.session_id = s.id),
                    ?1, ?2, ?3
             FROM sessions s WHERE s.status IN ('starting', 'active')",
            params![exited.kind(), payload, at],
        )?;
        tx.execute(
            "UPDATE sessions SET status = 'finished', ended_at = ?1
             WHERE status IN ('starting', 'active')",
            [&at],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Appends an event and returns its sequence number (0-based per session).
    /// Streaming deltas must not be stored (see `AgentEvent::is_delta`).
    pub fn append_event(&self, session: SessionId, event: &AgentEvent) -> Result<u64> {
        debug_assert!(!event.is_delta(), "deltas are ephemeral");
        let payload = serde_json::to_string(event)?;
        let conn = self.conn();
        let seq: u64 = conn.query_row(
            "INSERT INTO events (session_id, seq, kind, payload, at)
             VALUES (?1, (SELECT COALESCE(MAX(seq) + 1, 0) FROM events WHERE session_id = ?1), ?2, ?3, ?4)
             RETURNING seq",
            params![session.to_string(), event.kind(), payload, ts(&now())],
            |r| r.get(0),
        )?;
        Ok(seq)
    }

    /// All stored events of a session with their sequence numbers.
    pub fn list_events(&self, session: SessionId) -> Result<Vec<(u64, AgentEvent)>> {
        let conn = self.conn();
        let mut stmt =
            conn.prepare("SELECT seq, payload FROM events WHERE session_id = ?1 ORDER BY seq")?;
        let rows = stmt.query_map([session.to_string()], |r| {
            Ok((r.get::<_, u64>(0)?, r.get::<_, String>(1)?))
        })?;
        rows.map(|r| {
            let (seq, payload) = r?;
            Ok((seq, serde_json::from_str(&payload)?))
        })
        .collect()
    }

    /// The provider-native conversation id from the latest `Started` event,
    /// used to resume a conversation in a fresh agent process.
    pub fn native_session_id(&self, session: SessionId) -> Result<Option<String>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT payload FROM events WHERE session_id = ?1 AND kind = 'started' ORDER BY seq DESC",
        )?;
        let rows = stmt.query_map([session.to_string()], |r| r.get::<_, String>(0))?;
        for payload in rows {
            if let AgentEvent::Started {
                native_session_id: Some(id),
                ..
            } = serde_json::from_str(&payload?)?
            {
                return Ok(Some(id));
            }
        }
        Ok(None)
    }
}

impl Store {
    // ---- endpoints ------------------------------------------------------

    /// Creates or replaces an endpoint.
    pub fn save_endpoint(&self, e: &Endpoint) -> Result<()> {
        if !Endpoint::valid_name(&e.name) {
            return Err(StoreError::Invalid(format!(
                "endpoint name {:?} must be lowercase letters, digits, - or _",
                e.name
            )));
        }
        self.conn().execute(
            "INSERT INTO endpoints (name, base_url, models, created_at) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(name) DO UPDATE SET base_url = excluded.base_url, models = excluded.models",
            params![
                e.name,
                e.base_url,
                serde_json::to_string(&e.models)?,
                ts(&now())
            ],
        )?;
        Ok(())
    }

    pub fn list_endpoints(&self) -> Result<Vec<Endpoint>> {
        let conn = self.conn();
        let mut stmt =
            conn.prepare("SELECT name, base_url, models FROM endpoints ORDER BY name")?;
        let rows = stmt.query_map([], |r| Ok(raw(r, 3)))?;
        rows.map(|r| endpoint_from(r?)).collect()
    }

    pub fn get_endpoint(&self, name: &str) -> Result<Endpoint> {
        let row = self
            .conn()
            .query_row(
                "SELECT name, base_url, models FROM endpoints WHERE name = ?1",
                [name],
                |r| Ok(raw(r, 3)),
            )
            .optional()?
            .ok_or_else(|| StoreError::NotFound(format!("endpoint {name}")))?;
        endpoint_from(row)
    }

    pub fn remove_endpoint(&self, name: &str) -> Result<()> {
        let n = self
            .conn()
            .execute("DELETE FROM endpoints WHERE name = ?1", [name])?;
        if n == 0 {
            return Err(StoreError::NotFound(format!("endpoint {name}")));
        }
        Ok(())
    }
}

fn endpoint_from(r: RawRow) -> Result<Endpoint> {
    Ok(Endpoint {
        name: req(&r, 0)?.into(),
        base_url: req(&r, 1)?.into(),
        models: serde_json::from_str(req(&r, 2)?)?,
    })
}

const TASK_COLS: &str = "id, project_id, parent_id, title, prompt, provider, isolation, status, created_at, updated_at, base_commit, target_branch, kind";
const SESSION_COLS: &str =
    "id, task_id, provider, model, options, cwd, status, started_at, ended_at";

// ---- row mapping helpers -------------------------------------------------
// Rows are read as raw Option<String> columns inside the rusqlite closure and
// parsed outside it, so parse errors surface as StoreError instead of being
// squeezed into rusqlite::Error.

type RawRow = Vec<Option<String>>;

fn raw(r: &Row<'_>, n: usize) -> RawRow {
    (0..n)
        .map(|i| r.get::<_, Option<String>>(i).ok().flatten())
        .collect()
}

fn req(row: &RawRow, i: usize) -> Result<&str> {
    row[i]
        .as_deref()
        .ok_or_else(|| StoreError::Corrupt(format!("column {i} is NULL")))
}

fn id<T: std::str::FromStr<Err = uuid::Error>>(s: &str) -> Result<T> {
    s.parse()
        .map_err(|e| StoreError::Corrupt(format!("bad id {s:?}: {e}")))
}

fn ts(t: &Timestamp) -> String {
    t.to_rfc3339_opts(chrono::SecondsFormat::Micros, true)
}

fn parse_ts(s: &str) -> Result<Timestamp> {
    DateTime::parse_from_rfc3339(s)
        .map(|d| d.with_timezone(&Utc))
        .map_err(|e| StoreError::Corrupt(format!("bad timestamp {s:?}: {e}")))
}

fn path_str(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

fn project_from(r: RawRow) -> Result<Project> {
    Ok(Project {
        id: id(req(&r, 0)?)?,
        name: req(&r, 1)?.into(),
        root: req(&r, 2)?.into(),
        created_at: parse_ts(req(&r, 3)?)?,
    })
}

fn task_from(r: RawRow) -> Result<Task> {
    Ok(Task {
        id: id(req(&r, 0)?)?,
        project_id: id(req(&r, 1)?)?,
        parent_id: r[2].as_deref().map(id).transpose()?,
        title: req(&r, 3)?.into(),
        prompt: req(&r, 4)?.into(),
        provider: r[5].as_deref().map(str::parse).transpose()?,
        isolation: req(&r, 6)?.parse()?,
        status: req(&r, 7)?.parse()?,
        created_at: parse_ts(req(&r, 8)?)?,
        updated_at: parse_ts(req(&r, 9)?)?,
        base_commit: r[10].clone(),
        target_branch: r[11].clone(),
        kind: req(&r, 12)?.parse()?,
    })
}

fn session_from(r: RawRow) -> Result<Session> {
    Ok(Session {
        id: id(req(&r, 0)?)?,
        task_id: id(req(&r, 1)?)?,
        provider: req(&r, 2)?.parse()?,
        model: r[3].clone(),
        options: r[4]
            .as_deref()
            .map(serde_json::from_str)
            .transpose()?
            .unwrap_or_default(),
        cwd: req(&r, 5)?.into(),
        status: req(&r, 6)?.parse()?,
        started_at: parse_ts(req(&r, 7)?)?,
        ended_at: r[8].as_deref().map(parse_ts).transpose()?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use omni_core::TokenUsage;

    #[test]
    fn migrates_to_latest() {
        let s = Store::open_in_memory().unwrap();
        assert_eq!(s.schema_version().unwrap(), migrations::latest());
    }

    #[test]
    fn recovery_closes_interrupted_runs_in_the_log() {
        let s = Store::open_in_memory().unwrap();
        let p = s.add_project("proj", Path::new("/tmp/proj")).unwrap();
        let t = s
            .create_task(p.id, "t", "x", None, Isolation::InPlace)
            .unwrap();
        let session = |status| {
            let id = s
                .create_session(
                    t.id,
                    ProviderId::ClaudeCode,
                    None,
                    Default::default(),
                    Path::new("/tmp/proj"),
                )
                .unwrap()
                .id;
            s.append_event(id, &AgentEvent::User { text: "hi".into() })
                .unwrap();
            s.set_session_status(id, status).unwrap();
            id
        };
        let interrupted = session(SessionStatus::Active);
        let finished = session(SessionStatus::Finished);

        s.recover_after_restart().unwrap();

        let events = s.list_events(interrupted).unwrap();
        assert_eq!(events.last(), Some(&(1, AgentEvent::Exited { code: None })));
        assert_eq!(s.list_events(finished).unwrap().len(), 1);
        assert_eq!(
            s.get_session(interrupted).unwrap().status,
            SessionStatus::Finished
        );
    }

    #[test]
    fn reopen_is_idempotent() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("nested/omni.db");
        let root = dir.path().join("repo");
        {
            let s = Store::open(&db).unwrap();
            s.add_project("repo", &root).unwrap();
        }
        let s = Store::open(&db).unwrap();
        assert_eq!(s.list_projects().unwrap().len(), 1);
    }

    #[test]
    fn project_task_session_event_flow() {
        let s = Store::open_in_memory().unwrap();
        let root = Path::new("/tmp/proj");
        let p = s.add_project("proj", root).unwrap();
        assert!(matches!(
            s.add_project("dup", root),
            Err(StoreError::DuplicateProject(_))
        ));

        let t = s
            .create_task(
                p.id,
                "Fix bug",
                "fix it",
                Some(ProviderId::OpenAiCompat("deepseek".into())),
                Isolation::Worktree,
            )
            .unwrap();
        assert_eq!(t.base_commit, None);
        assert_eq!(t.target_branch, None);
        s.set_task_worktree_origin(t.id, "base-sha", "main")
            .unwrap();
        s.set_task_worktree_origin(t.id, "replacement", "other")
            .unwrap();
        let saved = s.get_task(t.id).unwrap();
        assert_eq!(saved.base_commit.as_deref(), Some("base-sha"));
        assert_eq!(saved.target_branch.as_deref(), Some("main"));
        s.set_task_status(t.id, TaskStatus::Running).unwrap();
        let tasks = s.list_tasks(p.id).unwrap();
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].status, TaskStatus::Running);
        assert_eq!(tasks[0].provider, t.provider);
        assert_eq!(tasks[0].isolation, Isolation::Worktree);

        let opts = SessionOptions {
            permission_mode: Some("acceptEdits".into()),
        };
        let sess = s
            .create_session(
                t.id,
                ProviderId::ClaudeCode,
                Some("haiku".into()),
                opts.clone(),
                root,
            )
            .unwrap();
        let evs = [
            AgentEvent::Started {
                native_session_id: Some("old".into()),
                model: None,
            },
            AgentEvent::User { text: "hi".into() },
            AgentEvent::Text {
                text: "hello".into(),
                delta: false,
            },
            AgentEvent::Usage(TokenUsage {
                input_tokens: 10,
                output_tokens: 5,
                ..Default::default()
            }),
            AgentEvent::Done { summary: None },
            AgentEvent::Started {
                native_session_id: Some("new".into()),
                model: None,
            },
        ];
        for (i, e) in evs.iter().enumerate() {
            assert_eq!(s.append_event(sess.id, e).unwrap(), i as u64);
        }
        let stored = s.list_events(sess.id).unwrap();
        assert_eq!(stored.len(), evs.len());
        assert!(stored.iter().zip(&evs).all(|((_, a), b)| a == b));
        assert_eq!(
            s.native_session_id(sess.id).unwrap().as_deref(),
            Some("new")
        );

        let loaded = s.get_session(sess.id).unwrap();
        assert_eq!(loaded.provider, ProviderId::ClaudeCode);
        assert_eq!(loaded.options, opts);
        assert_eq!(loaded.model.as_deref(), Some("haiku"));
        assert_eq!(s.list_sessions(t.id).unwrap().len(), 1);
        assert_eq!(s.get_task(t.id).unwrap().title, "Fix bug");
        assert_eq!(s.get_project(p.id).unwrap().name, "proj");

        // restart recovery: running task -> review, open session -> finished
        s.set_session_status(sess.id, SessionStatus::Active)
            .unwrap();
        s.recover_after_restart().unwrap();
        assert_eq!(s.get_task(t.id).unwrap().status, TaskStatus::AwaitingReview);
        let loaded = s.get_session(sess.id).unwrap();
        assert_eq!(loaded.status, SessionStatus::Finished);
        assert!(loaded.ended_at.is_some());

        // cascade delete
        s.remove_project(p.id).unwrap();
        assert!(s.list_tasks(p.id).unwrap().is_empty());
        assert!(s.list_events(sess.id).unwrap().is_empty());
        assert!(matches!(
            s.get_session(sess.id),
            Err(StoreError::NotFound(_))
        ));
    }

    #[test]
    fn project_policies() {
        let s = Store::open_in_memory().unwrap();
        let p = s.add_project("p", Path::new("/p")).unwrap();
        assert_eq!(s.project_policy(p.id).unwrap(), ProjectPolicy::default());
        for command in ["ls", "cargo test"] {
            let policy = ProjectPolicy {
                allowed_commands: vec![command.into()],
                ..Default::default()
            };
            s.save_project_policy(p.id, &policy).unwrap();
            assert_eq!(s.project_policy(p.id).unwrap(), policy);
        }
        s.remove_project(p.id).unwrap();
        assert_eq!(s.project_policy(p.id).unwrap(), ProjectPolicy::default());
        assert!(
            s.save_project_policy(p.id, &ProjectPolicy::default())
                .is_err()
        );
    }

    #[test]
    fn endpoints_crud() {
        let s = Store::open_in_memory().unwrap();
        let mut e = Endpoint {
            name: "deepseek".into(),
            base_url: "https://api.deepseek.com/v1".into(),
            models: vec!["deepseek-chat".into()],
        };
        s.save_endpoint(&e).unwrap();
        e.models.push("deepseek-reasoner".into());
        s.save_endpoint(&e).unwrap(); // upsert
        assert_eq!(s.list_endpoints().unwrap(), vec![e.clone()]);
        assert_eq!(s.get_endpoint("deepseek").unwrap(), e);
        let bad = Endpoint {
            name: "Deep Seek".into(),
            ..e
        };
        assert!(matches!(s.save_endpoint(&bad), Err(StoreError::Invalid(_))));
        s.remove_endpoint("deepseek").unwrap();
        assert!(matches!(
            s.get_endpoint("deepseek"),
            Err(StoreError::NotFound(_))
        ));
    }
}
