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
    <div className="hitl-banner" role="alert" style={{ flexDirection: 'column', alignItems: 'stretch', gap: 10 }}>
      <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center', gap: 8 }}>
        <span style={{ display: 'inline-flex', alignItems: 'center', gap: 8, fontWeight: 600 }}>
          {isQuestion ? <MessageCircleQuestion size={16} /> : <ShieldAlert size={16} />}
          <span>{isQuestion ? 'Agent Question' : `Approval Required: ${approval.tool_name}`}</span>
        </span>
        <span className="mono" style={{ fontSize: 11, opacity: 0.8 }}>
          {approval.call_id}
        </span>
      </div>

      <div style={{ fontSize: 13 }}>{approval.reason}</div>

      {!isQuestion && approval.raw_arguments && (
        <pre
          className="mono"
          style={{
            margin: 0,
            padding: '8px 10px',
            borderRadius: 6,
            background: 'rgba(11, 15, 23, 0.55)',
            fontSize: 12,
            overflowX: 'auto',
          }}
        >
          {approval.raw_arguments}
        </pre>
      )}

      {isQuestion ? (
        <div style={{ display: 'flex', flexDirection: 'column', gap: 8 }}>
          {approval.options.length > 0 && (
            <div style={{ display: 'flex', flexWrap: 'wrap', gap: 6 }}>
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
          <div style={{ display: 'flex', gap: 8 }}>
            <input
              type="text"
              className="text-input"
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
        <div style={{ display: 'flex', flexWrap: 'wrap', gap: 8 }}>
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
    </div>
  );
}
