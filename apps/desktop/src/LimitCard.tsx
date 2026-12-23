import { useEffect, useState } from "react";
import { api, defaultMode, Endpoint, fmtTime, Preset, ProviderId, providerKey, providerLabel, providerProfile } from "./api";

/** Shown when an agent stopped at its usage limit: who could continue the task? */
export function LimitCard(props: {
  sessionId: string;
  resetsAt: string | null;
  /** The stopped session's permission mode, kept for the next agent where possible. */
  mode: string | null;
  endpoints: Endpoint[];
  onError: (msg: string) => void;
  onContinued: (sessionId: string) => void;
}) {
  const { sessionId, resetsAt, endpoints, onError } = props;
  const [choices, setChoices] = useState<ProviderId[] | null>(null);
  const [key, setKey] = useState("");
  const [picked, setPicked] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  useEffect(() => {
    let current = true;
    api
      .alternatives(sessionId)
      .then((list) => current && setChoices(list))
      .catch((e) => onError(String(e)));
    return () => {
      current = false;
    };
  }, [sessionId, onError]);

  const provider = choices?.find((c) => providerKey(c) === key) ?? choices?.[0];
  const modes = provider ? providerProfile(provider, endpoints).modes : [];
  const mode = picked ?? (modes.some((m) => m.value === props.mode) ? props.mode! : defaultMode(modes, "read_only" as Preset));

  const go = async () => {
    if (!provider) return;
    setBusy(true);
    try {
      props.onContinued((await api.continueWith(sessionId, provider, mode)).id);
    } catch (e) {
      onError(String(e));
      setBusy(false);
    }
  };

  return (
    <div className="limit-card">
      <strong>This agent has reached its usage limit.</strong>
      <div className="muted small">
        {resetsAt ? `It works again from ${fmtTime(resetsAt)}. ` : "It did not say when it works again. "}
        To wait, just send a message here later.
        {provider && " Or let another agent continue now, with a summary of what happened so far:"}
        {choices?.length === 0 && " No other agent is ready to take over right now."}
      </div>
      {provider && (
        <div className="row">
          <select
            value={providerKey(provider)}
            onChange={(e) => {
              setKey(e.target.value);
              setPicked(null);
            }}
            title="Agent"
          >
            {choices!.map((c) => (
              <option key={providerKey(c)} value={providerKey(c)}>
                {providerLabel(c)}
              </option>
            ))}
          </select>
          <select value={mode} onChange={(e) => setPicked(e.target.value)} title="What it may do">
            {modes.map((m) => (
              <option key={m.value} value={m.value}>
                {m.label}
              </option>
            ))}
          </select>
          <button onClick={go} disabled={busy}>
            {busy ? "Starting…" : `Continue with ${providerLabel(provider)}`}
          </button>
        </div>
      )}
      {provider && (
        <div className="muted small">
          {modes.find((m) => m.value === mode)?.hint}
          {provider.kind === "open_ai_compat" && ". This API may charge you for each use"}
        </div>
      )}
    </div>
  );
}
