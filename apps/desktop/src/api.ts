// Typed wrappers over Tauri commands. Shapes mirror omni-core (serde output).
import { Channel, invoke } from "@tauri-apps/api/core";

export type ProviderId =
  | { kind: "claude_code" }
  | { kind: "codex" }
  | { kind: "gemini" }
  | { kind: "kimi" }
  | { kind: "open_ai_compat"; endpoint: string }
  | { kind: "pty"; endpoint: string };

export type Isolation = "in_place" | "worktree";
export type TaskStatus = "draft" | "running" | "awaiting_review" | "done" | "failed" | "cancelled";

export interface Project {
  id: string;
  name: string;
  root: string;
  created_at: string;
}

/** race: subtasks are attempts to choose from. lead: its agent proposes subtasks. */
export type TaskKind = "single" | "race" | "lead";

export interface Task {
  id: string;
  project_id: string;
  parent_id: string | null;
  kind: TaskKind;
  title: string;
  prompt: string;
  provider: ProviderId | null;
  isolation: Isolation;
  status: TaskStatus;
  base_commit: string | null;
  target_branch: string | null;
  created_at: string;
  updated_at: string;
}

export interface AppInfo {
  version: string;
  db_path: string;
  schema_version: number;
}

export interface WorkspaceReview {
  branch: string;
  base_commit: string;
  patch: string;
  truncated: boolean;
  has_uncommitted_changes: boolean;
}

export interface WorkspaceMerge {
  source_branch: string;
  target_branch: string;
  target_commit: string;
  merged: boolean;
  /** Files changed differently on both sides; if any, nothing was merged. */
  conflicts: string[];
}

export interface NewTask {
  project_id: string;
  title: string;
  prompt: string;
  provider: ProviderId | null;
  isolation: Isolation;
  lead: boolean;
}

/** What became of one attempt or subtask. Mirrors omni_orchestrator::SubtaskReport. */
export interface SubtaskReport {
  task: Task;
  provider: ProviderId | null;
  /** Its last turn ended normally. */
  finished: boolean;
  summary: string | null;
  files: string[];
  added: number;
  removed: number;
}

export type SessionStatus = "starting" | "active" | "finished" | "errored";

export interface Session {
  id: string;
  task_id: string;
  provider: ProviderId;
  model: string | null;
  options: { permission_mode: string | null };
  cwd: string;
  status: SessionStatus;
  started_at: string;
  ended_at: string | null;
  /** Agent process currently running (from list_sessions). */
  live?: boolean;
}

export interface TokenUsage {
  input_tokens: number;
  output_tokens: number;
  cache_read_tokens: number;
  cache_write_tokens: number;
  cost_usd: number | null;
}

/** Mirrors omni_core::AgentEvent. */
export type AgentEvent =
  | { type: "started"; native_session_id: string | null; model: string | null }
  | { type: "user"; text: string }
  | { type: "text"; text: string; delta: boolean }
  | { type: "thinking"; text: string; delta: boolean }
  | { type: "tool_call"; call_id: string; name: string; input: unknown }
  | { type: "tool_result"; call_id: string; output: string; is_error: boolean }
  | { type: "file_edit"; path: string; diff: string | null }
  | { type: "approval_request"; request_id: string; kind: ApprovalKind; summary: string; command?: string; decided?: boolean }
  | { type: "approval_resolved"; request_id: string; approved: boolean }
  | ({ type: "usage" } & TokenUsage)
  | { type: "rate_limit"; message: string; resets_at: string | null }
  | { type: "switched_to"; session_id: string; provider: ProviderId }
  | { type: "done"; summary: string | null }
  | { type: "error"; message: string }
  | { type: "exited"; code: number | null };

export type ApprovalKind = "read" | "write_in_project" | "write_outside" | "shell" | "network" | "git_push" | "memory" | "other";

export type Preset = "ask" | "auto_edit" | "read_only" | "full_auto";
export type Decision = "allow" | "ask" | "deny";

