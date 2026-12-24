import { useCallback, useEffect, useState } from "react";
import { open } from "@tauri-apps/plugin-dialog";
import {
  api,
  AppInfo,
  Detection,
  Endpoint,
  EndpointView,
  Isolation,
  PendingApproval,
  Project,
  ProviderId,
  providerChoices,
  providerKey,
  providerLabel,
  Task,
} from "./api";
import { Approvals } from "./Approvals";
import { Memory } from "./Memory";
import { Permissions } from "./Permissions";
import { RoutingForm } from "./RoutingForm";
import { Settings } from "./Settings";
import { TaskView } from "./TaskView";
import { closeTermsOf } from "./terminals";
import { Usage } from "./Usage";
import "./App.css";

function errText(e: unknown): string {
  return typeof e === "string" ? e : e instanceof Error ? e.message : JSON.stringify(e);
}

/** A chat to open in a project view. */
interface Focus {
  projectId: string;
  taskId: string;
  sessionId: string;
}

export default function App() {
  const [info, setInfo] = useState<AppInfo | null>(null);
  const [providers, setProviders] = useState<Detection[]>([]);
  const [endpoints, setEndpoints] = useState<EndpointView[]>([]);
  const [detecting, setDetecting] = useState(false);
  const [view, setView] = useState<"project" | "settings" | "approvals" | "usage">("project");
  const [projects, setProjects] = useState<Project[]>([]);
  const [selected, setSelected] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [approvals, setApprovals] = useState<PendingApproval[]>([]);
  const [focus, setFocus] = useState<Focus | null>(null);

  const showError = useCallback((msg: string) => setError(msg), []);
  const guard = useCallback(async (fn: () => Promise<void>) => {
    try {
      setError(null);
      await fn();
    } catch (e) {
      setError(errText(e));
    }
  }, []);

  const refreshProjects = useCallback(
    () =>
      guard(async () => {
        const list = await api.listProjects();
        setProjects(list);
        setSelected((cur) => (cur && list.some((p) => p.id === cur) ? cur : list[0]?.id ?? null));
      }),
    [guard],
  );

  const refreshProviders = useCallback(async () => {
    try {
      setEndpoints(await api.listEndpoints());
    } catch (e) {
      setError(errText(e));
    }
    setDetecting(true);
    api
      .detectProviders()
      .then(setProviders)
      .catch(() => {})
      .finally(() => setDetecting(false));
  }, []);

  useEffect(() => {
    guard(async () => setInfo(await api.appInfo()));
    refreshProviders();
    refreshProjects();
  }, [guard, refreshProjects, refreshProviders]);

  useEffect(() => {
    let stop: (() => void) | undefined;
    let cancelled = false;
    api
      .watchApprovals(setApprovals)
      .then((s) => (cancelled ? s() : (stop = s)))
      .catch((e) => setError(errText(e)));
    return () => {
      cancelled = true;
      stop?.();
    };
  }, []);

  const openApproval = (p: PendingApproval) => {
    setFocus({ projectId: p.project_id, taskId: p.task_id, sessionId: p.session_id });
    setSelected(p.project_id);
    setView("project");
  };

  const addProject = () =>
    guard(async () => {
      const dir = await open({ directory: true, multiple: false, title: "Open project folder" });
      if (typeof dir !== "string") return;
      const p = await api.addProject(dir);
      await refreshProjects();
      setSelected(p.id);
    });

  const project = projects.find((p) => p.id === selected) ?? null;

  return (
    <div className="shell">
      <aside className="sidebar">
        <div className="brand">Omni-Code</div>
        <button className={`inbox ${view === "approvals" ? "active" : ""}`} onClick={() => setView("approvals")}>
          Approvals
          {approvals.length > 0 && <span className="count">{approvals.length}</span>}
        </button>
        <button className={`inbox ${view === "usage" ? "active" : ""}`} onClick={() => setView("usage")}>
          Usage
        </button>
        <div className="section-title">
          Projects
          <button className="icon" title="Add project folder" onClick={addProject}>
            +
          </button>
        </div>
        <ul className="projects">
          {projects.map((p) => (
            <li
              key={p.id}
              className={view === "project" && p.id === selected ? "active" : ""}
              onClick={() => {
                setFocus(null);
                setSelected(p.id);
                setView("project");
              }}
              title={p.root}
            >
              {p.name}
            </li>
          ))}
          {projects.length === 0 && <li className="muted">No projects yet</li>}
        </ul>
        <div className="section-title">
          Agents
          <button className="icon" title="Providers and API endpoints" onClick={() => setView("settings")}>
            ⚙
          </button>
        </div>
        <ul className="providers">
          {providers.map((d) => (
            <li key={providerKey(d.provider)} title={d.error ?? d.target} onClick={() => setView("settings")}>
              <span className={`dot ${d.installed && d.signed_in !== false ? "live" : "errored"}`} />
              {providerLabel(d.provider)}
              <span className="muted small">{!d.installed ? "not found" : d.signed_in === false ? "not signed in" : d.version}</span>
            </li>
          ))}
        </ul>
        <footer className="muted small">
          {info ? `v${info.version} · schema ${info.schema_version}` : "…"}
        </footer>
      </aside>

      <main className="main">
        {error && (
          <div className="error" onClick={() => setError(null)} title="Click to dismiss">
            {error}
          </div>
        )}
        {view === "approvals" ? (
          <Approvals pending={approvals} onOpen={openApproval} onError={showError} />
        ) : view === "usage" ? (
          <Usage onError={showError} />
        ) : view === "settings" ? (
          <Settings
            detections={providers}
            endpoints={endpoints}
            detecting={detecting}
            onRefresh={refreshProviders}
            onError={showError}
          />
        ) : project ? (
          <ProjectView
            key={project.id}
            project={project}
            endpoints={endpoints}
            onError={showError}
            focus={focus?.projectId === project.id ? focus : null}
            onRemove={() =>
              guard(async () => {
                const tasks = await api.listTasks(project.id);
                await api.removeProject(project.id);
                closeTermsOf(tasks.map((t) => t.id));
                await refreshProjects();
              })
            }
          />
        ) : (
          <div className="empty">
            <h2>Add a project to get started</h2>
            <p className="muted">Pick a folder (usually a git repo). Agents will work inside it.</p>
            <button onClick={addProject}>Open folder…</button>
          </div>
        )}
      </main>
    </div>
  );
}

