import { lazy, Suspense, useCallback, useEffect, useMemo, useState } from "react";
import {
  api,
  defaultMode,
  Endpoint,
  Preset,
  PRESETS,
  ProviderId,
  providerChoices,
  providerKey,
  providerLabel,
  providerProfile,
  Session,
  Task,
  TERMINAL_PRESETS,
} from "./api";
import { Chat } from "./Chat";
import { Review } from "./Review";
import { Compare, Subtasks } from "./Team";
import { addTerm, closeTerm, useTerms } from "./terminals";
// xterm.js is large; load it only when a terminal is opened.
const TerminalPane = lazy(() => import("./Terminal").then((m) => ({ default: m.TerminalPane })));

type Tab = { kind: "session"; id: string } | { kind: "term"; key: string } | { kind: "review" } | { kind: "team" } | { kind: "launcher" };

/** A task: its sessions and terminals (one tab each), a launcher, and the active pane. */
export function TaskView(props: {
  task: Task;
  /** Attempts or subtasks of this task. */
  subtasks: Task[];
  /** Tasks whose agent is paused until the user answers. */
  waiting: string[];
  onOpenTask: (id: string) => void;
  cwd: string;
  endpoints: Endpoint[];
  onError: (msg: string) => void;
  onTaskChanged: () => void;
  /** A session to show, e.g. opened from the approvals inbox. */
  focus: string | null;
}) {
  const { task, subtasks, waiting, onOpenTask, cwd, endpoints, onError, onTaskChanged, focus } = props;
  const [sessions, setSessions] = useState<Session[]>([]);
  const terms = useTerms(task.id);
  const [tab, setTab] = useState<Tab>({ kind: task.kind === "race" ? "team" : "launcher" });

  const refresh = useCallback(
    async (select?: string) => {
      try {
        const list = await api.listSessions(task.id);
        setSessions(list);
        setTab((cur) => {
          if (select) return { kind: "session", id: select };
          if (cur.kind === "session" && list.some((s) => s.id === cur.id)) return cur;
          if (cur.kind !== "launcher" || list.length === 0) return cur;
          return { kind: "session", id: list[list.length - 1].id };
        });
      } catch (e) {
        onError(String(e));
      }
    },
    [task.id, onError],
  );

  useEffect(() => {
    refresh(focus ?? undefined);
  }, [refresh, focus]);

  const settled = useCallback(() => {
    refresh();
    onTaskChanged();
  }, [refresh, onTaskChanged]);

  const openTerminal = (preset: string) => {
    const label = TERMINAL_PRESETS.find((p) => p.value === preset)?.label ?? preset;
    // Worktree tasks work in their own checkout, created by the first session.
    const termCwd = task.isolation === "worktree" ? sessions[sessions.length - 1]?.cwd : cwd;
    if (!termCwd) {
      onError("Start a session first: this task's git worktree is created by its first session.");
      return;
    }
    const key = addTerm({ taskId: task.id, preset, label, cwd: termCwd });
    setTab({ kind: "term", key });
  };

  const closeTerminal = (key: string) => {
    closeTerm(key);
    setTab((cur) => (cur.kind === "term" && cur.key === key ? { kind: "launcher" } : cur));
  };

  const proposals = subtasks.filter((t) => t.status === "draft").length;
  const activeTerm = tab.kind === "term" ? terms.find((t) => t.key === tab.key) : undefined;

  return (
    <div className="task-view">
      <header className="task-header">
        <div>
          <h2>{task.title}</h2>
          {task.prompt && <div className="muted small prompt">{task.prompt}</div>}
        </div>
        <span className={`badge ${task.status}`}>{task.status.replace("_", " ")}</span>
      </header>

      <div className="tabs">
        {sessions.map((s, i) => (
          <button
            key={s.id}
            className={`tab ${tab.kind === "session" && tab.id === s.id ? "active" : ""}`}
            onClick={() => setTab({ kind: "session", id: s.id })}
            title={`${providerLabel(s.provider)} · ${s.status}`}
          >
            <span className={`dot ${s.live ? "live" : s.status}`} />
            {providerLabel(s.provider)} #{i + 1}
            {s.model ? ` · ${s.model}` : ""}
          </button>
        ))}
        {terms.map((t) => (
          <span key={t.key} className={`tab term ${tab.kind === "term" && tab.key === t.key ? "active" : ""}`}>
            <button className="tab-label" onClick={() => setTab({ kind: "term", key: t.key })} title="Raw terminal: unmanaged">
              <span className={`dot ${t.exited ? "finished" : "live"}`} />⌨ {t.label}
            </button>
            <button className="tab-close" title="Close terminal" onClick={() => closeTerminal(t.key)}>
              ×
            </button>
          </span>
        ))}
        {task.isolation === "worktree" && (
          <button
            className={`tab ${tab.kind === "review" ? "active" : ""}`}
            onClick={() => setTab({ kind: "review" })}
          >
            Changes
          </button>
        )}
        {task.kind !== "single" && (
          <button className={`tab ${tab.kind === "team" ? "active" : ""}`} onClick={() => setTab({ kind: "team" })}>
            {task.kind === "race" ? "Attempts" : "Team"}
            {task.kind === "lead" && proposals > 0 && <span className="count">{proposals}</span>}
          </button>
        )}
        {task.kind !== "race" && <button
          className={`tab add ${tab.kind === "launcher" ? "active" : ""}`}
          onClick={() => setTab({ kind: "launcher" })}
          title="New session or terminal"
        >
          +
        </button>}
      </div>

      {activeTerm && (
        <div key={activeTerm.key} className="pane">
          <div className="notice info small">
            Unmanaged terminal: Omni-Code cannot track usage or enforce permissions here.
          </div>
          <Suspense fallback={<div className="muted small">Loading terminal…</div>}>
            <TerminalPane term={activeTerm} />
          </Suspense>
        </div>
      )}

      {tab.kind === "launcher" && (
        <Launcher
          task={task}
          endpoints={endpoints}
          onError={onError}
          onStarted={(id) => {
            refresh(id);
            onTaskChanged();
          }}
          onTerminal={openTerminal}
        />
      )}
      {tab.kind === "session" && (
        <Chat
          key={tab.id}
          sessionId={tab.id}
          session={sessions.find((s) => s.id === tab.id)}
          endpoints={endpoints}
          onError={onError}
          onSettled={settled}
          onSwitched={(id) => {
            refresh(id);
            onTaskChanged();
          }}
        />
      )}
      {tab.kind === "team" &&
        (task.kind === "race" ? (
          <Compare
            task={task}
            subtasks={subtasks}
            waiting={waiting}
            endpoints={endpoints}
            onError={onError}
            onChanged={onTaskChanged}
            onOpen={onOpenTask}
            onSession={(id) => refresh(id)}
          />
        ) : (
          <Subtasks
            task={task}
            subtasks={subtasks}
            waiting={waiting}
            endpoints={endpoints}
            onError={onError}
            onChanged={onTaskChanged}
            onOpen={onOpenTask}
          />
        ))}
      {tab.kind === "review" && (
        <Review
          task={task}
          sessionId={sessions[sessions.length - 1]?.id ?? null}
          live={sessions.some((s) => s.live)}
          onEnd={async () => {
            await api.endTaskSessions(task.id);
            return null;
          }}
          onChanged={settled}
          onAsked={(id) => setTab({ kind: "session", id })}
        />
      )}
    </div>
  );
}