/** Mirrors omni_policy::ProjectPolicy. */
export interface ProjectPolicy {
  preset: Preset;
  overrides: Partial<Record<ApprovalKind, Decision>>;
  allowed_commands: string[];
}

export const APPROVAL_LABEL: Record<ApprovalKind, string> = {
  read: "Read",
  write_in_project: "Edit project files",
  write_outside: "Write outside the project",
  shell: "Run command",
  network: "Use the internet",
  git_push: "Upload code (git push)",
  memory: "Save to project memory",
  other: "Other action",
};

/** A request waiting for the user, from any session. */
export interface PendingApproval {
  session_id: string;
  request_id: string;
  kind: ApprovalKind;
  summary: string;
  provider: ProviderId;
  task_id: string;
  task_title: string;
  project_id: string;
  project_name: string;
}

export interface Envelope {
  session_id: string;
  /** null for ephemeral streaming deltas */
  seq: number | null;
  event: AgentEvent;
}

export interface StreamBatch {
  reset: boolean;
  events: Envelope[];
}

export interface Detection {
  provider: ProviderId;
  installed: boolean;
  /** null if the provider offers no quick way to tell. */
  signed_in: boolean | null;
  version: string | null;
  target: string;
  error: string | null;
}

/** One rolling quota window, e.g. `five_hour`. `used` is a share: 0.4 = 40 %. */
export interface QuotaWindow {
  name: string;
  used: number;
  resets_at: string | null;
}

export interface UsageTotals {
  turns: number;
  input_tokens: number;
  output_tokens: number;
  cost_usd: number;
}

/** Mirrors omni_usage::ProviderUsage. */
export interface ProviderUsage {
  provider: ProviderId;
  /** Empty if the provider does not report its quota. */
  windows: QuotaWindow[];
  windows_at: string | null;
  limit: { message: string; since: string; until: string | null } | null;
  day: UsageTotals;
  week: UsageTotals;
  month: UsageTotals;
}

/** Mirrors omni_usage::Routing. */
export interface Routing {
  /** Providers that may be chosen automatically, best first. */
  order: ProviderId[];
  on_limit: "ask" | "switch";
  rules: { words: string[]; provider: ProviderId }[];
}

export type NoteKind = "decision" | "fact";

/** Something agents should know in later tasks. Mirrors omni_core::Note. */
export interface Note {
  id: string;
  project_id: string;
  kind: NoteKind;
  text: string;
  /** The agent that wrote it; null once the user wrote or edited it. */
  author: ProviderId | null;
  task_id: string | null;
  updated_at: string;
}

/** An OpenAI-compatible API endpoint; its key lives in the OS keyring. */
export interface Endpoint {
  name: string;
  base_url: string;
  models: string[];
}

export interface EndpointView extends Endpoint {
  has_key: boolean;
}

export type TermOutput = { kind: "data"; data: string } | { kind: "exit"; code: number | null };

export interface StartOptions {
  taskId: string;
  provider?: ProviderId | null;
  model?: string | null;
  permissionMode?: string | null;
}