function ProjectView(props: {
  project: Project;
  endpoints: Endpoint[];
  onError: (msg: string) => void;
  onRemove: () => void;
  focus: Focus | null;
}) {
  const { project, endpoints, onError, onRemove, focus } = props;
  const [tasks, setTasks] = useState<Task[]>([]);
  const [selected, setSelected] = useState<string | null>(focus?.taskId ?? null);
  const [panel, setPanel] = useState<"agents" | "memory" | "permissions" | null>(null);
  const closePanel = () => setPanel(null);
  const [composing, setComposing] = useState(false);

  const refreshTasks = useCallback(async () => {
    try {
      setTasks(await api.listTasks(project.id));
    } catch (e) {
      onError(errText(e));
    }
  }, [project.id, onError]);

  useEffect(() => {
    refreshTasks();
  }, [refreshTasks]);

  const task = tasks.find((t) => t.id === selected) ?? null;

  return (
    <div className="project">
      <header className="project-header">
        <div>
          <h1>{project.name}</h1>
          <div className="muted small">{project.root}</div>
        </div>
        <div className="row">
          <button
            className="ghost"
            onClick={() => setPanel((p) => (p === "agents" ? null : "agents"))}
            title="Which agents to use, and what happens at a usage limit"
          >
            Agents
          </button>
          <button
            className="ghost"
            onClick={() => setPanel((p) => (p === "memory" ? null : "memory"))}
            title="Notes that all agents of this project share"
          >
            Memory
          </button>
          <button
            className="ghost"
            onClick={() => setPanel((p) => (p === "permissions" ? null : "permissions"))}
            title="What agents may do without asking"
          >
            Permissions
          </button>
          <button className="ghost" onClick={onRemove} title="Remove from Omni-Code (files are untouched)">
            Remove
          </button>
        </div>
      </header>
      {panel === "agents" && (
        <RoutingForm projectId={project.id} endpoints={endpoints} onError={onError} onClose={closePanel} />
      )}
      {panel === "memory" && <Memory projectId={project.id} tasks={tasks} onError={onError} onClose={closePanel} />}
      {panel === "permissions" && <Permissions projectId={project.id} onError={onError} onClose={closePanel} />}

      <div className="project-body">
        <section className="task-column">
          <button className="new-task" onClick={() => setComposing((v) => !v)}>
            {composing ? "Cancel" : "+ New task"}
          </button>
          {composing && (
            <NewTaskForm
              projectId={project.id}
              endpoints={endpoints}
              onError={onError}
              onCreated={(t) => {
                setTasks((ts) => [t, ...ts]);
                setSelected(t.id);
                setComposing(false);
              }}
            />
          )}
          <ul className="tasks">
            {tasks.map((t) => (
              <li key={t.id} className={t.id === selected ? "active" : ""} onClick={() => setSelected(t.id)}>
                <div className="task-title">{t.title}</div>
                <div className="task-meta">
                  <span className={`badge ${t.status}`}>{t.status.replace("_", " ")}</span>
                  <span>{providerLabel(t.provider)}</span>
                  {t.isolation === "worktree" && <span>worktree</span>}
                </div>
              </li>
            ))}
            {tasks.length === 0 && !composing && <li className="muted plain">No tasks yet.</li>}
          </ul>
        </section>

        <section className="task-detail">
          {task ? (
            <TaskView
              key={task.id}
              task={task}
              cwd={project.root}
              endpoints={endpoints}
              onError={onError}
              onTaskChanged={refreshTasks}
              focus={focus?.taskId === task.id ? focus.sessionId : null}
            />
          ) : (
            <div className="empty muted">Select or create a task.</div>
          )}
        </section>
      </div>
    </div>
  );
}

