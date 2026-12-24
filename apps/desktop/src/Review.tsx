import { useCallback, useEffect, useState } from "react";
import { api, Task, WorkspaceMerge, WorkspaceReview } from "./api";
import { Diff } from "./Diff";

type Confirm = "merge" | "discard" | "clean_up";

/** The message that asks an agent to resolve merge conflicts in its own copy. */
function conflictPrompt(target: string, files: string[]): string {
  return [
    `Your work conflicts with newer changes on the branch "${target}" in: ${files.join(", ")}.`,
    `Run "git merge ${target}" in this worktree, resolve the conflicts so that both sides' intent is kept,`,
    "check that the result works, and commit the merge. Do not touch the main checkout.",
  ].join(" ");
}

export function Review(props: {
  task: Task;
  /** The latest session, which can be asked to resolve conflicts. */
  sessionId: string | null;
  /** An agent of this task is running. */
  live: boolean;
  /** Ends every running agent of this task. */
  onEnd: () => Promise<null>;
  onChanged: () => void;
  onAsked: (sessionId: string) => void;
}) {
  const { task, sessionId, live, onEnd, onChanged, onAsked } = props;
  const [review, setReview] = useState<WorkspaceReview | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [confirming, setConfirming] = useState<Confirm | null>(null);
  const [busy, setBusy] = useState(false);
  const [message, setMessage] = useState(task.title);
  const [notice, setNotice] = useState<string | null>(null);
  const [conflict, setConflict] = useState<WorkspaceMerge | null>(null);
  /** The worktree was removed in this view. */
  const [removed, setRemoved] = useState(false);

  const load = useCallback(async () => {
    setLoading(true);
    setError(null);
    try {
      setReview(await api.reviewWorktree(task.id));
    } catch (e) {
      setReview(null);
      setError(String(e));
    } finally {
      setLoading(false);
    }
  }, [task.id]);

  const cancelled = task.status === "cancelled";
  useEffect(() => {
    if (!cancelled) load();
  }, [load, cancelled]);

  /** Runs one action at a time and shows its error or result. */
  const run = async (action: () => Promise<string | null>) => {
    setBusy(true);
    setError(null);
    setNotice(null);
    setConflict(null);
    try {
      setNotice(await action());
      setConfirming(null);
      onChanged();
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  };

  const save = () =>
    run(async () => {
      const commit = await api.commitWorktree(task.id, message);
      await load();
      return commit ? `Changes saved (${commit.slice(0, 7)}).` : "There was nothing to save.";
    });

  const merge = () =>
    run(async () => {
      const r = await api.mergeWorktree(task.id);
      if (r.conflicts.length > 0) {
        setConflict(r);
        return null;
      }
      await load();
      return `${r.merged ? "Merged" : "Already merged"} into ${r.target_branch} at ${r.target_commit.slice(0, 7)}.`;
    });

  const remove = (action: () => Promise<void>, done: string) =>
    run(async () => {
      await action();
      setRemoved(true);
      setReview(null);
      return done;
    });

  const askAgent = (id: string, c: WorkspaceMerge) =>
    run(async () => {
      await api.sendMessage(id, conflictPrompt(c.target_branch, c.conflicts));
      onAsked(id);
      return null;
    });

  if (cancelled || removed) {
    return (
      <section className="pane review">
        <h3>Changes</h3>
        <div className="notice info">
          {notice ?? "This task was discarded. Its separate copy and branch are gone; create a new task to try again."}
        </div>
      </section>
    );
  }

  const unsaved = review?.has_uncommitted_changes ?? false;
  const done = task.status === "done";
  const blocked = loading || busy || live;
  const target = task.target_branch;
  /** Subtasks go into the lead agent's copy. */
  const targetName = target?.startsWith("omni/") ? "the lead's copy" : (target ?? "original branch");
  const confirmations: Record<Confirm, { text: string; label: string; go: () => void }> = {
    merge: {
      text: `Merge this task's work into ${targetName}? The separate copy is kept until you clean it up.`,
      label: "Merge",
      go: merge,
    },
    discard: {
      text: `Permanently delete this task's separate copy and its branch${
        task.kind === "lead" ? ", with those of its unfinished parts" : ""
      }${
        review?.patch ? ", including every change listed below" : ""
      }? This cannot be undone.${done ? " Work already merged into your project stays there." : " Your main project is not touched."}`,
      label: "Delete everything",
      go: () =>
        remove(() => api.discardWorktree(task.id), "Discarded. The separate copy and its branch were deleted."),
    },
    clean_up: {
      text: "Delete this task's separate copy and branch? The merged work stays in your project.",
      label: "Clean up",
      go: () =>
        remove(() => api.cleanUpWorktree(task.id), "Cleaned up. The merged work is in your project."),
    },
  };
  const confirm = confirming && confirmations[confirming];

  return (
    <section className="pane review">
      <div className="row">
        <div>
          <h3>Changes</h3>
          {review && (
            <div className="muted small mono">
              {review.branch} · from {review.base_commit.slice(0, 7)}
            </div>
          )}
        </div>
        <div className="row">
          <button className="ghost small-btn" onClick={load} disabled={loading || busy}>
            {loading ? "Loading…" : "Refresh"}
          </button>
          <button className="ghost small-btn" onClick={() => setConfirming("discard")} disabled={blocked}>
            Discard…
          </button>
          {done && !unsaved ? (
            <button className="small-btn" onClick={() => setConfirming("clean_up")} disabled={blocked || !target}>
              Clean up…
            </button>
          ) : (
            <button
              className="small-btn"
              onClick={() => setConfirming("merge")}
              disabled={blocked || !review || unsaved || !target}
              title={unsaved ? "Save the changes first" : undefined}
            >
              Merge into {targetName}
            </button>
          )}
        </div>
      </div>
      {live && (
        <div className="notice info">
          An agent is still open on this task. End it before saving, merging or discarding. You can resume it later by
          sending a message in its chat.{" "}
          <button className="small-btn" onClick={() => run(onEnd)} disabled={busy}>
            {busy ? "Ending…" : "End agent"}
          </button>
        </div>
      )}
      {error && <div className="notice error">{error}</div>}
      {notice && <div className="notice info">{notice}</div>}
      {!target && !error && review && (
        <div className="notice info">
          This older worktree has no saved destination branch, so automatic merge is unavailable.
        </div>
      )}
      {conflict && (
        <div className="notice warn">
          <div>
            Nothing was merged: {conflict.target_branch} has newer changes that overlap with this task&apos;s work in{" "}
            <strong>{conflict.conflicts.join(", ")}</strong>. Both versions are unchanged.
          </div>
          {sessionId && (
            <button className="small-btn" onClick={() => askAgent(sessionId, conflict)} disabled={blocked}>
              Ask the agent to combine them
            </button>
          )}
        </div>
      )}
      {confirm && (
        <div className="notice info merge-confirm">
          <span>{confirm.text}</span>
          <button onClick={confirm.go} disabled={blocked}>
            {busy ? "Working…" : confirm.label}
          </button>
          <button className="ghost" onClick={() => setConfirming(null)} disabled={busy}>
            Cancel
          </button>
        </div>
      )}
      {unsaved && !confirm && (
        <form
          className="notice info merge-confirm"
          onSubmit={(e) => {
            e.preventDefault();
            save();
          }}
        >
          <span>Save these changes before merging:</span>
          <input
            value={message}
            onChange={(e) => setMessage(e.target.value)}
            placeholder={task.title}
            title="Short description of the changes"
          />
          <button type="submit" disabled={blocked}>
            {busy ? "Saving…" : "Save changes"}
          </button>
        </form>
      )}
      {review?.truncated && (
        <div className="notice warn">
          This change set is too large to show completely. The review stops at 1 MiB; use a terminal to inspect the rest.
        </div>
      )}
      {review?.patch && (
        <div className="review-scroll">
          <Diff text={review.patch} limit={1024 * 1024} />
        </div>
      )}
      {review && !review.patch && <div className="empty muted">No changes from the starting commit.</div>}
    </section>
  );
}