export const api = {
  appInfo: () => invoke<AppInfo>("app_info"),
  listProjects: () => invoke<Project[]>("list_projects"),
  addProject: (root: string) => invoke<Project>("add_project", { root }),
  removeProject: (id: string) => invoke<void>("remove_project", { id }),
  listTasks: (projectId: string) => invoke<Task[]>("list_tasks", { projectId }),
  createTask: (task: NewTask) => invoke<Task>("create_task", { task }),
  reviewWorktree: (taskId: string) => invoke<WorkspaceReview>("review_worktree", { taskId }),
  mergeWorktree: (taskId: string) => invoke<WorkspaceMerge>("merge_worktree", { taskId }),

  /** Commits the task's work to its branch; null if there was nothing to save. */
  commitWorktree: (taskId: string, message: string) => invoke<string | null>("commit_worktree", { taskId, message }),
  discardWorktree: (taskId: string) => invoke<void>("discard_worktree", { taskId }),
  cleanUpWorktree: (taskId: string) => invoke<void>("clean_up_worktree", { taskId }),

  /** Creates the task and starts every agent at once. */
  startRace: (projectId: string, title: string, prompt: string, providers: ProviderId[], permissionMode: string) =>
    invoke<Task>("start_race", { projectId, title, prompt, providers, permissionMode }),
  subtaskReports: (taskId: string) => invoke<SubtaskReport[]>("subtask_reports", { taskId }),
  /** Has an agent compare the attempts; it can only read. */
  judgeRace: (taskId: string, provider: ProviderId) => invoke<Session>("judge_race", { taskId, provider }),
  startSubtasks: (leadId: string, subtasks: { id: string; provider: ProviderId | null }[], permissionMode: string) =>
    invoke<void>("start_subtasks", { leadId, subtasks, permissionMode }),
  handInSubtasks: (leadId: string) => invoke<void>("hand_in_subtasks", { leadId }),
  removeSubtask: (id: string) => invoke<void>("remove_subtask", { id }),

  detectProviders: () => invoke<Detection[]>("detect_providers"),
  listSessions: (taskId: string) => invoke<Session[]>("list_sessions", { taskId }),
  startSession: (o: StartOptions) =>
    invoke<Session>("start_session", {
      taskId: o.taskId,
      provider: o.provider ?? null,
      model: o.model ?? null,
      permissionMode: o.permissionMode ?? null,
    }),
  sendMessage: (sessionId: string, text: string) => invoke<void>("send_message", { sessionId, text }),
  interruptSession: (sessionId: string) => invoke<void>("interrupt_session", { sessionId }),
  stopSession: (sessionId: string) => invoke<void>("stop_session", { sessionId }),

  /** Ends every running agent of a task and waits until they are gone. */
  endTaskSessions: (taskId: string) => invoke<void>("end_task_sessions", { taskId }),

  approveRequest: (sessionId: string, requestId: string, approved: boolean) =>
    invoke<void>("approve_request", { sessionId, requestId, approved }),

  /** Streams every open request, now and after each change; returns a function that stops it. */
  watchApprovals: async (onChange: (list: PendingApproval[]) => void) => {
    const channel = new Channel<PendingApproval[]>();
    let active = true;
    channel.onmessage = (list) => {
      if (active) onChange(list);
    };
    const subscription = await invoke<number>("watch_approvals", { onChange: channel });
    return () => {
      active = false;
      invoke("detach_session", { subscription }).catch(() => {});
    };
  },
  projectPolicy: (id: string) => invoke<ProjectPolicy>("get_project_policy", { id }),
  saveProjectPolicy: (id: string, policy: ProjectPolicy) => invoke<void>("save_project_policy", { id, policy }),

  usageReport: () => invoke<ProviderUsage[]>("usage_report"),
  routing: (id: string) => invoke<Routing>("get_routing", { id }),
  saveRouting: (id: string, routing: Routing) => invoke<void>("save_routing", { id, routing }),
  /** Providers that could take over a session now, best first. */
  alternatives: (sessionId: string) => invoke<ProviderId[]>("alternatives", { sessionId }),
  /** Continues the session's task with another provider, in a new session. */
  continueWith: (sessionId: string, provider: ProviderId, permissionMode: string) =>
    invoke<Session>("continue_with", { sessionId, provider, permissionMode }),

  listNotes: (projectId: string) => invoke<Note[]>("list_notes", { projectId }),
  addNote: (projectId: string, kind: NoteKind, text: string) => invoke<Note>("add_note", { projectId, kind, text }),
  editNote: (id: string, kind: NoteKind, text: string) => invoke<void>("edit_note", { id, kind, text }),
  deleteNote: (id: string) => invoke<void>("delete_note", { id }),

  listEndpoints: () => invoke<EndpointView[]>("list_endpoints"),
  /** apiKey: undefined keeps the stored key, "" deletes it. */
  saveEndpoint: (endpoint: Endpoint, apiKey?: string) =>
    invoke<void>("save_endpoint", { endpoint, apiKey: apiKey ?? null }),
  removeEndpoint: (name: string) => invoke<void>("remove_endpoint", { name }),

  /** Opens a raw terminal running `preset` (shell or an agent CLI) in `cwd`. */
  openTerminal: (cwd: string, preset: string, cols: number, rows: number, onOutput: (o: TermOutput) => void) => {
    const channel = new Channel<TermOutput>();
    channel.onmessage = onOutput;
    return invoke<number>("open_terminal", { cwd, preset, cols, rows, onOutput: channel });
  },
  writeTerminal: (id: number, data: string) => invoke<void>("write_terminal", { id, data }),
  resizeTerminal: (id: number, cols: number, rows: number) => invoke<void>("resize_terminal", { id, cols, rows }),
  closeTerminal: (id: number) => invoke<void>("close_terminal", { id }),

  /** Streams history then live events; returns a function that detaches. */
  attachSession: async (sessionId: string, onBatch: (b: StreamBatch) => void) => {
    const channel = new Channel<StreamBatch>();
    let active = true;
    channel.onmessage = (b) => {
      if (active) onBatch(b);
    };
    const subscription = await invoke<number>("attach_session", { sessionId, onEvent: channel });
    return () => {
      active = false;
      invoke("detach_session", { subscription }).catch(() => {});
    };
  },
};

