import { useEffect, useState } from "react";
import { api, fmtTime, fmtTokens, ProviderUsage, providerKey, providerLabel, QuotaWindow, UsageTotals } from "./api";

const REFRESH_MS = 15_000;
const WINDOW_LABEL: Record<string, string> = { five_hour: "5-hour limit", seven_day: "Weekly limit" };

/** How much of each provider is used, and when its limits reset. */
export function Usage({ onError }: { onError: (msg: string) => void }) {
  const [report, setReport] = useState<ProviderUsage[] | null>(null);

  useEffect(() => {
    const load = () =>
      api
        .usageReport()
        .then(setReport)
        .catch((e) => onError(String(e)));
    load();
    const timer = setInterval(load, REFRESH_MS);
    return () => clearInterval(timer);
  }, [onError]);

  return (
    <div className="settings">
      <header className="project-header">
        <div>
          <h1>Usage</h1>
          <div className="muted small">
            Counts work done through Omni-Code. Raw terminals and use outside the app are not in the totals.
          </div>
        </div>
      </header>
      {report?.length === 0 && <div className="empty muted">Nothing used yet. Start an agent and come back.</div>}
      {report?.map((r) => (
        <section className="card" key={providerKey(r.provider)}>
          <h3>
            {providerLabel(r.provider)}
            {r.limit && (
              <span className="limit-tag">
                Limit reached{r.limit.until && ` · works again ${fmtTime(r.limit.until)}`}
              </span>
            )}
          </h3>
          {r.windows.map((w) => (
            <Window key={w.name} window={w} />
          ))}
          <div className="muted small">
            {r.windows_at
              ? `Limits as reported at ${fmtTime(r.windows_at)}, including use outside Omni-Code.`
              : "This agent has not said how much of its limit is left."}
          </div>
          <table className="grid usage-grid">
            <thead>
              <tr>
                <th />
                <th>Turns</th>
                <th>Tokens in</th>
                <th>Tokens out</th>
                <th title="For a subscription this is what the use would cost by the token, not a bill">Value</th>
              </tr>
            </thead>
            <tbody>
              <Row label="Last 24 hours" t={r.day} />
              <Row label="Last 7 days" t={r.week} />
              <Row label="Last 30 days" t={r.month} />
            </tbody>
          </table>
        </section>
      ))}
      {!!report?.length && (
        <p className="muted small usage-note">
          Tokens are pieces of text, about four characters each. &quot;Value&quot; is the price reported by the agent; with a
          subscription you do not pay it on top.
        </p>
      )}
    </div>
  );
}

function Window({ window: w }: { window: QuotaWindow }) {
  const percent = Math.round(w.used * 100);
  const level = percent >= 90 ? "high" : percent >= 70 ? "medium" : "";
  const label = WINDOW_LABEL[w.name] ?? w.name.replace(/_/g, " ");
  return (
    <div className="quota">
      <span className="quota-name">{label}</span>
      <div className="quota-bar" role="meter" aria-label={label} aria-valuenow={percent} aria-valuemin={0} aria-valuemax={100}>
        <div className={level} style={{ width: `${Math.min(percent, 100)}%` }} />
      </div>
      <span className="quota-text">
        {percent}% used{w.resets_at && <span className="muted"> · resets {fmtTime(w.resets_at)}</span>}
      </span>
    </div>
  );
}

/** Some agents do not report tokens. */
const tokens = (n: number) => (n > 0 ? fmtTokens(n) : "–");

function Row({ label, t }: { label: string; t: UsageTotals }) {
  return (
    <tr>
      <td>{label}</td>
      <td>{t.turns}</td>
      <td>{tokens(t.input_tokens)}</td>
      <td>{tokens(t.output_tokens)}</td>
      <td>{t.cost_usd > 0 ? `$${t.cost_usd.toFixed(2)}` : "–"}</td>
    </tr>
  );
}