function NewTaskForm(props: {
  projectId: string;
  endpoints: Endpoint[];
  onCreated: (t: Task) => void;
  onError: (msg: string) => void;
}) {
  const [title, setTitle] = useState("");
  const [prompt, setPrompt] = useState("");
  const choices: ProviderId[] = providerChoices(props.endpoints);
  const [provider, setProvider] = useState("");
  const [isolation, setIsolation] = useState<Isolation>("in_place");

  const submit = async (e: React.FormEvent) => {
    e.preventDefault();
    try {
      props.onCreated(
        await api.createTask({
          project_id: props.projectId,
          title,
          prompt,
          provider: choices.find((c) => providerKey(c) === provider) ?? null,
          isolation,
        }),
      );
    } catch (err) {
      props.onError(errText(err));
    }
  };

  return (
    <form className="task-form" onSubmit={submit}>
      <input autoFocus placeholder="Task title" value={title} onChange={(e) => setTitle(e.target.value)} />
      <textarea
        placeholder="What should the agent do?"
        rows={4}
        value={prompt}
        onChange={(e) => setPrompt(e.target.value)}
      />
      <div className="row">
        <select value={provider} onChange={(e) => setProvider(e.target.value)} title="Default agent for this task">
          <option value="">{providerLabel(null)}</option>
          {choices.map((c) => (
            <option key={providerKey(c)} value={providerKey(c)}>
              {providerLabel(c)}
            </option>
          ))}
        </select>
        <select value={isolation} onChange={(e) => setIsolation(e.target.value as Isolation)}>
          <option value="in_place">In place</option>
          <option value="worktree">Git worktree</option>
        </select>
      </div>
      <button type="submit" disabled={!title.trim()}>
        Create task
      </button>
    </form>
  );
}
