import { useCallback, useEffect, useState } from "react";
import {
  api,
  Endpoint,
  Preset,
  PRESETS,
  ProviderId,
  providerChoices,
  providerKey,
  providerLabel,
  SubtaskReport,
  Task,
} from "./api";
import { Diff } from "./Diff";

interface Props {
  task: Task;
  /** The attempts or subtasks as last seen; a change reloads the reports. */
  subtasks: Task[];
  /** Tasks whose agent is paused until the user answers. */
  waiting: string[];
  endpoints: Endpoint[];
  onError: (msg: string) => void;
  onChanged: () => void;
  onOpen: (taskId: string) => void;
}

/** Loads the reports of a task's subtasks, again after each change of their status. */
function useReports({ task, subtasks, onError, onChanged }: Props) {
  const [reports, setReports] = useState<SubtaskReport[] | null>(null);
  const [busy, setBusy] = useState(false);
  const version = subtasks.map((t) => `${t.id}:${t.status}:${t.updated_at}`).join();

  const load = useCallback(async () => {
    try {
      setReports(await api.subtaskReports(task.id));
    } catch (e) {
      onError(String(e));
    }
  }, [task.id, onError]);

  useEffect(() => {
    load();
  }, [load, version]);

  const run = async (action: () => Promise<unknown>) => {
    setBusy(true);
    try {
      await action();
    } catch (e) {
      onError(String(e));
    } finally {
      await load();
      setBusy(false);
      onChanged();
    }
  };
  return { reports, busy, run };
}

function state(r: SubtaskReport, waiting: string[]): string {
  switch (r.task.status) {
    case "draft":
      return "Not started";
    case "running":
      return waiting.includes(r.task.id) ? "Waiting for your permission" : "Working…";
    case "done":
      return "Combined";
    case "cancelled":
      return "Discarded";
    default:
      return r.finished ? "Finished" : "Needs your attention";
  }
}

function Result({ report }: { report: SubtaskReport }) {
  const [patch, setPatch] = useState<string | null>(null);
  const { files, added, removed, summary, task } = report;
  return (
    <>
      {files.length > 0 ? (
        <details
          onToggle={(e) => {
            if (!e.currentTarget.open || patch !== null) return;
            api.reviewWorktree(task.id).then(
              (r) => setPatch(r.patch),
              (err) => setPatch(String(err)),
            );
          }}
        >
          <summary className="small">
            {files.length === 1 ? files[0] : `${files.length} files changed`} · {added} {added === 1 ? "line" : "lines"} added,{" "}
            {removed} removed
          </summary>
          {patch !== null && <Diff text={patch} limit={200000} />}
        </details>
      ) : (
        task.status === "awaiting_review" && <div className="muted small">No files changed.</div>
      )}
      {summary && <div className="team-summary">{summary}</div>}
    </>
  );
}

/** The attempts of several agents at one task; the user keeps one. */
export function Compare(props: Props & { onSession: (id: string) => void }) {
  const { task, endpoints, onError, onOpen } = props;
  const { reports, busy, run } = useReports(props);
  const choices = providerChoices(endpoints);
  const [judge, setJudge] = useState(providerKey(choices[0]));
  const [confirming, setConfirming] = useState<string | null>(null);
  const [conflict, setConflict] = useState<string | null>(null);
  if (!reports) return null;

  const running = reports.some((r) => r.task.status === "running");
  const kept = reports.find((r) => r.task.status === "done");
  const open = reports.filter((r) => r.task.status === "awaiting_review" || r.task.status === "failed");

  const keep = (r: SubtaskReport) =>
    run(async () => {
      setConfirming(null);
      await api.endTaskSessions(r.task.id);
      await api.commitWorktree(r.task.id, task.title);
      const merge = await api.mergeWorktree(r.task.id);
      setConflict(merge.conflicts.length > 0 ? r.task.id : null);
    });

  const discardRest = () =>
    run(async () => {
      setConfirming(null);
      for (const r of open) {
        await api.endTaskSessions(r.task.id);
        await api.discardWorktree(r.task.id);
      }
    });

  const compare = () => {
    const provider = choices.find((c) => providerKey(c) === judge);
    if (!provider) return;
    api.judgeRace(task.id, provider).then(
      (s) => props.onSession(s.id),
      (e) => onError(String(e)),
    );
  };

  return (
    <div className="pane team">
      <div className="muted small">
        Each agent works on this task in its own separate copy. Keep the result you like best; your project does not
        change before that.
      </div>
      {conflict && (
        <div className="notice warn">
          Nothing was added: your project has newer changes in the same places.{" "}
          <button className="small-btn" onClick={() => onOpen(conflict)}>
            Open this attempt
          </button>{" "}
          and use Changes to have its agent combine them.
        </div>
      )}
      {reports.map((r, i) => (
        <div className="card team-item" key={r.task.id}>
          <div className="team-head">
            <strong>
              Attempt {i + 1} · {providerLabel(r.provider)}
            </strong>
            <span className={`badge ${r.task.status}`}>{r.task.status === "done" ? "Kept" : state(r, props.waiting)}</span>
          </div>
          <Result report={r} />
          <div className="row">
            <button className="ghost small-btn" onClick={() => onOpen(r.task.id)}>
              Open chat
            </button>
            {!kept && r.task.status === "awaiting_review" && r.files.length > 0 && (
              <button className="small-btn" disabled={busy} onClick={() => setConfirming(r.task.id)}>
                Keep this one…
              </button>
            )}
          </div>
          {confirming === r.task.id && (
            <div className="notice info merge-confirm">
              <span>Add attempt {i + 1} to your project? The other attempts stay until you delete them.</span>
              <button disabled={busy} onClick={() => keep(r)}>
                Add to my project
              </button>
              <button className="ghost" onClick={() => setConfirming(null)}>
                Cancel
              </button>
            </div>
          )}
        </div>
      ))}
      {kept && open.length > 0 && (
        <div className="notice info merge-confirm">
          <span>
            {confirming === "rest"
              ? "Permanently delete the attempts you did not keep? This cannot be undone."
              : "You have kept one attempt. The others still take up space."}
          </span>
          <button disabled={busy} onClick={() => (confirming === "rest" ? discardRest() : setConfirming("rest"))}>
            {confirming === "rest" ? "Delete them" : "Delete the others…"}
          </button>
          {confirming === "rest" && (
            <button className="ghost" onClick={() => setConfirming(null)}>
              Cancel
            </button>
          )}
        </div>
      )}
      {!kept && !running && open.length > 1 && (
        <div className="row">
          <span className="muted small">Not sure? Ask an agent to compare them. This uses some of its limit:</span>
          <select value={judge} aria-label="Agent that compares" onChange={(e) => setJudge(e.target.value)}>
            {choices.map((c) => (
              <option key={providerKey(c)} value={providerKey(c)}>
                {providerLabel(c)}
              </option>
            ))}
          </select>
          <button className="ghost" onClick={compare}>
            Compare
          </button>
        </div>
      )}
    </div>
  );
}

