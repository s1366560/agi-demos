import React, { useEffect, useMemo, useState } from 'react';
import { Check, CheckCheck, MessageCircleQuestion, ShieldAlert, X } from 'lucide-react';

import { useI18n } from '@agistack/plugin-ui-sdk';
import { translateLocal } from './locale';

import type { PendingApprovalDto } from '@agistack/plugin-contracts/generated/PendingApprovalDto';

export interface ApprovalCardProps {
  approval: PendingApprovalDto;
  busy?: boolean;
  onResolve: (callId: string, decision: string, text?: string) => void;
}

function formatApprovalArguments(toolName: string, rawArguments: string): string {
  const trimmed = rawArguments.trim();
  if (!trimmed) return '';
  try {
    const parsed = JSON.parse(trimmed) as unknown;
    if (parsed && typeof parsed === 'object' && !Array.isArray(parsed)) {
      const obj = parsed as Record<string, unknown>;
      const lower = toolName.toLowerCase();
      if (lower === 'bash' || lower === 'shell' || lower === 'exec') {
        const cmd =
          typeof obj.command === 'string'
            ? obj.command
            : typeof obj.cmd === 'string'
              ? obj.cmd
              : null;
        if (cmd && cmd.trim()) {
          return `$ ${cmd.trim()}`;
        }
      }
    }
    return JSON.stringify(parsed, null, 2);
  } catch {
    return trimmed;
  }
}

export function ApprovalCard({
  approval,
  busy = false,
  onResolve,
}: ApprovalCardProps): React.JSX.Element {
  const { t, locale } = useI18n();
  const [reply, setReply] = useState('');
  const [denyReason, setDenyReason] = useState('');
  const isQuestion = approval.kind === 'ask_user';

  const formattedArgs = useMemo(
    () =>
      !isQuestion && approval.raw_arguments
        ? formatApprovalArguments(approval.tool_name, approval.raw_arguments)
        : '',
    [approval.raw_arguments, approval.tool_name, isQuestion],
  );

  const submitAnswer = (): void => {
    const trimmed = reply.trim();
    if (busy || !trimmed) return;
    onResolve(approval.call_id, 'answer', trimmed);
    setReply('');
  };

  useEffect(() => {
    if (isQuestion || busy) return undefined;
    const handleKeyDown = (e: KeyboardEvent): void => {
      if (e.isComposing || e.keyCode === 229) return;
      if (e.key === 'Escape') {
        e.preventDefault();
        const reason = denyReason.trim();
        onResolve(approval.call_id, 'deny', reason || undefined);
        return;
      }
      if (e.key === 'Enter' && !e.shiftKey && !e.metaKey && !e.ctrlKey && !e.altKey) {
        const tag = (e.target as HTMLElement | null)?.tagName;
        if (tag === 'INPUT' || tag === 'TEXTAREA' || tag === 'SELECT' || tag === 'BUTTON') return;
        e.preventDefault();
        onResolve(approval.call_id, 'approve_once');
      }
    };
    window.addEventListener('keydown', handleKeyDown);
    return () => window.removeEventListener('keydown', handleKeyDown);
  }, [approval.call_id, busy, denyReason, isQuestion, onResolve]);

  return (
    <section
      className={`hitl-banner ${busy ? 'busy' : ''}`.trim()}
      role="alert"
      data-testid={`approval-card-${approval.call_id}`}
    >
      <div className="hitl-header">
        <div className="hitl-title-group">
          <span className="pill warn caps">
            {isQuestion
              ? t('hitl.agentQuestion')
              : t('hitl.approvalRequired', { tool: approval.tool_name })}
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
          {busy ? t('hitl.resolving') : t('hitl.awaitingHuman')}
        </span>
      </div>

      <div className="hitl-reason">{approval.reason}</div>

      {formattedArgs && <pre className="code-well">{formattedArgs}</pre>}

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
              placeholder={t('hitl.answerPlaceholder')}
              value={reply}
              disabled={busy}
              onChange={(e) => setReply(e.target.value)}
              onKeyDown={(e) => {
                if (e.nativeEvent.isComposing || e.keyCode === 229) return;
                if (e.key === 'Enter') {
                  e.preventDefault();
                  submitAnswer();
                }
              }}
            />
            <button
              type="button"
              className="btn primary"
              disabled={busy || !reply.trim()}
              onClick={submitAnswer}
            >
              {busy ? t('hitl.resolving') : t('hitl.submitAnswer')}
            </button>
          </div>
        </div>
      ) : (
        <div style={{ display: 'flex', flexDirection: 'column', gap: 8 }}>
          <div className="hitl-actions">
            <button
              type="button"
              className="btn primary"
              disabled={busy}
              onClick={() => onResolve(approval.call_id, 'approve_once')}
            >
              <Check size={14} />
              {t('hitl.approveOnce')}
            </button>
            <button
              type="button"
              className="btn"
              disabled={busy}
              onClick={() => onResolve(approval.call_id, 'approve_session')}
            >
              <CheckCheck size={14} />
              {t('hitl.approveSession')}
            </button>
            <input
              type="text"
              className="text-input"
              style={{ flex: 1, minWidth: 180 }}
              aria-label={translateLocal('hitl.denyReasonPlaceholder', locale, t)}
              placeholder={translateLocal('hitl.denyReasonPlaceholder', locale, t)}
              value={denyReason}
              disabled={busy}
              onChange={(e) => setDenyReason(e.target.value)}
            />
            <button
              type="button"
              className="btn danger"
              disabled={busy}
              onClick={() => {
                const reason = denyReason.trim();
                onResolve(approval.call_id, 'deny', reason || undefined);
              }}
            >
              <X size={14} />
              {t('hitl.deny')}
            </button>
          </div>
          <span style={{ fontSize: 11, color: 'var(--text-muted)' }}>
            {translateLocal('hitl.shortcutsHint', locale, t)}
          </span>
        </div>
      )}
    </section>
  );
}
