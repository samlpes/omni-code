import { useState } from "react";
import { api, Detection, ENDPOINT_PRESETS, EndpointView, providerLabel } from "./api";

/** Providers: detected agent CLIs and user-configured API endpoints. */
export function Settings(props: {
  detections: Detection[];
  endpoints: EndpointView[];
  detecting: boolean;
  onRefresh: () => void;
  onError: (msg: string) => void;
}) {
  const { detections, endpoints, detecting, onRefresh, onError } = props;
  const [editing, setEditing] = useState<EndpointView | "new" | null>(null);

  const remove = async (name: string) => {
    try {
      await api.removeEndpoint(name);
      onRefresh();
    } catch (e) {
      onError(String(e));
    }
  };

  const cli = detections.filter((d) => d.provider.kind !== "open_ai_compat");
  const apiStatus = (name: string) =>
    detections.find((d) => d.provider.kind === "open_ai_compat" && d.provider.endpoint === name);

  return (
    <div className="settings">
      <header className="project-header">
        <div>
          <h1>Providers</h1>
          <div className="muted small">Agent CLIs use your own subscriptions; API endpoints use your keys.</div>
        </div>
        <button className="ghost" onClick={onRefresh} disabled={detecting}>
          {detecting ? "Checking…" : "Re-check"}
        </button>
      </header>

      <section className="card">
        <h3>Agent CLIs</h3>
        <table className="grid">
          <thead>
            <tr>
              <th>Agent</th>
              <th>Status</th>
              <th>Executable</th>
            </tr>
          </thead>
          <tbody>
            {cli.map((d) => (
              <tr key={providerLabel(d.provider)}>
                <td>
                  <span className={`dot ${d.installed && d.signed_in !== false ? "live" : "errored"}`} /> {providerLabel(d.provider)}
                </td>
                <td>{d.installed ? `v${d.version ?? "?"}${d.signed_in === false ? " · not signed in" : ""}` : <span className="err-text">{d.error ?? "not found"}</span>}</td>
                <td className="mono small">{d.target}</td>
              </tr>
            ))}
          </tbody>
        </table>
        <p className="muted small">
          Sign in to each CLI once in a terminal (e.g. <code>claude</code>, <code>codex login</code>, <code>gemini</code>,{" "}
          <code>kimi login</code>). Omni-Code reuses that login. Set <code>OMNI_CLAUDE_BIN</code>, <code>OMNI_CODEX_BIN</code>,{" "}
          <code>OMNI_GEMINI_BIN</code> or <code>OMNI_KIMI_BIN</code> to point at a custom install.
        </p>
      </section>

      <section className="card">
        <h3>
          API endpoints
          <button className="ghost small-btn" onClick={() => setEditing("new")}>
            + Add endpoint
          </button>
        </h3>
        {endpoints.length === 0 && editing === null && (
          <p className="muted">
            No endpoints yet. Add DeepSeek, Moonshot, OpenRouter, Ollama or any OpenAI-compatible API; Omni-Code runs its own
            agent loop (read, search, edit, shell tools) on top.
          </p>
        )}
        {endpoints.length > 0 && (
          <table className="grid">
            <thead>
              <tr>
                <th>Name</th>
                <th>Base URL</th>
                <th>Models</th>
                <th>Key</th>
                <th>Status</th>
                <th />
              </tr>
            </thead>
            <tbody>
              {endpoints.map((e) => {
                const st = apiStatus(e.name);
                return (
                  <tr key={e.name}>
                    <td>{e.name}</td>
                    <td className="mono small">{e.base_url}</td>
                    <td className="small">{e.models.join(", ")}</td>
                    <td>{e.has_key ? "saved" : <span className="muted">none</span>}</td>
                    <td className="small">
                      {!st ? "…" : st.installed ? `ok · ${st.version ?? ""}` : <span className="err-text">{st.error}</span>}
                    </td>
                    <td className="actions">
                      <button className="ghost" onClick={() => setEditing(e)}>
                        Edit
                      </button>
                      <button className="ghost" onClick={() => remove(e.name)}>
                        Remove
                      </button>
                    </td>
                  </tr>
                );
              })}
            </tbody>
          </table>
        )}
        {editing !== null && (
          <EndpointForm
            key={editing === "new" ? "new" : editing.name}
            initial={editing === "new" ? null : editing}
            onCancel={() => setEditing(null)}
            onSaved={() => {
              setEditing(null);
              onRefresh();
            }}
            onError={onError}
          />
        )}
      </section>
    </div>
  );
}

function EndpointForm(props: {
  initial: EndpointView | null;
  onCancel: () => void;
  onSaved: () => void;
  onError: (msg: string) => void;
}) {
  const { initial } = props;
  const [name, setName] = useState(initial?.name ?? "");
  const [baseUrl, setBaseUrl] = useState(initial?.base_url ?? "");
  const [models, setModels] = useState(initial?.models.join(", ") ?? "");
  const [key, setKey] = useState("");
  const [clearKey, setClearKey] = useState(false);
  const [saving, setSaving] = useState(false);

  const preset = (i: number) => {
    const p = ENDPOINT_PRESETS[i];
    if (!p) return;
    setName(p.endpoint.name);
    setBaseUrl(p.endpoint.base_url);
    setModels(p.endpoint.models.join(", "));
  };

  const save = async (e: React.FormEvent) => {
    e.preventDefault();
    setSaving(true);
    try {
      await api.saveEndpoint(
        { name: name.trim(), base_url: baseUrl.trim(), models: models.split(",").map((m) => m.trim()) },
        clearKey ? "" : key.trim() ? key.trim() : undefined,
      );
      props.onSaved();
    } catch (err) {
      props.onError(String(err));
    } finally {
      setSaving(false);
    }
  };

  return (
    <form className="endpoint-form" onSubmit={save}>
      {!initial && (
        <select defaultValue="" onChange={(e) => preset(Number(e.target.value))}>
          <option value="" disabled>
            Start from a preset…
          </option>
          {ENDPOINT_PRESETS.map((p, i) => (
            <option key={p.label} value={i}>
              {p.label}
            </option>
          ))}
        </select>
      )}
      <label>
        Name
        <input
          value={name}
          disabled={!!initial}
          onChange={(e) => setName(e.target.value.toLowerCase())}
          placeholder="deepseek"
          pattern="[a-z0-9_-]+"
          title="Lowercase letters, digits, - and _"
        />
      </label>
      <label>
        Base URL
        <input value={baseUrl} onChange={(e) => setBaseUrl(e.target.value)} placeholder="https://api.example.com/v1" />
      </label>
      <label>
        Models (comma-separated, first is the default)
        <input value={models} onChange={(e) => setModels(e.target.value)} placeholder="model-a, model-b" />
      </label>
      <label>
        API key {initial?.has_key && <span className="muted small">(saved; leave empty to keep it)</span>}
        <input
          type="password"
          value={key}
          disabled={clearKey}
          onChange={(e) => setKey(e.target.value)}
          placeholder="Stored in the OS keyring, never in Omni-Code's database"
          autoComplete="off"
        />
      </label>
      {initial?.has_key && (
        <label className="check">
          <input type="checkbox" checked={clearKey} onChange={(e) => setClearKey(e.target.checked)} /> Remove the saved key
        </label>
      )}
      <div className="row">
        <button type="submit" disabled={saving || !name.trim() || !baseUrl.trim() || !models.trim()}>
          {saving ? "Saving…" : "Save"}
        </button>
        <button type="button" className="ghost" onClick={props.onCancel}>
          Cancel
        </button>
      </div>
    </form>
  );
}
