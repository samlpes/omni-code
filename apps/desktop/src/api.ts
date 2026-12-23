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

export interface Task {
  id: string;
  project_id: string;
  parent_id: string | null;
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
  | { type: "approval_request"; request_id: string; kind: ApprovalKind; summary: string }
  | { type: "approval_resolved"; request_id: string; approved: boolean }
  | ({ type: "usage" } & TokenUsage)
  | { type: "rate_limit"; message: string; resets_at: string | null }
  | { type: "done"; summary: string | null }
  | { type: "error"; message: string }
  | { type: "exited"; code: number | null };

export type ApprovalKind = "read" | "write_in_project" | "write_outside" | "shell" | "network" | "git_push" | "other";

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
  version: string | null;
  target: string;
  error: string | null;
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

  approveRequest: (sessionId: string, requestId: string, approved: boolean) =>
    invoke<void>("approve_request", { sessionId, requestId, approved }),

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
  defaultMode: string;
}

const API_MODES: ModeChoice[] = [
  { label: "Ask first", value: "ask", hint: "Asks before writing files or running commands" },
  { label: "Auto-edit", value: "auto_edit", hint: "Writes files freely; asks before commands" },
  { label: "Full auto", value: "yolo", hint: "Never asks. Use with care" },
  { label: "Read-only", value: "read_only", hint: "No writes, no commands" },
];

export function providerProfile(p: ProviderId, endpoints: Endpoint[]): ProviderProfile {
  switch (p.kind) {
    case "claude_code":
      return {
        models: ["opus", "sonnet", "haiku"],
        defaultMode: "acceptEdits",
        modes: [
          { label: "Accept edits", value: "acceptEdits", hint: "File edits allowed; shell commands denied" },
          { label: "Read-only (default)", value: "default", hint: "Reads allowed; edits and shell denied" },
          { label: "Plan only", value: "plan", hint: "Analyze and plan, no changes" },
          { label: "Bypass all", value: "bypassPermissions", hint: "Everything allowed, including shell. Use with care" },
        ],
      };
    case "codex":
      return {
        models: ["gpt-5-codex", "gpt-5"],
        defaultMode: "workspace-write",
        modes: [
          { label: "Workspace write", value: "workspace-write", hint: "Sandbox: edits and commands inside the project" },
          { label: "Read-only", value: "read-only", hint: "Sandbox: read files only" },
          { label: "Full access", value: "danger-full-access", hint: "No sandbox. Use with care" },
        ],
      };
    case "gemini":
      return {
        models: ["auto", "gemini-2.5-pro", "gemini-3-flash-preview", "gemini-3.5-flash"],
        defaultMode: "default",
        modes: [
          { label: "Ask first", value: "default", hint: "Gemini asks; approve in the chat" },
          { label: "Auto-edit", value: "autoEdit", hint: "Edits auto-approved; other tools ask" },
          { label: "YOLO", value: "yolo", hint: "Everything auto-approved. Use with care" },
          { label: "Plan only", value: "plan", hint: "Read-only" },
        ],
      };
    case "kimi":
      return {
        models: ["kimi-code/k3.1-pro", "kimi-code/k3.1-pro-highspeed", "kimi-code/kimi-for-coding"],
        defaultMode: "default",
        modes: [
          { label: "Ask first", value: "default", hint: "Kimi asks; approve in the chat" },
          { label: "Routine auto", value: "yolo", hint: "Routine actions auto-approved; risky ones ask" },
          { label: "Never ask", value: "auto", hint: "Everything runs unattended. Use with care" },
          { label: "Plan only", value: "plan", hint: "Read-only planning" },
        ],
      };
    case "open_ai_compat":
      return {
        models: endpoints.find((e) => e.name === p.endpoint)?.models ?? [],
        defaultMode: "ask",
        modes: API_MODES,
      };
    case "pty":
      return { models: [], defaultMode: "", modes: [] };
  }
}

/** Compact string form, same as the Rust storage form: `claude_code`, `openai_compat:deepseek`. */
export function providerKey(p: ProviderId): string {
  if (p.kind === "open_ai_compat") return `openai_compat:${p.endpoint}`;
  if (p.kind === "pty") return `pty:${p.endpoint}`;
  return p.kind;
}

export function providerLabel(p: ProviderId | null): string {
  if (!p) return "Claude Code (default)";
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
