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
    // 7: usage totals, provider quota and limits, per-project routing
    // (JSON-encoded omni_usage::Routing). Totals start with the logged turns.
    r#"
    CREATE TABLE usage_log (
        id            INTEGER PRIMARY KEY,
        provider      TEXT NOT NULL,
        model         TEXT,
        at            TEXT NOT NULL,
        input_tokens  INTEGER NOT NULL,
        output_tokens INTEGER NOT NULL,
        cost_usd      REAL
    );
    CREATE INDEX usage_log_at ON usage_log(at);
    INSERT INTO usage_log (provider, model, at, input_tokens, output_tokens, cost_usd)
    SELECT s.provider, s.model, e.at,
           e.payload ->> 'input_tokens' + e.payload ->> 'cache_read_tokens'
               + e.payload ->> 'cache_write_tokens',
           e.payload ->> 'output_tokens', e.payload ->> 'cost_usd'
    FROM events e JOIN sessions s ON s.id = e.session_id
    WHERE e.kind = 'usage' ORDER BY e.at;

    CREATE TABLE provider_state (
        provider      TEXT PRIMARY KEY,
        windows       TEXT,
        windows_at    TEXT,
        limit_message TEXT,
        limited_at    TEXT,
        limit_until   TEXT
    );

    CREATE TABLE routing (
        project_id  TEXT PRIMARY KEY REFERENCES projects(id) ON DELETE CASCADE,
        routing     TEXT NOT NULL
    );
    "#,
    // 8: notes shared between a project's agents; no author means the user
    r#"
    CREATE TABLE notes (
        id          TEXT PRIMARY KEY,
        project_id  TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
        kind        TEXT NOT NULL,
        text        TEXT NOT NULL,
        author      TEXT,
        task_id     TEXT REFERENCES tasks(id) ON DELETE SET NULL,
        updated_at  TEXT NOT NULL
    );
    CREATE INDEX notes_project ON notes(project_id);
    "#,
    // 9: races and lead agents
    r#"
    ALTER TABLE tasks ADD COLUMN kind TEXT NOT NULL DEFAULT 'single';
    CREATE INDEX tasks_parent ON tasks(parent_id);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn totals_start_with_the_turns_already_logged() {
        let mut conn = Connection::open_in_memory().unwrap();
        for sql in &MIGRATIONS[..6] {
            conn.execute_batch(sql).unwrap();
        }
        conn.pragma_update(None, "user_version", 6).unwrap();
        conn.execute_batch(
            r#"
            INSERT INTO projects VALUES ('p', 'p', '/p', 'x');
            INSERT INTO tasks (id, project_id, title, prompt, isolation, status, created_at, updated_at)
            VALUES ('t', 'p', 't', '', 'in_place', 'done', 'x', 'x');
            INSERT INTO sessions (id, task_id, provider, cwd, status, started_at)
            VALUES ('s', 't', 'kimi', '/p', 'finished', 'x');
            INSERT INTO events VALUES ('s', 0, 'user', '{"type":"user","text":"hi"}', 'x');
            INSERT INTO events VALUES ('s', 1, 'usage', '{"type":"usage","input_tokens":3,
                "output_tokens":4,"cache_read_tokens":20,"cache_write_tokens":100,"cost_usd":null}', 'y');
            "#,
        )
        .unwrap();
        run(&mut conn).unwrap();
        let row: (String, String, u64, u64, Option<f64>) = conn
            .query_row(
                "SELECT provider, at, input_tokens, output_tokens, cost_usd FROM usage_log",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .unwrap();
        assert_eq!(row, ("kimi".into(), "y".into(), 123, 4, None));
    }
}
