import React, { useState } from 'react';
import { Check, CheckCheck, MessageCircleQuestion, ShieldAlert, X } from 'lucide-react';

import type { PendingApprovalDto } from '@/generated/PendingApprovalDto';

export interface ApprovalCardProps {
  approval: PendingApprovalDto;
  busy?: boolean;
  onResolve: (callId: string, decision: string, text?: string) => void;
}

export function ApprovalCard({
  approval,
  busy = false,
  onResolve,
}: ApprovalCardProps): React.JSX.Element {
  const [reply, setReply] = useState('');
  const isQuestion = approval.kind === 'ask_user';

  return (
    <section className="hitl-banner" role="alert">
      <div className="hitl-header">
        <div className="hitl-title-group">
          <span className="pill warn caps">
            {isQuestion ? 'Agent Question' : `Approval Required: ${approval.tool_name}`}
          </span>
          {isQuestion ? (
            <MessageCircleQuestion size={15} style={{ color: 'var(--warning-text)' }} />
          ) : (
            <ShieldAlert size={15} style={{ color: 'var(--warning-text)' }} />
          )}
          <span className="mono" style={{ color: 'var(--text-muted)' }}>
            {approval.call_id}
          </span>
        </div>
        <span className="hitl-status">
          <span className="status-dot warn" />
          awaiting_human
        </span>
      </div>

      <div className="hitl-reason">{approval.reason}</div>

      {!isQuestion && approval.raw_arguments && (
        <pre className="code-well">{approval.raw_arguments}</pre>
      )}

      {isQuestion ? (
        <div style={{ display: 'flex', flexDirection: 'column', gap: 8 }}>
          {approval.options.length > 0 && (
            <div className="hitl-actions">
              {approval.options.map((opt) => (
                <button
                  key={opt}
                  type="button"
                  className="btn"
                  disabled={busy}
                  onClick={() => onResolve(approval.call_id, 'answer', opt)}
                >
                  {opt}
                </button>
              ))}
            </div>
          )}
          <div className="hitl-actions">
            <input
              type="text"
              className="text-input"
              style={{ flex: 1, minWidth: 200 }}
              placeholder="Type your response to resume..."
              value={reply}
              onChange={(e) => setReply(e.target.value)}
            />
            <button
              type="button"
              className="btn primary"
              disabled={busy || !reply.trim()}
              onClick={() => {
                onResolve(approval.call_id, 'answer', reply.trim());
                setReply('');
              }}
            >
              Submit Answer
            </button>
          </div>
        </div>
      ) : (
        <div className="hitl-actions">
          <button
            type="button"
            className="btn primary"
            disabled={busy}
            onClick={() => onResolve(approval.call_id, 'approve_once')}
          >
            <Check size={14} />
            Approve Once
          </button>
          <button
            type="button"
            className="btn"
            disabled={busy}
            onClick={() => onResolve(approval.call_id, 'approve_session')}
          >
            <CheckCheck size={14} />
            Approve Session
          </button>
          <button
            type="button"
            className="btn danger"
            disabled={busy}
            onClick={() => onResolve(approval.call_id, 'deny', 'Denied in workbench')}
          >
            <X size={14} />
            Deny
          </button>
        </div>
      )}
    </section>
  );
}
