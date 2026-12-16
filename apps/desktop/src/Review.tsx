import { useCallback, useEffect, useState } from "react";
import { api, WorkspaceReview } from "./api";
import { Diff } from "./Diff";

export function Review({ taskId }: { taskId: string }) {
  const [review, setReview] = useState<WorkspaceReview | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);

  const load = useCallback(async () => {
    setLoading(true);
    setError(null);
    try {
      setReview(await api.reviewWorktree(taskId));
    } catch (e) {
      setReview(null);
      setError(String(e));
    } finally {
      setLoading(false);
    }
  }, [taskId]);

  useEffect(() => {
    load();
  }, [load]);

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
        <button className="ghost small-btn" onClick={load} disabled={loading}>
          {loading ? "Loading…" : "Refresh"}
        </button>
      </div>
      {error && <div className="notice error">{error}</div>}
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
