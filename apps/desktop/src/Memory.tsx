import { useCallback, useEffect, useState } from "react";
import { api, fmtTime, Note, NoteKind, providerLabel, Task } from "./api";

const KIND_LABEL: Record<NoteKind, string> = { decision: "Decision", fact: "Fact" };
const REFRESH_MS = 4000;

/** The notes every agent of a project gets to read. */
export function Memory(props: { projectId: string; tasks: Task[]; onError: (msg: string) => void; onClose: () => void }) {
  const { projectId, tasks, onError, onClose } = props;
  const [notes, setNotes] = useState<Note[] | null>(null);
  /** The note being changed, or "new". */
  const [editing, setEditing] = useState<string | null>(null);

  const refresh = useCallback(async () => {
    try {
      setNotes(await api.listNotes(projectId));
    } catch (e) {
      onError(String(e));
    }
  }, [projectId, onError]);

  useEffect(() => {
    refresh();
    // Agents may add notes while this is open.
    const timer = setInterval(refresh, REFRESH_MS);
    return () => clearInterval(timer);
  }, [refresh]);

  if (!notes) return null;

  const run = async (action: Promise<unknown>) => {
    try {
      await action;
      setEditing(null);
      await refresh();
    } catch (e) {
      onError(String(e));
    }
  };

  return (
    <div className="card endpoint-form permissions memory">
      <h3>Project memory</h3>
      <div className="muted small">
        Every agent reads these notes when it starts, and can add its own. Agents cannot change the notes you wrote or
        edited. Do not keep passwords here: notes are sent to the agents.
      </div>
      {editing === "new" ? (
        <NoteForm onSave={(kind, text) => run(api.addNote(projectId, kind, text))} onCancel={() => setEditing(null)} />
      ) : (
        <div className="row">
          <button type="button" onClick={() => setEditing("new")}>
            + Add a note
          </button>
          <button type="button" className="ghost" onClick={onClose}>
            Close
          </button>
        </div>
      )}
      {notes.length === 0 && <div className="muted">No notes yet.</div>}
      <ul className="notes">
        {notes.map((n) => (
          <li key={n.id}>
            {editing === n.id ? (
              <NoteForm
                note={n}
                onSave={(kind, text) => run(api.editNote(n.id, kind, text))}
                onCancel={() => setEditing(null)}
              />
            ) : (
              <>
                <div className="note-text">{n.text}</div>
                <div className="note-foot">
                  <span className="muted small">
                    {KIND_LABEL[n.kind]} · {n.author ? providerLabel(n.author) : "You"}
                    {n.task_id && ` · ${tasks.find((t) => t.id === n.task_id)?.title ?? "another task"}`}
                    {` · ${fmtTime(n.updated_at)}`}
                  </span>
                  <button type="button" className="ghost small-btn" onClick={() => setEditing(n.id)}>
                    Edit
                  </button>
                  <button type="button" className="ghost small-btn" onClick={() => run(api.deleteNote(n.id))}>
                    Delete
                  </button>
                </div>
              </>
            )}
          </li>
        ))}
      </ul>
    </div>
  );
}

function NoteForm(props: { note?: Note; onSave: (kind: NoteKind, text: string) => void; onCancel: () => void }) {
  const [kind, setKind] = useState<NoteKind>(props.note?.kind ?? "decision");
  const [text, setText] = useState(props.note?.text ?? "");
  return (
    <form
      className="note-form"
      onSubmit={(e) => {
        e.preventDefault();
        props.onSave(kind, text);
      }}
    >
      <textarea
        autoFocus
        rows={3}
        maxLength={2000}
        aria-label="Note"
        placeholder="For example: We use British spelling in all texts"
        value={text}
        onChange={(e) => setText(e.target.value)}
      />
      <div className="row">
        <select value={kind} aria-label="Kind of note" onChange={(e) => setKind(e.target.value as NoteKind)}>
          <option value="decision">{KIND_LABEL.decision}</option>
          <option value="fact">{KIND_LABEL.fact}</option>
        </select>
        <button type="submit" disabled={!text.trim()}>
          Save note
        </button>
        <button type="button" className="ghost" onClick={props.onCancel}>
          Cancel
        </button>
      </div>
    </form>
  );
}
