import { lazy, Suspense, useCallback, useEffect, useMemo, useState } from "react";
import {
  api,
  Endpoint,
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
// xterm.js is large; load it only when a terminal is opened.
const TerminalPane = lazy(() => import("./Terminal").then((m) => ({ default: m.TerminalPane })));

interface Term {
  key: string;
  preset: string;
  label: string;
  cwd: string;
  exited: boolean;
}

type Tab = { kind: "session"; id: string } | { kind: "term"; key: string } | { kind: "review" } | { kind: "launcher" };

/** A task: its sessions and terminals (one tab each), a launcher, and the active pane. */
export function TaskView(props: {
  task: Task;
  cwd: string;
  endpoints: Endpoint[];
  onError: (msg: string) => void;
  onTaskChanged: () => void;
}) {
  const { task, cwd, endpoints, onError, onTaskChanged } = props;
  const [sessions, setSessions] = useState<Session[]>([]);
  const [terms, setTerms] = useState<Term[]>([]);
  const [tab, setTab] = useState<Tab>({ kind: "launcher" });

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
    refresh();
  }, [refresh]);

  const settled = useCallback(() => {
    refresh();
    onTaskChanged();
  }, [refresh, onTaskChanged]);

  const openTerminal = (preset: string) => {
    const key = `t${Date.now()}`;
    const label = TERMINAL_PRESETS.find((p) => p.value === preset)?.label ?? preset;
    // Worktree tasks work in their own checkout, created by the first session.
    const termCwd = task.isolation === "worktree" ? sessions[sessions.length - 1]?.cwd : cwd;
    if (!termCwd) {
      onError("Start a session first: this task's git worktree is created by its first session.");
      return;
    }
    setTerms((ts) => [...ts, { key, preset, label, cwd: termCwd, exited: false }]);
    setTab({ kind: "term", key });
  };

  const closeTerminal = (key: string) => {
    setTerms((ts) => ts.filter((t) => t.key !== key));
    setTab((cur) => (cur.kind === "term" && cur.key === key ? { kind: "launcher" } : cur));
  };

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
        <button
          className={`tab add ${tab.kind === "launcher" ? "active" : ""}`}
          onClick={() => setTab({ kind: "launcher" })}
          title="New session or terminal"
        >
          +
        </button>
      </div>

      {/* Terminals stay mounted while hidden so their programs keep running. */}
      {terms.map((t) => (
        <div key={t.key} className="pane" hidden={!(tab.kind === "term" && tab.key === t.key)}>
          <div className="notice info small">
            Unmanaged terminal: Omni-Code cannot track usage or enforce permissions here.
          </div>
          <Suspense fallback={<div className="muted small">Loading terminal…</div>}>
            <TerminalPane
              cwd={t.cwd}
              preset={t.preset}
              onExit={() => setTerms((ts) => ts.map((x) => (x.key === t.key ? { ...x, exited: true } : x)))}
            />
          </Suspense>
        </div>
      ))}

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
      {tab.kind === "session" && <Chat key={tab.id} sessionId={tab.id} onError={onError} onSettled={settled} />}
      {tab.kind === "review" && <Review task={task} onMerged={onTaskChanged} />}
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
  const [provider, setProvider] = useState<ProviderId>(task.provider ?? { kind: "claude_code" });
  const profile = providerProfile(provider, endpoints);
  const [model, setModel] = useState("");
  const [mode, setMode] = useState(profile.defaultMode);
  const [launching, setLaunching] = useState(false);
  const [preset, setPreset] = useState("shell");

  const pick = (key: string) => {
    const p = choices.find((c) => providerKey(c) === key);
    if (!p) return;
    setProvider(p);
    setModel("");
    setMode(providerProfile(p, endpoints).defaultMode);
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
        <select value={providerKey(provider)} onChange={(e) => pick(e.target.value)} title="Provider">
          {choices.map((c) => (
            <option key={providerKey(c)} value={providerKey(c)}>
              {providerLabel(c)}
            </option>
          ))}
        </select>
        <input
          list={`models-${providerKey(provider)}`}
          placeholder={profile.models[0] ? `Model (default${provider.kind === "open_ai_compat" ? `: ${profile.models[0]}` : ""})` : "Model (default)"}
          value={model}
          onChange={(e) => setModel(e.target.value)}
          title="Model id: pick a suggestion or type any id"
        />
        <datalist id={`models-${providerKey(provider)}`}>
          {profile.models.map((m) => (
            <option key={m} value={m} />
          ))}
        </datalist>
        <select value={mode} onChange={(e) => setMode(e.target.value)} title={hint}>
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
      {hint && <div className="muted small">{hint}</div>}

      <h3>Or open a terminal</h3>
      <div className="muted small">Runs a shell or an agent CLI raw, exactly as in your own terminal.</div>
      <div className="row">
        <select value={preset} onChange={(e) => setPreset(e.target.value)}>
          {TERMINAL_PRESETS.map((p) => (
            <option key={p.value} value={p.value}>
              {p.label}
            </option>
          ))}
        </select>
        <button className="ghost" onClick={() => props.onTerminal(preset)}>
          Open terminal
        </button>
      </div>
    </div>
  );
}
