import { useState } from "react";
import { api, APPROVAL_LABEL, PendingApproval, providerLabel } from "./api";

/** Every request waiting for an answer, across all projects and tasks. */
export function Approvals(props: {
  pending: PendingApproval[];
  onOpen: (p: PendingApproval) => void;
  onError: (msg: string) => void;
}) {
  const { pending, onOpen, onError } = props;
  const [answered, setAnswered] = useState<string[]>([]);
  const id = (p: PendingApproval) => `${p.session_id}/${p.request_id}`;

  const answer = async (p: PendingApproval, approved: boolean) => {
    setAnswered((a) => [...a, id(p)]); // no double answers while it is on its way
    try {
      await api.approveRequest(p.session_id, p.request_id, approved);
    } catch (e) {
      setAnswered((a) => a.filter((x) => x !== id(p)));
      onError(String(e));
    }
  };

  return (
    <div className="settings">
      <header className="project-header">
        <div>
          <h1>Approvals</h1>
          <div className="muted small">Agents waiting for your permission. Each one is paused until you answer.</div>
        </div>
      </header>
      {pending.length === 0 && <div className="empty muted">Nothing is waiting for you.</div>}
      {pending.map((p) => (
        <div className="card inbox-item" key={id(p)}>
          <div className="muted small">
            {p.project_name} · {p.task_title} · {providerLabel(p.provider)}
          </div>
          <div className="approval pending">
            <div className="approval-head">
              <span className="approval-kind">{APPROVAL_LABEL[p.kind]}</span>
              <span className="approval-summary">{p.summary}</span>
            </div>
            <div className="approval-actions">
              <button onClick={() => answer(p, true)} disabled={answered.includes(id(p))}>
                Allow
              </button>
              <button className="ghost" onClick={() => answer(p, false)} disabled={answered.includes(id(p))}>
                Deny
              </button>
              <button className="ghost" onClick={() => onOpen(p)}>
                Open chat
              </button>
            </div>
          </div>
        </div>
      ))}
    </div>
  );
}
