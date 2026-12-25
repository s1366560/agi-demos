import React, { useEffect, useMemo, useRef, useState } from 'react';
import { Check, CheckCheck, MessageCircleQuestion, ShieldAlert, X } from 'lucide-react';

import { useI18n } from '@agistack/plugin-ui-sdk';
import { translateLocal } from './locale';

import type { PendingApprovalDto } from '@agistack/plugin-contracts/generated/PendingApprovalDto';

export interface ResolveApprovalOutcome {
  ok: boolean;
  code?: string;
  message?: string;
  operationId?: string;
}

export interface ApprovalCardProps {
  approval: PendingApprovalDto;
  busy?: boolean;
  onResolve: (
    callId: string,
    decision: string,
    text?: string,
  ) => void | ResolveApprovalOutcome | Promise<void | ResolveApprovalOutcome>;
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
  const zh = locale === 'zh-CN';
  const [reply, setReply] = useState('');
  const [denyReason, setDenyReason] = useState('');
  const [localBusy, setLocalBusy] = useState(false);
  const [feedback, setFeedback] = useState<{ kind: 'status' | 'error'; text: string } | null>(null);
  const inFlightRef = useRef(false);
  const mountedRef = useRef(true);
  const isQuestion = approval.kind === 'ask_user';
  const isBusy = busy || localBusy;

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);

  useEffect(() => {
    setReply('');
    setDenyReason('');
    setLocalBusy(false);
    setFeedback(null);
    inFlightRef.current = false;
  }, [approval.call_id]);

  const formattedArgs = useMemo(
    () =>
      !isQuestion && approval.raw_arguments
        ? formatApprovalArguments(approval.tool_name, approval.raw_arguments)
        : '',
    [approval.raw_arguments, approval.tool_name, isQuestion],
  );

  const submitQuestionAnswer = async (text: string, clearReplyOnSuccess: boolean): Promise<void> => {
    const trimmed = text.trim();
    if (isBusy || inFlightRef.current || !trimmed) return;
    inFlightRef.current = true;
    setLocalBusy(true);
    setFeedback(null);
    try {
      const result = await onResolve(approval.call_id, 'answer', trimmed);
      if (!mountedRef.current) return;
      if (result && typeof result === 'object' && 'ok' in result) {
        if (result.ok) {
          if (clearReplyOnSuccess) setReply('');
          setFeedback({
            kind: 'status',
            text:
              result.message ||
              (zh
                ? '回复已接收，正在原会话继续处理。'
                : 'Reply received; continuing in this session.'),
          });
        } else {
          setFeedback({
            kind: 'error',
            text:
              result.message ||
              (zh
                ? '回复未能提交，已保留当前草稿。'
                : 'Reply could not be submitted. Your draft has been kept.'),
          });
        }
      } else if (clearReplyOnSuccess) {
        setReply('');
      }
    } catch {
      if (!mountedRef.current) return;
      setFeedback({
        kind: 'error',
        text: zh
          ? '回复提交失败，已保留当前草稿。'
          : 'Reply submission failed. Your draft has been kept.',
      });
    } finally {
      inFlightRef.current = false;
      if (mountedRef.current) setLocalBusy(false);
    }
  };

  useEffect(() => {
    if (isQuestion || isBusy) return undefined;
    const handleKeyDown = (e: KeyboardEvent): void => {
      if (e.isComposing || e.keyCode === 229) return;
      if (e.key === 'Escape') {
        e.preventDefault();
        const reason = denyReason.trim();
        void onResolve(approval.call_id, 'deny', reason || undefined);
        return;
      }
      if (e.key === 'Enter' && !e.shiftKey && !e.metaKey && !e.ctrlKey && !e.altKey) {
        const tag = (e.target as HTMLElement | null)?.tagName;
        if (tag === 'INPUT' || tag === 'TEXTAREA' || tag === 'SELECT' || tag === 'BUTTON') return;
        e.preventDefault();
        void onResolve(approval.call_id, 'approve_once');
      }
    };
    window.addEventListener('keydown', handleKeyDown);
    return () => window.removeEventListener('keydown', handleKeyDown);
  }, [approval.call_id, denyReason, isBusy, isQuestion, onResolve]);

  const cardLabel = isQuestion
    ? t('hitl.agentQuestion')
    : t('hitl.approvalRequired', { tool: approval.tool_name });

  return (
    <section
      className={`hitl-banner ${isBusy ? 'busy' : ''}`.trim()}
      role={isQuestion ? 'region' : 'alert'}
      aria-label={cardLabel}
      aria-busy={isBusy || undefined}
      data-testid={`approval-card-${approval.call_id}`}
    >
      <div className="hitl-header">
        <div className="hitl-title-group">
          <span className="pill warn caps">{cardLabel}</span>
          {isQuestion ? (
            <MessageCircleQuestion size={15} style={{ color: 'var(--warning-text)', flexShrink: 0 }} />
          ) : (
            <ShieldAlert size={15} style={{ color: 'var(--warning-text)', flexShrink: 0 }} />
          )}
          <span className="mono hitl-call-id" style={{ color: 'var(--text-muted)' }}>
            {approval.call_id}
          </span>
        </div>
        <span className="hitl-status">
          <span className="status-dot warn" />
          {isBusy ? t('hitl.resolving') : t('hitl.awaitingHuman')}
        </span>
      </div>

      <div className="hitl-reason">{approval.reason}</div>

      {formattedArgs && <pre className="code-well">{formattedArgs}</pre>}

      {isQuestion ? (
        <div className="hitl-question-body">
          {approval.options.length > 0 && (
            <div className="hitl-question-options" role="group" aria-label={cardLabel}>
              {approval.options.map((opt, idx) => (
                <button
                  key={`${idx}-${opt}`}
                  type="button"
                  className="btn hitl-option-btn"
                  disabled={isBusy}
                  onClick={() => void submitQuestionAnswer(opt, false)}
                >
                  {opt}
                </button>
              ))}
            </div>
          )}
          <form
            className="hitl-question-form"
            onSubmit={(e) => {
              e.preventDefault();
              void submitQuestionAnswer(reply, true);
            }}
          >
            <input
              type="text"
              className="text-input hitl-question-input"
              aria-label={t('hitl.answerPlaceholder')}
              placeholder={t('hitl.answerPlaceholder')}
              value={reply}
              disabled={isBusy}
              onChange={(e) => setReply(e.target.value)}
              onKeyDown={(e) => {
                if ((e.nativeEvent.isComposing || e.keyCode === 229) && e.key === 'Enter') {
                  e.preventDefault();
                }
              }}
            />
            <button
              type="submit"
              className="btn primary hitl-submit-btn"
              disabled={isBusy || !reply.trim()}
            >
              {isBusy ? t('hitl.resolving') : t('hitl.submitAnswer')}
            </button>
          </form>
          {feedback && (
            <div
              className={`hitl-feedback ${feedback.kind}`}
              role={feedback.kind === 'error' ? 'alert' : 'status'}
              aria-live={feedback.kind === 'error' ? 'assertive' : 'polite'}
              data-testid="hitl-question-feedback"
            >
              {feedback.text}
            </div>
          )}
        </div>
      ) : (
        <div style={{ display: 'flex', flexDirection: 'column', gap: 8 }}>
          <div className="hitl-actions">
            <button
              type="button"
              className="btn primary"
              disabled={isBusy}
              onClick={() => void onResolve(approval.call_id, 'approve_once')}
            >
              <Check size={14} />
              {t('hitl.approveOnce')}
            </button>
            <button
              type="button"
              className="btn"
              disabled={isBusy}
              onClick={() => void onResolve(approval.call_id, 'approve_session')}
            >
              <CheckCheck size={14} />
              {t('hitl.approveSession')}
            </button>
            <input
              type="text"
              className="text-input"
              style={{ flex: '1 1 160px', minWidth: 0, maxWidth: '100%' }}
              aria-label={translateLocal('hitl.denyReasonPlaceholder', locale, t)}
              placeholder={translateLocal('hitl.denyReasonPlaceholder', locale, t)}
              value={denyReason}
              disabled={isBusy}
              onChange={(e) => setDenyReason(e.target.value)}
            />
            <button
              type="button"
              className="btn danger"
              disabled={isBusy}
              onClick={() => {
                const reason = denyReason.trim();
                void onResolve(approval.call_id, 'deny', reason || undefined);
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

