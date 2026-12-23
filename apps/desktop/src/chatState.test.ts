import { describe, expect, it } from "vitest";
import type { AgentEvent, Envelope } from "./api";
import { applyBatch, emptyChat, pendingApprovals, toolSummary } from "./chatState";

const env = (seq: number | null, event: AgentEvent): Envelope => ({ session_id: "s", seq, event });

describe("applyBatch", () => {
  it("tracks approvals through resolution and expiry", () => {
    const req = (seq: number, id: string) =>
      env(seq, { type: "approval_request", request_id: id, kind: "shell", summary: `Run ${id}` });
    let s = applyBatch(emptyChat(), { reset: true, events: [req(0, "a"), req(1, "b")] });
    expect(pendingApprovals(s)).toBe(2);
    s = applyBatch(s, { reset: false, events: [env(2, { type: "approval_resolved", request_id: "a", approved: true })] });
    expect(s.items.map((i) => (i.kind === "approval" ? i.state : i.kind))).toEqual(["approved", "pending"]);
    s = applyBatch(s, {
      reset: false,
      events: [env(3, { type: "file_edit", path: "a.txt", diff: "+x" }), env(4, { type: "exited", code: 0 })],
    });
    expect(s.items.map((i) => (i.kind === "approval" ? i.state : i.kind))).toEqual(["approved", "expired", "edit", "notice"]);
    expect(pendingApprovals(s)).toBe(0);
  });

  it("shows only what the policy blocked, not what it allowed", () => {
    const req = (seq: number, decided: boolean) =>
      env(seq, { type: "approval_request", request_id: `r${seq}`, kind: "shell", summary: "ls", decided });
    const answer = (seq: number, id: string, approved: boolean) =>
      env(seq, { type: "approval_resolved", request_id: id, approved });
    const events = [req(0, true), answer(1, "r0", true), req(2, false), answer(3, "r2", false)];
    const s = applyBatch(emptyChat(), { reset: true, events });
    expect(s.items).toMatchObject([{ kind: "approval", requestId: "r2", state: "blocked" }]);
    expect(pendingApprovals(s)).toBe(0);
  });

  it("offers a way on after a limit until someone continues", () => {
    const limit = env(1, { type: "rate_limit", message: "limit", resets_at: null });
    const done = env(2, { type: "done", summary: null });
    const s = applyBatch(emptyChat(), { reset: true, events: [env(0, { type: "user", text: "go" }), limit, done] });
    expect(s.limit).toEqual({ resetsAt: null });
    const next = (event: AgentEvent) => applyBatch(s, { reset: false, events: [env(3, event)] }).limit;
    expect(next({ type: "exited", code: 0 })).not.toBeNull();
    expect(next({ type: "user", text: "again" })).toBeNull();
    expect(next({ type: "tool_call", call_id: "c", name: "Read", input: {} })).toBeNull();
    expect(next({ type: "switched_to", session_id: "s2", provider: { kind: "kimi" } })).toBeNull();
  });

  it("streams deltas then replaces them with the final text", () => {
    let s = applyBatch(emptyChat(), { reset: true, events: [env(0, { type: "user", text: "hi" })] });
    expect(s.busy).toBe(true);
    s = applyBatch(s, {
      reset: false,
      events: [env(null, { type: "text", text: "Hel", delta: true }), env(null, { type: "text", text: "lo", delta: true })],
    });
    expect(s.streamText).toBe("Hello");
    s = applyBatch(s, {
      reset: false,
      events: [env(1, { type: "text", text: "Hello", delta: false }), env(2, { type: "done", summary: "Hello" })],
    });
    expect(s.streamText).toBe("");
    expect(s.busy).toBe(false);
    expect(s.items.map((i) => i.kind)).toEqual(["user", "text"]);
  });

  it("skips envelopes already applied (history/live overlap)", () => {
    const user = env(0, { type: "user", text: "hi" });
    let s = applyBatch(emptyChat(), { reset: true, events: [user] });
    s = applyBatch(s, { reset: false, events: [user, env(1, { type: "error", message: "x" })] });
    expect(s.items).toHaveLength(2);
    expect(s.lastSeq).toBe(1);
  });

  it("reset rebuilds from scratch", () => {
    let s = applyBatch(emptyChat(), { reset: true, events: [env(0, { type: "user", text: "a" })] });
    s = applyBatch(s, { reset: true, events: [env(0, { type: "user", text: "b" })] });
    expect(s.items).toEqual([{ kind: "user", key: "s0", text: "b" }]);
  });

  it("pairs tool results with their call and totals usage", () => {
    const s = applyBatch(emptyChat(), {
      reset: true,
      events: [
        env(0, { type: "tool_call", call_id: "t1", name: "Read", input: { file_path: "a.txt" } }),
        env(1, { type: "tool_result", call_id: "t1", output: "data", is_error: false }),
        env(2, {
          type: "usage",
          input_tokens: 4,
          output_tokens: 95,
          cache_read_tokens: 10,
          cache_write_tokens: 6,
          cost_usd: 0.5,
        }),
      ],
    });
    expect(s.items[0]).toMatchObject({ kind: "tool", name: "Read", result: { output: "data", isError: false } });
    expect(s.totals).toEqual({ cost: 0.5, input: 20, output: 95 });
    // input objects are not mutated across batches
    const s2 = applyBatch(s, { reset: false, events: [env(3, { type: "exited", code: 0 })] });
    expect(s.items).toHaveLength(2); // tool card (with result) + usage
    expect(s2.items).toHaveLength(3);
  });

  it("summarizes tool inputs", () => {
    expect(toolSummary("Bash", { command: "ls -la" })).toBe("ls -la");
    expect(toolSummary("Read", { file_path: "x".repeat(200) })).toHaveLength(118);
    expect(toolSummary("Other", null)).toBe("");
  });
});
