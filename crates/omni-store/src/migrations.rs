//! Forward-only schema migrations tracked with `PRAGMA user_version`.
//! Append new entries; never edit a migration that has shipped.

use rusqlite::Connection;

const MIGRATIONS: &[&str] = &[
    // 1: core tables
    r#"
    CREATE TABLE projects (
        id          TEXT PRIMARY KEY,
        name        TEXT NOT NULL,
        root        TEXT NOT NULL UNIQUE,
        created_at  TEXT NOT NULL
    );

    CREATE TABLE tasks (
        id          TEXT PRIMARY KEY,
        project_id  TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
        parent_id   TEXT REFERENCES tasks(id) ON DELETE CASCADE,
        title       TEXT NOT NULL,
        prompt      TEXT NOT NULL,
        provider    TEXT,
        isolation   TEXT NOT NULL,
        status      TEXT NOT NULL,
        created_at  TEXT NOT NULL,
        updated_at  TEXT NOT NULL
    );
    CREATE INDEX tasks_project ON tasks(project_id, created_at);

    CREATE TABLE sessions (
        id          TEXT PRIMARY KEY,
        task_id     TEXT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
        provider    TEXT NOT NULL,
        model       TEXT,
        cwd         TEXT NOT NULL,
        status      TEXT NOT NULL,
        started_at  TEXT NOT NULL,
        ended_at    TEXT
    );
    CREATE INDEX sessions_task ON sessions(task_id);

    CREATE TABLE events (
        session_id  TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
        seq         INTEGER NOT NULL,
        kind        TEXT NOT NULL,
        payload     TEXT NOT NULL,
        at          TEXT NOT NULL,
        PRIMARY KEY (session_id, seq)
    ) WITHOUT ROWID;
    "#,
    // 2: per-session launch options (JSON-encoded omni_core::SessionOptions)
    r#"
    ALTER TABLE sessions ADD COLUMN options TEXT;
    "#,
    // 3: OpenAI-compatible endpoints (keys live in the OS keyring)
    r#"
    CREATE TABLE endpoints (
        name        TEXT PRIMARY KEY,
        base_url    TEXT NOT NULL,
        models      TEXT NOT NULL,
        created_at  TEXT NOT NULL
    );
    "#,
    // 4: original commit for complete worktree review
    r#"
    ALTER TABLE tasks ADD COLUMN base_commit TEXT;
    "#,
    // 5: original destination branch for safe worktree merges
    r#"
    ALTER TABLE tasks ADD COLUMN target_branch TEXT;
    "#,
    // 6: per-project permission policy (JSON-encoded omni_policy::ProjectPolicy)
    r#"
    CREATE TABLE policies (
        project_id  TEXT PRIMARY KEY REFERENCES projects(id) ON DELETE CASCADE,
        policy      TEXT NOT NULL
    );
    "#,
];

pub fn run(conn: &mut Connection) -> rusqlite::Result<()> {
    let current: usize = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
    for (i, sql) in MIGRATIONS.iter().enumerate().skip(current) {
        let tx = conn.transaction()?;
        tx.execute_batch(sql)?;
        tx.pragma_update(None, "user_version", i + 1)?;
        tx.commit()?;
    }
    Ok(())
}

#[cfg(test)]
pub fn latest() -> usize {
    MIGRATIONS.len()
}
