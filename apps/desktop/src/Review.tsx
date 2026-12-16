import { useCallback, useEffect, useState } from "react";
import { api, Task, WorkspaceMerge, WorkspaceReview } from "./api";
import { Diff } from "./Diff";

export function Review({ task, onMerged }: { task: Task; onMerged: () => void }) {
  const [review, setReview] = useState<WorkspaceReview | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [confirming, setConfirming] = useState(false);
  const [merging, setMerging] = useState(false);
  const [mergeError, setMergeError] = useState<string | null>(null);
  const [mergeResult, setMergeResult] = useState<WorkspaceMerge | null>(null);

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

  useEffect(() => {
    load();
  }, [load]);

  const merge = async () => {
    setMerging(true);
    setMergeError(null);
    try {
      const result = await api.mergeWorktree(task.id);
      setMergeResult(result);
      setConfirming(false);
      onMerged();
      await load();
    } catch (e) {
      setMergeError(String(e));
    } finally {
      setMerging(false);
    }
  };

  const mergeDisabled =
    loading || merging || !review || review.has_uncommitted_changes || !task.target_branch || task.status === "done";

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
          <button className="ghost small-btn" onClick={load} disabled={loading || merging}>
            {loading ? "Loading…" : "Refresh"}
          </button>
          <button
            className="small-btn"
            onClick={() => {
              setMergeError(null);
              setConfirming(true);
            }}
            disabled={mergeDisabled}
            title={
              task.target_branch
                ? `Merge ${review?.branch ?? "this task"} into ${task.target_branch}`
                : "This older worktree has no saved destination branch"
            }
          >
            Merge into {task.target_branch ?? "original branch"}
          </button>
        </div>
      </div>
      {error && <div className="notice error">{error}</div>}
      {task.status === "done" && !mergeResult && (
        <div className="notice info">This task is marked done. Start or resume an agent session before merging more work.</div>
      )}
      {!task.target_branch && !error && (
        <div className="notice info">This older worktree has no saved destination branch, so automatic merge is unavailable.</div>
      )}
      {review?.has_uncommitted_changes && task.status !== "done" && (
        <div className="notice info">
          Commit or stash this task&apos;s uncommitted changes in a terminal, then click Refresh. Merge will not stage or
          commit them for you.
        </div>
      )}
      {confirming && review && task.target_branch && (
        <div className="notice info merge-confirm">
          <span>
            Merge <strong>{review.branch}</strong> into <strong>{task.target_branch}</strong>? Both checkouts must be clean.
            The task branch and worktree will be kept.
          </span>
          <button onClick={merge} disabled={merging}>
            {merging ? "Merging…" : "Confirm merge"}
          </button>
          <button className="ghost" onClick={() => setConfirming(false)} disabled={merging}>
            Cancel
          </button>
        </div>
      )}
      {mergeError && <div className="notice error">{mergeError}</div>}
      {mergeResult && (
        <div className="notice info">
          {mergeResult.merged ? "Merged" : "Already merged"} into {mergeResult.target_branch} at{" "}
          {mergeResult.target_commit.slice(0, 7)}. The task branch and worktree were kept.
        </div>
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
