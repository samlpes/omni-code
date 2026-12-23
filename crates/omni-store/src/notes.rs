//! Notes shared between the agents of a project.

use crate::{Result, Store, StoreError, id as parse_id, parse_ts, ts};
use omni_core::{Note, NoteId, NoteKind, ProjectId, ProviderId, TaskId, now};
use rusqlite::{Row, params};

const MAX_CHARS: usize = 2_000;
/// Agents may not add more; the user may.
const MAX_AGENT_NOTES: usize = 300;

type RawNote = [Option<String>; 7];

fn raw_note(r: &Row) -> rusqlite::Result<RawNote> {
    Ok([
        r.get(0)?,
        r.get(1)?,
        r.get(2)?,
        r.get(3)?,
        r.get(4)?,
        r.get(5)?,
        r.get(6)?,
    ])
}

fn parse([id, project, kind, text, author, task, updated]: RawNote) -> Result<Note> {
    let need = |v: Option<String>| v.ok_or_else(|| StoreError::Corrupt("note".into()));
    Ok(Note {
        id: parse_id(&need(id)?)?,
        project_id: parse_id(&need(project)?)?,
        kind: need(kind)?.parse()?,
        text: need(text)?,
        author: author.map(|a| a.parse()).transpose()?,
        task_id: task.map(|t| parse_id(&t)).transpose()?,
        updated_at: parse_ts(&need(updated)?)?,
    })
}

fn checked(text: &str) -> Result<&str> {
    let text = text.trim();
    if text.is_empty() {
        return Err(StoreError::Invalid("The note is empty".into()));
    }
    if text.chars().count() > MAX_CHARS {
        return Err(StoreError::Invalid(format!(
            "The note is too long (at most {MAX_CHARS} characters)"
        )));
    }
    Ok(text)
}

impl Store {
    /// A project's notes, latest first.
    pub fn list_notes(&self, project: ProjectId) -> Result<Vec<Note>> {
        let conn = self.conn();
        let mut stmt = conn.prepare(
            "SELECT id, project_id, kind, text, author, task_id, updated_at FROM notes
             WHERE project_id = ?1 ORDER BY updated_at DESC, id DESC",
        )?;
        let rows = stmt.query_map([project.to_string()], raw_note)?;
        rows.map(|r| parse(r?)).collect()
    }

    /// Adds a note, unless the project already has one with the same text.
    /// `from` is the agent and its task; `None` for the user.
    pub fn add_note(
        &self,
        project: ProjectId,
        kind: NoteKind,
        text: &str,
        from: Option<(&ProviderId, TaskId)>,
    ) -> Result<Note> {
        let text = checked(text)?;
        let notes = self.list_notes(project)?;
        let by_agents = notes.iter().filter(|n| n.author.is_some()).count();
        if let Some(same) = notes.into_iter().find(|n| n.text == text) {
            return Ok(same);
        }
        if from.is_some() && by_agents >= MAX_AGENT_NOTES {
            return Err(StoreError::Invalid(
                "The notebook is full. Replace an outdated note instead".into(),
            ));
        }
        let note = Note {
            id: NoteId::new(),
            project_id: project,
            kind,
            text: text.into(),
            author: from.map(|(p, _)| p.clone()),
            task_id: from.map(|(_, t)| t),
            updated_at: parse_ts(&ts(&now()))?, // as precise as stored
        };
        self.conn().execute(
            "INSERT INTO notes (id, project_id, kind, text, author, task_id, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                note.id.to_string(),
                project.to_string(),
                kind.as_str(),
                note.text,
                note.author.as_ref().map(ToString::to_string),
                note.task_id.map(|t| t.to_string()),
                ts(&note.updated_at),
            ],
        )?;
        Ok(note)
    }

    /// The user's edit. The note becomes the user's, so agents keep it.
    pub fn edit_note(&self, id: NoteId, kind: NoteKind, text: &str) -> Result<()> {
        let changed = self.conn().execute(
            "UPDATE notes SET kind = ?2, text = ?3, author = NULL, updated_at = ?4 WHERE id = ?1",
            params![id.to_string(), kind.as_str(), checked(text)?, ts(&now())],
        )?;
        found(changed, id)
    }

    /// An agent's correction. Notes of the user cannot be replaced.
    pub fn replace_note(
        &self,
        project: ProjectId,
        id: NoteId,
        kind: NoteKind,
        text: &str,
        (author, task): (&ProviderId, TaskId),
    ) -> Result<()> {
        let changed = self.conn().execute(
            "UPDATE notes SET kind = ?3, text = ?4, author = ?5, task_id = ?6, updated_at = ?7
             WHERE id = ?1 AND project_id = ?2 AND author IS NOT NULL",
            params![
                id.to_string(),
                project.to_string(),
                kind.as_str(),
                checked(text)?,
                author.to_string(),
                task.to_string(),
                ts(&now()),
            ],
        )?;
        if changed == 0 {
            return Err(StoreError::Invalid(
                "There is no such note, or it is the user's and only they can change it".into(),
            ));
        }
        Ok(())
    }

    pub fn delete_note(&self, id: NoteId) -> Result<()> {
        let sql = "DELETE FROM notes WHERE id = ?1";
        found(self.conn().execute(sql, [id.to_string()])?, id)
    }
}

fn found(changed: usize, id: NoteId) -> Result<()> {
    match changed {
        0 => Err(StoreError::NotFound(format!("note {id}"))),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use omni_core::Isolation;
    use std::path::Path;

    #[test]
    fn the_user_has_the_last_word() {
        let s = Store::open_in_memory().unwrap();
        let p = s.add_project("p", Path::new("/tmp/p")).unwrap().id;
        let other = s.add_project("q", Path::new("/tmp/q")).unwrap().id;
        let task = s
            .create_task(p, "t", "", None, Isolation::InPlace)
            .unwrap()
            .id;
        let from = (&ProviderId::Kimi, task);
        let note = s
            .add_note(p, NoteKind::Fact, " Uses tabs ", Some(from))
            .unwrap();
        let again = s.add_note(p, NoteKind::Fact, "Uses tabs", None).unwrap();
        assert_eq!(again.id, note.id);
        assert_eq!(s.list_notes(p).unwrap(), std::slice::from_ref(&note));
        assert!(s.list_notes(other).unwrap().is_empty());

        let replace = |project, text| {
            let from = (&ProviderId::ClaudeCode, task);
            s.replace_note(project, note.id, NoteKind::Fact, text, from)
        };
        replace(p, "Uses spaces").unwrap();
        assert!(replace(other, "x").is_err());
        s.edit_note(note.id, NoteKind::Decision, "Spaces, always")
            .unwrap();
        assert!(replace(p, "Uses tabs").is_err());
        let now = &s.list_notes(p).unwrap()[0];
        assert_eq!((now.text.as_str(), &now.author), ("Spaces, always", &None));

        for bad in ["  ", &"x".repeat(MAX_CHARS + 1)] {
            assert!(s.add_note(p, NoteKind::Fact, bad, None).is_err());
        }
        s.delete_note(note.id).unwrap();
        assert!(s.delete_note(note.id).is_err());
    }
}