export interface ModeChoice {
  label: string;
  value: string;
  hint: string;
}

/** What the launcher offers for a provider. Model lists are suggestions; any id can be typed. */
export interface ProviderProfile {
  models: string[];
  modes: ModeChoice[];
}

/** Permission presets, the same for every agent that can ask. Mirrors omni_policy::Preset. */
export const PRESETS: (ModeChoice & { value: Preset })[] = [
  { label: "Ask first", value: "ask", hint: "Reads the project freely; asks before changing files or running commands" },
  { label: "Auto-edit", value: "auto_edit", hint: "Edits project files freely; asks before commands and anything else" },
  { label: "Read-only", value: "read_only", hint: "No file changes and no commands" },
  { label: "Full auto", value: "full_auto", hint: "Never asks, except where the project's permissions say so. Use with care" },
];

const PLAN: ModeChoice = { label: "Plan only", value: "plan", hint: "Analyzes and plans; no changes" };

/** Codex cannot ask while it works, so its own sandbox sets the limits instead. */
const CODEX_MODES: ModeChoice[] = [
  { label: "Read-only", value: "read_only", hint: "Codex cannot ask for permission; here it can only read" },
  {
    label: "Auto-edit",
    value: "auto_edit",
    hint: "Codex cannot ask for permission; it edits files and runs commands inside the project's sandbox",
  },
  { label: "Full auto", value: "full_auto", hint: "No sandbox and no questions. Use with care" },
];

/** The mode preselected for a provider, given the project's preset. */
export function defaultMode(modes: ModeChoice[], preset: Preset): string {
  return modes.some((m) => m.value === preset) ? preset : (modes[0]?.value ?? "");
}

export function providerProfile(p: ProviderId, endpoints: Endpoint[]): ProviderProfile {
  switch (p.kind) {
    case "claude_code":
      return { models: ["opus", "sonnet", "haiku"], modes: [...PRESETS, PLAN] };
    case "codex":
      return { models: ["gpt-5-codex", "gpt-5"], modes: CODEX_MODES };
    case "gemini":
      return {
        models: ["auto", "gemini-2.5-pro", "gemini-3-flash-preview", "gemini-3.5-flash"],
        modes: [...PRESETS, PLAN],
      };
    case "kimi":
      return {
        models: ["kimi-code/k3.1-pro", "kimi-code/k3.1-pro-highspeed", "kimi-code/kimi-for-coding"],
        modes: [...PRESETS, PLAN],
      };
    case "open_ai_compat":
      return { models: endpoints.find((e) => e.name === p.endpoint)?.models ?? [], modes: PRESETS };
    case "pty":
      return { models: [], modes: [] };
  }
}