function Launcher(props: {
  task: Task;
  endpoints: Endpoint[];
  onError: (msg: string) => void;
  onStarted: (sessionId: string) => void;
  onTerminal: (preset: string) => void;
}) {
  const { task, endpoints, onError } = props;
  const choices = useMemo(() => providerChoices(endpoints), [endpoints]);
  const [provider, setProvider] = useState<ProviderId | null>(task.provider);
  const key = provider ? providerKey(provider) : "";
  const profile = provider ? providerProfile(provider, endpoints) : { models: [], modes: PRESETS };
  const [model, setModel] = useState("");
  const [preset, setPreset] = useState<Preset>("ask");
  /** null: not picked by hand, so the project's usual choice applies. */
  const [picked, setPicked] = useState<string | null>(null);
  const mode = picked ?? defaultMode(profile.modes, preset);
  const [launching, setLaunching] = useState(false);
  const [terminal, setTerminal] = useState("shell");

  useEffect(() => {
    api
      .projectPolicy(task.project_id)
      .then((p) => setPreset(p.preset))
      .catch((e) => onError(String(e)));
  }, [task.project_id, onError]);

  const pick = (key: string) => {
    const p = choices.find((c) => providerKey(c) === key);
    setProvider(p ?? null);
    setModel("");
    setPicked(null);
  };

  const start = async () => {
    setLaunching(true);
    try {
      const s = await api.startSession({ taskId: task.id, provider, model, permissionMode: mode });
      props.onStarted(s.id);
    } catch (e) {
      onError(String(e));
    } finally {
      setLaunching(false);
    }
  };

  const hint = profile.modes.find((m) => m.value === mode)?.hint;
  return (
    <div className="launcher">
      <h3>Start an agent</h3>
      <div className="muted small">
        Runs in {task.isolation === "worktree" ? "a git worktree" : "the project folder"} with the task prompt.
      </div>
      <div className="row">
        <select value={key} onChange={(e) => pick(e.target.value)} title="Agent">
          <option value="">{providerLabel(null)}</option>
          {choices.map((c) => (
            <option key={providerKey(c)} value={providerKey(c)}>
              {providerLabel(c)}
            </option>
          ))}
        </select>
        {provider && (
          <input
            list={`models-${key}`}
            placeholder={`Model (default${provider.kind === "open_ai_compat" && profile.models[0] ? `: ${profile.models[0]}` : ""})`}
            value={model}
            onChange={(e) => setModel(e.target.value)}
            title="Model id: pick a suggestion or type any id"
          />
        )}
        <datalist id={`models-${key}`}>
          {profile.models.map((m) => (
            <option key={m} value={m} />
          ))}
        </datalist>
        <select value={mode} onChange={(e) => setPicked(e.target.value)} title={hint}>
          {profile.modes.map((m) => (
            <option key={m.value} value={m.value}>
              {m.label}
            </option>
          ))}
        </select>
        <button onClick={start} disabled={launching}>
          {launching ? "Starting…" : "Start agent"}
        </button>
      </div>
      {!provider && (
        <div className="muted small">Uses this project&apos;s agent settings and skips agents that are at their limit.</div>
      )}
      {hint && <div className="muted small">{hint}</div>}

      <h3>Or open a terminal</h3>
      <div className="muted small">Runs a shell or an agent CLI raw, exactly as in your own terminal.</div>
      <div className="row">
        <select value={terminal} onChange={(e) => setTerminal(e.target.value)}>
          {TERMINAL_PRESETS.map((p) => (
            <option key={p.value} value={p.value}>
              {p.label}
            </option>
          ))}
        </select>
        <button className="ghost" onClick={() => props.onTerminal(terminal)}>
          Open terminal
        </button>
      </div>
    </div>
  );
}
