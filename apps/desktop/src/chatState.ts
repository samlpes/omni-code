// Folds a session's event stream into renderable chat items.
// Pure functions: the same reducer handles history snapshots and live batches.
import { fmtTime, providerLabel } from "./api";
import type { ApprovalKind, Envelope, StreamBatch, TokenUsage } from "./api";

export type ChatItem =
  | { kind: "user"; key: string; text: string }
  | { kind: "text"; key: string; text: string }
  | { kind: "thinking"; key: string; text: string }
  | {
      kind: "tool";
      key: string;
      callId: string;
      name: string;
      input: unknown;
      result?: { output: string; isError: boolean };
    }
  | { kind: "usage"; key: string; usage: TokenUsage }
  | {
      kind: "approval";
      key: string;
      requestId: string;
      approvalKind: ApprovalKind;
      summary: string;
      /** `expired`: the agent process ended before it was answered. `blocked`: denied by the policy. */
      state: "pending" | "approved" | "denied" | "expired" | "blocked";
    }
  | { kind: "edit"; key: string; path: string; diff: string | null }
  | { kind: "notice"; key: string; tone: "info" | "warn" | "error"; text: string };

export interface ChatState {
  items: ChatItem[];
  /** Highest persisted seq applied; older/duplicate envelopes are skipped. */
  lastSeq: number;
  /** In-flight streamed text/thinking, replaced by the final event. */
  streamText: string;
  streamThinking: string;
  /** A turn is in progress (between a user message and done/exit). */
  busy: boolean;
  /** The provider stopped at its usage limit and nobody has continued since. */
  limit: { resetsAt: string | null } | null;
  totals: { cost: number; input: number; output: number };
}

export const emptyChat = (): ChatState => ({
  items: [],
  lastSeq: -1,
  streamText: "",
  streamThinking: "",
  busy: false,
  limit: null,
  totals: { cost: 0, input: 0, output: 0 },
});

export function applyBatch(state: ChatState, batch: StreamBatch): ChatState {
  const next: ChatState = batch.reset
    ? emptyChat()
    : { ...state, items: state.items.slice(), totals: { ...state.totals } };
  for (const env of batch.events) applyOne(next, env);
  return next;
}

function applyOne(s: ChatState, env: Envelope) {
  if (env.seq !== null) {
    if (env.seq <= s.lastSeq) return;
    s.lastSeq = env.seq;
  }
  const key = env.seq !== null ? `s${env.seq}` : `d${s.items.length}`;
  const ev = env.event;
  switch (ev.type) {
    case "user":
      s.items.push({ kind: "user", key, text: ev.text });
      s.busy = true;
      s.limit = null;
      break;
    case "text":
      if (ev.delta) s.streamText += ev.text;
      else {
        s.streamText = "";
        if (ev.text.trim()) s.items.push({ kind: "text", key, text: ev.text });
      }
      break;
    case "thinking":
      if (ev.delta) s.streamThinking += ev.text;
      else {
        s.streamThinking = "";
        s.items.push({ kind: "thinking", key, text: ev.text });
      }
      break;
    case "tool_call":
      s.limit = null; // it went on working
      s.items.push({ kind: "tool", key, callId: ev.call_id, name: ev.name, input: ev.input });
      break;
    case "tool_result": {
      const i = findToolIndex(s.items, ev.call_id);
      const result = { output: ev.output, isError: ev.is_error };
      if (i >= 0) s.items[i] = { ...(s.items[i] as Extract<ChatItem, { kind: "tool" }>), result };
      else s.items.push({ kind: "tool", key, callId: ev.call_id, name: "tool", input: null, result });
      break;
    }
    case "usage":
      s.items.push({ kind: "usage", key, usage: ev });
      s.totals.cost += ev.cost_usd ?? 0;
      s.totals.input += ev.input_tokens + ev.cache_read_tokens + ev.cache_write_tokens;
      s.totals.output += ev.output_tokens;
      break;
    case "rate_limit":
      s.limit = { resetsAt: ev.resets_at };
      s.items.push({
        kind: "notice",
        key,
        tone: "warn",
        text: ev.resets_at ? `${ev.message} (resets ${fmtTime(ev.resets_at)})` : ev.message,
      });
      break;
    case "error":
      s.items.push({ kind: "notice", key, tone: "error", text: ev.message });
      break;
    case "done":
      s.busy = false;
      s.streamText = "";
      s.streamThinking = "";
      break;
    case "approval_request":
      if (ev.decided === true) break; // allowed by the policy: the tool card says it all
      s.items.push({
        kind: "approval",
        key,
        requestId: ev.request_id,
        approvalKind: ev.kind,
        summary: ev.summary,
        state: ev.decided === false ? "blocked" : "pending",
      });
      break;
    case "approval_resolved": {
      const i = s.items.findIndex((it) => it.kind === "approval" && it.requestId === ev.request_id && it.state === "pending");
      if (i >= 0) {
        const it = s.items[i] as Extract<ChatItem, { kind: "approval" }>;
        s.items[i] = { ...it, state: ev.approved ? "approved" : "denied" };
      }
      break;
    }
    case "file_edit":
      s.items.push({ kind: "edit", key, path: ev.path, diff: ev.diff });
      break;
    case "exited":
      expireApprovals(s);
      s.busy = false;
      s.streamText = "";
      s.streamThinking = "";
      s.items.push({ kind: "notice", key, tone: "info", text: "Agent process ended. Sending a message resumes the conversation." });
      break;
    case "switched_to":
      s.limit = null;
      s.items.push({ kind: "notice", key, tone: "info", text: `${providerLabel(ev.provider)} continues this task in its own tab.` });
      break;
    case "started":
      break;
  }
}

function expireApprovals(s: ChatState) {
  s.items = s.items.map((it) => (it.kind === "approval" && it.state === "pending" ? { ...it, state: "expired" } : it));
}

/** Approval requests still waiting for an answer. */
export function pendingApprovals(s: ChatState): number {
  return s.items.filter((it) => it.kind === "approval" && it.state === "pending").length;
}

function findToolIndex(items: ChatItem[], callId: string): number {
  for (let i = items.length - 1; i >= 0; i--) {
    const it = items[i];
    if (it.kind === "tool" && it.callId === callId) return i;
  }
  return -1;
}

/** One-line summary of a tool input for the collapsed card header. */
export function toolSummary(name: string, input: unknown): string {
  if (!input || typeof input !== "object") return "";
  const o = input as Record<string, unknown>;
  const pick = (k: string) => (typeof o[k] === "string" ? (o[k] as string) : undefined);
  const v =
    pick("command") ?? pick("file_path") ?? pick("path") ?? pick("pattern") ?? pick("url") ?? pick("description") ?? pick("query");
  if (v) return v.length > 120 ? v.slice(0, 117) + "…" : v;
  return name === "TodoWrite" ? "update todo list" : "";
}