/** Compact string form, same as the Rust storage form: `claude_code`, `openai_compat:deepseek`. */
export function providerKey(p: ProviderId): string {
  if (p.kind === "open_ai_compat") return `openai_compat:${p.endpoint}`;
  if (p.kind === "pty") return `pty:${p.endpoint}`;
  return p.kind;
}

export function providerLabel(p: ProviderId | null): string {
  if (!p) return "Automatic";
  switch (p.kind) {
    case "claude_code":
      return "Claude Code";
    case "codex":
      return "Codex";
    case "gemini":
      return "Gemini";
    case "kimi":
      return "Kimi";
    case "open_ai_compat":
      return `API: ${p.endpoint}`;
    case "pty":
      return `Terminal: ${p.endpoint}`;
  }
}

export const CLI_PROVIDERS: ProviderId[] = [
  { kind: "claude_code" },
  { kind: "codex" },
  { kind: "gemini" },
  { kind: "kimi" },
];

/** Every provider a task can be assigned to: the CLIs plus configured API endpoints. */
export function providerChoices(endpoints: Endpoint[]): ProviderId[] {
  return [...CLI_PROVIDERS, ...endpoints.map((e): ProviderId => ({ kind: "open_ai_compat", endpoint: e.name }))];
}

/** The start of the message a taking-over agent gets. Mirrors omni-orchestrator's handoff.rs. */
export const HANDOFF_START = "You are taking over this task from another AI agent";

/** Long messages written by Omni-Code: how they start, and what the chat shows instead. Mirrors team.rs. */
export const FOLDED: [string, string][] = [
  [HANDOFF_START, "Took over from another agent (summary it was given)"],
  ["Your subtasks have ended. Results:", "Results of the subtasks (sent by Omni-Code)"],
  ["Compare these attempts at the same task", "The attempts to compare (sent by Omni-Code)"],
];

export function fmtTokens(n: number): string {
  return n >= 1_000_000 ? `${(n / 1e6).toFixed(1)}M` : n >= 1000 ? `${(n / 1000).toFixed(1)}k` : String(n);
}

/** "15:00" today, otherwise with the date. */
export function fmtTime(iso: string): string {
  const d = new Date(iso);
  const time: Intl.DateTimeFormatOptions = { hour: "2-digit", minute: "2-digit" };
  return d.toDateString() === new Date().toDateString()
    ? d.toLocaleTimeString([], time)
    : d.toLocaleString([], { ...time, weekday: "short", day: "numeric", month: "short" });
}

/** Agent CLIs that can also run raw in a terminal tab. */
export const TERMINAL_PRESETS = [
  { label: "Shell", value: "shell" },
  { label: "Claude Code", value: "claude" },
  { label: "Codex", value: "codex" },
  { label: "Gemini", value: "gemini" },
  { label: "Kimi", value: "kimi" },
];

/** Starting points for the endpoint form. Model ids change often: edit them as needed. */
export const ENDPOINT_PRESETS: { label: string; endpoint: Endpoint; needsKey: boolean }[] = [
  {
    label: "DeepSeek",
    endpoint: { name: "deepseek", base_url: "https://api.deepseek.com/v1", models: ["deepseek-chat", "deepseek-reasoner"] },
    needsKey: true,
  },
  {
    label: "Moonshot (Kimi API)",
    endpoint: { name: "moonshot", base_url: "https://api.moonshot.ai/v1", models: ["kimi-k2-turbo-preview"] },
    needsKey: true,
  },
  {
    label: "OpenRouter",
    endpoint: { name: "openrouter", base_url: "https://openrouter.ai/api/v1", models: ["deepseek/deepseek-chat", "moonshotai/kimi-k2"] },
    needsKey: true,
  },
  {
    label: "Ollama (local)",
    endpoint: { name: "ollama", base_url: "http://localhost:11434/v1", models: ["qwen2.5-coder:14b"] },
    needsKey: false,
  },
];
