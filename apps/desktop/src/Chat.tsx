import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { api, APPROVAL_LABEL, Endpoint, fmtTokens, FOLDED, Session } from "./api";
import { applyBatch, ChatItem, ChatState, emptyChat, pendingApprovals, toolSummary } from "./chatState";
import { Diff } from "./Diff";
import { LimitCard } from "./LimitCard";

/** Live chat for one session: history + streaming + composer. */
export function Chat(props: {
  sessionId: string;
  session: Session | undefined;
  endpoints: Endpoint[];
  onError: (msg: string) => void;
  /** Called when a turn ends or the process exits, so parents can refresh status. */
  onSettled: () => void;
  /** Another agent took over in this session. */
  onSwitched: (sessionId: string) => void;
}) {
  const { sessionId, session, endpoints, onError, onSettled, onSwitched } = props;
  const [chat, setChat] = useState<ChatState>(emptyChat);
  const [draft, setDraft] = useState("");
  const scroller = useRef<HTMLDivElement>(null);
  const stick = useRef(true);
  const settled = useRef(onSettled);
  settled.current = onSettled;
  const switched = useRef(onSwitched);
  switched.current = onSwitched;

  useEffect(() => {
    setChat(emptyChat());
    let detach: (() => void) | undefined;
    let cancelled = false;
    api
      .attachSession(sessionId, (batch) => {
        setChat((s) => applyBatch(s, batch));
        if (!batch.reset && batch.events.some((e) => e.event.type === "done" || e.event.type === "exited")) {
          settled.current();
        }
        for (const { event } of batch.reset ? [] : batch.events) {
          if (event.type === "switched_to") switched.current(event.session_id);
        }
      })
      .then((d) => (cancelled ? d() : (detach = d)))
      .catch((e) => onError(String(e)));
    return () => {
      cancelled = true;
      detach?.();
    };
  }, [sessionId, onError]);

  // Keep pinned to the bottom unless the user scrolled up.
  useLayoutEffect(() => {
    const el = scroller.current;
    if (el && stick.current) el.scrollTop = el.scrollHeight;
  }, [chat]);

  const onScroll = () => {
    const el = scroller.current;
    if (el) stick.current = el.scrollHeight - el.scrollTop - el.clientHeight < 40;
  };

  const send = async () => {
    const text = draft.trim();
    if (!text) return;
    setDraft("");
    stick.current = true;
    try {
      await api.sendMessage(sessionId, text);
      settled.current();
    } catch (e) {
      onError(String(e));
      setDraft(text);
    }
  };

  const call = (fn: () => Promise<void>) => fn().catch((e) => onError(String(e)));

  return (
    <div className="chat">
      <div className="chat-log" ref={scroller} onScroll={onScroll}>
        {chat.items.map((it) => (
          <Item
            key={it.key}
            item={it}
            onApprove={(requestId, approved) => call(() => api.approveRequest(sessionId, requestId, approved))}
          />
        ))}
        {chat.streamThinking && <div className="msg thinking streaming">{chat.streamThinking}</div>}
        {chat.streamText && <div className="msg assistant streaming">{chat.streamText}</div>}
        {chat.busy && !chat.streamText && (
          <div className="working">{pendingApprovals(chat) > 0 ? "Waiting for your approval…" : "Working…"}</div>
        )}
        {chat.limit && !chat.busy && (
          <LimitCard
            sessionId={sessionId}
            resetsAt={chat.limit.resetsAt}
            mode={session?.options.permission_mode ?? null}
            endpoints={endpoints}
            onError={onError}
            onContinued={onSwitched}
          />
        )}
      </div>

      <div className="composer">
        <textarea
          rows={2}
          placeholder={chat.busy ? "Queue a follow-up…" : "Message the agent (Enter to send, Shift+Enter for newline)"}
          value={draft}
          onChange={(e) => setDraft(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === "Enter" && !e.shiftKey) {
              e.preventDefault();
              send();
            }
          }}
        />
        <div className="composer-actions">
          <span className="muted small">
            {chat.totals.cost > 0 && `$${chat.totals.cost.toFixed(4)} · `}
            {fmtTokens(chat.totals.input)} in / {fmtTokens(chat.totals.output)} out
          </span>
          {chat.busy && (
            <button className="ghost" onClick={() => call(() => api.interruptSession(sessionId))}>
              Stop turn
            </button>
          )}
          <button className="ghost" title="End the agent process" onClick={() => call(() => api.stopSession(sessionId))}>
            End session
          </button>
          <button onClick={send} disabled={!draft.trim()}>
            Send
          </button>
        </div>
      </div>
    </div>
  );
}

function Item({ item, onApprove }: { item: ChatItem; onApprove: (requestId: string, approved: boolean) => void }) {
  switch (item.kind) {
    case "approval":
      return (
        <div className={`approval ${item.state}`}>
          <div className="approval-head">
            <span className="approval-kind">{APPROVAL_LABEL[item.approvalKind]}</span>
            <span className="approval-summary">{item.summary}</span>
          </div>
          {item.state === "pending" ? (
            <div className="approval-actions">
              <button onClick={() => onApprove(item.requestId, true)}>Allow</button>
              <button className="ghost" onClick={() => onApprove(item.requestId, false)}>
                Deny
              </button>
            </div>
          ) : (
            <span className="approval-state">{item.state === "blocked" ? "Blocked by your permissions" : item.state}</span>
          )}
        </div>
      );
    case "edit":
      return (
        <details className="edit">
          <summary>
            <span className="tool-name">edited</span> <span className="tool-arg">{item.path}</span>
          </summary>
          {item.diff && <Diff text={item.diff} />}
        </details>
      );
    case "user": {
      const folded = FOLDED.find(([start]) => item.text.startsWith(start));
      if (folded)
        return (
          <details className="msg user">
            <summary>{folded[1]}</summary>
            {item.text}
          </details>
        );
      return <div className="msg user">{item.text}</div>;
    }
    case "text":
      return <div className="msg assistant">{item.text}</div>;
    case "thinking":
      return (
        <details className="msg thinking">
          <summary>Thinking</summary>
          {item.text}
        </details>
      );
    case "tool":
      return <ToolCard item={item} />;
    case "usage":
      return (
        <div className="usage-line">
          {item.usage.cost_usd != null && `$${item.usage.cost_usd.toFixed(4)} · `}
          {fmtTokens(item.usage.input_tokens + item.usage.cache_read_tokens + item.usage.cache_write_tokens)} in ·{" "}
          {fmtTokens(item.usage.output_tokens)} out
        </div>
      );
    case "notice":
      return <div className={`notice ${item.tone}`}>{item.text}</div>;
  }
}

function ToolCard({ item }: { item: Extract<ChatItem, { kind: "tool" }> }) {
  const status = !item.result ? "running" : item.result.isError ? "failed" : "ok";
  return (
    <details className={`tool ${status}`}>
      <summary>
        <span className="tool-name">{item.name}</span>
        <span className="tool-arg">{toolSummary(item.name, item.input)}</span>
        <span className={`tool-status ${status}`}>{status === "running" ? "…" : status === "ok" ? "✓" : "✗"}</span>
      </summary>
      {item.input != null && <pre className="tool-io">{JSON.stringify(item.input, null, 2)}</pre>}
      {item.result && <pre className={`tool-io ${item.result.isError ? "err" : ""}`}>{clip(item.result.output)}</pre>}
    </details>
  );
}

const clip = (s: string, max = 20000) => (s.length > max ? s.slice(0, max) + `\n… (${s.length - max} more chars)` : s);
