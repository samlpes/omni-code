import { useEffect, useState } from "react";
import { api, Endpoint, ProviderId, providerChoices, providerKey, providerLabel, Routing } from "./api";

/** Edits which agents a project uses for "Automatic", and what happens at a limit. */
export function RoutingForm(props: {
  projectId: string;
  endpoints: Endpoint[];
  onError: (msg: string) => void;
  onClose: () => void;
}) {
  const { projectId, endpoints, onError, onClose } = props;
  const [routing, setRouting] = useState<Routing | null>(null);
  /** Words as typed; split when saving. */
  const [rules, setRules] = useState<{ words: string; provider: string }[]>([]);
  const choices = providerChoices(endpoints);

  useEffect(() => {
    api
      .routing(projectId)
      .then((r) => {
        setRouting(r);
        setRules(r.rules.map((x) => ({ words: x.words.join(", "), provider: providerKey(x.provider) })));
      })
      .catch((e) => onError(String(e)));
  }, [projectId, onError]);

  if (!routing) return null;

  const { order } = routing;
  const setOrder = (o: ProviderId[]) => setRouting({ ...routing, order: o });
  const used = new Set(order.map(providerKey));
  const unused = choices.filter((c) => !used.has(providerKey(c)));
  const up = (i: number) => setOrder([...order.slice(0, i - 1), order[i], order[i - 1], ...order.slice(i + 1)]);
  const editRule = (i: number, change: Partial<(typeof rules)[0]>) =>
    setRules(rules.map((r, j) => (j === i ? { ...r, ...change } : r)));

  const save = async (e: React.FormEvent) => {
    e.preventDefault();
    const saved = rules.flatMap((r) => {
      const words = r.words
        .split(",")
        .map((w) => w.trim())
        .filter(Boolean);
      const provider = choices.find((c) => providerKey(c) === r.provider);
      return provider && words.length ? [{ words, provider }] : [];
    });
    try {
      await api.saveRouting(projectId, { ...routing, rules: saved });
      onClose();
    } catch (err) {
      onError(String(err));
    }
  };

  return (
    <form className="card endpoint-form permissions" onSubmit={save}>
      <h3>Agents for this project</h3>
      <div className="muted small">
        Tasks set to &quot;Automatic&quot; use the first agent in this list that is installed and below its limit.
      </div>
      <ol className="agent-order">
        {order.map((p, i) => (
          <li key={providerKey(p)}>
            <span>
              {providerLabel(p)}
              {p.kind === "open_ai_compat" && <span className="muted small"> · may charge for each use</span>}
            </span>
            <button type="button" className="ghost small-btn" disabled={i === 0} onClick={() => up(i)}>
              Move up
            </button>
            <button type="button" className="ghost small-btn" onClick={() => setOrder(order.filter((_, j) => j !== i))}>
              Remove
            </button>
          </li>
        ))}
      </ol>
      {unused.length > 0 && (
        <select
          value=""
          aria-label="Add an agent"
          onChange={(e) => {
            const p = unused.find((c) => providerKey(c) === e.target.value);
            if (p) setOrder([...order, p]);
          }}
        >
          <option value="">Add an agent…</option>
          {unused.map((c) => (
            <option key={providerKey(c)} value={providerKey(c)}>
              {providerLabel(c)}
            </option>
          ))}
        </select>
      )}
      <label>
        When an agent reaches its limit in the middle of a task
        <select
          value={routing.on_limit}
          onChange={(e) => setRouting({ ...routing, on_limit: e.target.value as Routing["on_limit"] })}
        >
          <option value="ask">Ask me who should continue</option>
          <option value="switch">Continue with the next agent in the list</option>
        </select>
      </label>
      {routing.on_limit === "switch" && (
        <div className="muted small">
          The next agent keeps the same permissions. Codex is skipped for &quot;Ask first&quot; work, because it cannot ask.
        </div>
      )}
      <h4>Rules</h4>
      <div className="muted small">Send tasks that mention certain words to a certain agent. The first match wins.</div>
      {rules.map((r, i) => (
        <div className="row" key={i}>
          <input
            placeholder="Words, separated by commas"
            aria-label="Words"
            value={r.words}
            onChange={(e) => editRule(i, { words: e.target.value })}
          />
          <select value={r.provider} aria-label="Agent" onChange={(e) => editRule(i, { provider: e.target.value })}>
            {choices.map((c) => (
              <option key={providerKey(c)} value={providerKey(c)}>
                {providerLabel(c)}
              </option>
            ))}
          </select>
          <button type="button" className="ghost small-btn" onClick={() => setRules(rules.filter((_, j) => j !== i))}>
            Remove
          </button>
        </div>
      ))}
      <button
        type="button"
        className="ghost small-btn add-rule"
        onClick={() => setRules([...rules, { words: "", provider: providerKey(choices[0]) }])}
      >
        + Add a rule
      </button>
      <div className="row">
        <button type="submit">Save agents</button>
        <button type="button" className="ghost" onClick={onClose}>
          Cancel
        </button>
      </div>
    </form>
  );
}
