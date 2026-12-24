import { useEffect, useState } from "react";
import { api, APPROVAL_LABEL, ApprovalKind, Decision, Preset, PRESETS, ProjectPolicy } from "./api";

const KINDS: ApprovalKind[] = ["write_in_project", "write_outside", "shell", "network", "git_push", "other"];

/** Edits what agents may do in a project without asking. */
export function Permissions(props: { projectId: string; onError: (msg: string) => void; onClose: () => void }) {
  const { projectId, onError, onClose } = props;
  const [policy, setPolicy] = useState<ProjectPolicy | null>(null);
  const [commands, setCommands] = useState("");

  useEffect(() => {
    api
      .projectPolicy(projectId)
      .then((p) => {
        setPolicy(p);
        setCommands(p.allowed_commands.join("\n"));
      })
      .catch((e) => onError(String(e)));
  }, [projectId, onError]);

  if (!policy) return null;

  const override = (kind: ApprovalKind, value: string) => {
    const overrides = { ...policy.overrides };
    if (value) overrides[kind] = value as Decision;
    else delete overrides[kind];
    setPolicy({ ...policy, overrides });
  };

  const save = async (e: React.FormEvent) => {
    e.preventDefault();
    const allowed_commands = commands
      .split("\n")
      .map((c) => c.trim())
      .filter(Boolean);
    try {
      await api.saveProjectPolicy(projectId, { ...policy, allowed_commands });
      onClose();
    } catch (err) {
      onError(String(err));
    }
  };

  return (
    <form className="card endpoint-form permissions" onSubmit={save}>
      <h3>Permissions for this project</h3>
      <label>
        Usual choice for new agents
        <select value={policy.preset} onChange={(e) => setPolicy({ ...policy, preset: e.target.value as Preset })}>
          {PRESETS.map((p) => (
            <option key={p.value} value={p.value}>
              {p.label}: {p.hint}
            </option>
          ))}
        </select>
      </label>
      <div className="muted small">
        Exceptions apply to every agent in this project, including running ones. Read-only agents stay read-only.
      </div>
      <div className="override-grid">
        {KINDS.map((k) => (
          <label key={k}>
            {APPROVAL_LABEL[k]}
            <select value={policy.overrides[k] ?? ""} onChange={(e) => override(k, e.target.value)}>
              <option value="">As chosen for the agent</option>
              <option value="allow">Always allow</option>
              <option value="ask">Always ask</option>
              <option value="deny">Never allow</option>
            </select>
          </label>
        ))}
      </div>
      <label>
        Agents may add notes to the project memory
        <select
          value={policy.overrides.memory === "deny" ? "deny" : ""}
          onChange={(e) => override("memory", e.target.value)}
        >
          <option value="">Yes, without asking</option>
          <option value="deny">Never</option>
        </select>
      </label>
      <label>
        Commands that may run without asking, one per line
        <textarea
          rows={3}
          value={commands}
          placeholder={"npm test\ncargo test"}
          onChange={(e) => setCommands(e.target.value)}
        />
      </label>
      <div className="muted small">
        &quot;npm test&quot; also allows &quot;npm test -- --watch&quot;, but never a line that runs a second command.
        Codex and terminals do not ask, so exceptions and this list do not reach them.
      </div>
      <div className="row">
        <button type="submit">Save permissions</button>
        <button type="button" className="ghost" onClick={onClose}>
          Cancel
        </button>
      </div>
    </form>
  );
}