/** What a lead agent wants to hand out, and what became of it. */
export function Subtasks(props: Props) {
  const { task, endpoints, onError, onOpen } = props;
  const { reports, busy, run } = useReports(props);
  const choices = providerChoices(endpoints);
  /** Agents changed by the user, by subtask. */
  const [picked, setPicked] = useState<Record<string, string>>({});
  const [mode, setMode] = useState<Preset>("ask");

  useEffect(() => {
    api
      .projectPolicy(task.project_id)
      .then((p) => setMode(p.preset))
      .catch((e) => onError(String(e)));
  }, [task.project_id, onError]);

  if (!reports) return null;
  const proposed = reports.filter((r) => r.task.status === "draft");
  const started = reports.filter((r) => r.task.status !== "draft");
  const stopped = started.filter((r) => r.task.status === "awaiting_review" || r.task.status === "failed");
  const running = started.some((r) => r.task.status === "running");
  const agentOf = (t: Task): string => picked[t.id] ?? (t.provider ? providerKey(t.provider) : "");
  const chosen = (t: Task): ProviderId | null => choices.find((c) => providerKey(c) === agentOf(t)) ?? null;

  return (
    <div className="pane team">
      <div className="muted small">
        The lead agent can suggest parts of the work for other agents. Nothing starts until you say so. Finished parts
        are combined in the lead&apos;s separate copy; your project does not change until you merge it under Changes.
      </div>
      {reports.length === 0 && (
        <div className="empty muted">No suggestions yet. Start the lead agent; it decides whether to split the work.</div>
      )}
      {proposed.length > 0 && (
        <div className="card team-item">
          <strong>Suggested by the lead agent</strong>
          {proposed.map(({ task: t }) => (
            <div className="team-proposal" key={t.id}>
              <details>
                <summary>{t.title}</summary>
                <div className="team-summary">{t.prompt}</div>
              </details>
              <div className="row">
                <select
                  value={agentOf(t)}
                  aria-label={`Agent for ${t.title}`}
                  onChange={(e) => setPicked({ ...picked, [t.id]: e.target.value })}
                >
                  <option value="">{providerLabel(null)}</option>
                  {choices.map((c) => (
                    <option key={providerKey(c)} value={providerKey(c)}>
                      {providerLabel(c)}
                    </option>
                  ))}
                </select>
                <button className="ghost small-btn" disabled={busy} onClick={() => run(() => api.removeSubtask(t.id))}>
                  Remove
                </button>
              </div>
            </div>
          ))}
          <div className="row">
            <select value={mode} aria-label="Permissions" onChange={(e) => setMode(e.target.value as Preset)}>
              {PRESETS.map((p) => (
                <option key={p.value} value={p.value} title={p.hint}>
                  {p.label}
                </option>
              ))}
            </select>
            <button
              disabled={busy}
              onClick={() =>
                run(() =>
                  api.startSubtasks(
                    task.id,
                    proposed.map(({ task: t }) => ({ id: t.id, provider: chosen(t) })),
                    mode,
                  ),
                )
              }
            >
              {busy ? "Starting…" : proposed.length === 1 ? "Start 1 agent" : `Start ${proposed.length} agents`}
            </button>
          </div>
          <div className="muted small">
            {PRESETS.find((p) => p.value === mode)?.hint}. Every agent uses some of its own limit.
          </div>
        </div>
      )}
      {started.map((r) => (
        <div className="card team-item" key={r.task.id}>
          <div className="team-head">
            <strong>
              {r.task.title} · {providerLabel(r.provider)}
            </strong>
            <span className={`badge ${r.task.status}`}>{state(r, props.waiting)}</span>
          </div>
          <Result report={r} />
          <div className="row">
            <button className="ghost small-btn" onClick={() => onOpen(r.task.id)}>
              Open chat
            </button>
          </div>
        </div>
      ))}
      {stopped.length > 0 && !running && (
        <div className="notice info merge-confirm">
          <span>
            {stopped.every((r) => r.finished)
              ? "These parts are finished but not combined yet."
              : "Some parts did not finish. Open their chat to continue them, or go on with what is there."}
          </span>
          <button disabled={busy} onClick={() => run(() => api.handInSubtasks(task.id))}>
            Combine and tell the lead
          </button>
        </div>
      )}
    </div>
  );
}
