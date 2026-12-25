import React, { useEffect, useId, useMemo, useRef, useState } from 'react';
import { Check, CheckCheck, MessageCircleQuestion, ShieldAlert, X } from 'lucide-react';

import { useI18n } from '@agistack/plugin-ui-sdk';
import {
  askUserCopy,
  classifyAskUserResolveError,
  isResolveApprovalOutcome,
  type ResolveApprovalOutcome,
} from './askUserFeedback';
import { translateLocal } from './locale';

import type { PendingApprovalDto } from '@agistack/plugin-contracts/generated/PendingApprovalDto';

export interface ApprovalCardFeedback {
  readonly tone: 'status' | 'error';
  readonly text: string;
}

export interface ApprovalCardProps {
  approval: PendingApprovalDto;
  busy?: boolean;
  draft?: string;
  onDraftChange?: (value: string) => void;
  feedback?: ApprovalCardFeedback | null;
  onFeedbackChange?: (feedback: ApprovalCardFeedback | null) => void;
  onDismiss?: () => void;
  onResolve: (
    callId: string,
    decision: string,
    text?: string,
  ) => void | ResolveApprovalOutcome | Promise<ResolveApprovalOutcome | void>;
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
  draft,
  onDraftChange,
  feedback,
  onFeedbackChange,
  onDismiss,
  onResolve,
}: ApprovalCardProps): React.JSX.Element {
  const { t, locale } = useI18n();
  const [uncontrolledReply, setUncontrolledReply] = useState('');
  const [uncontrolledFeedback, setUncontrolledFeedback] = useState<ApprovalCardFeedback | null>(null);
  const [localBusy, setLocalBusy] = useState(false);
  const [denyReason, setDenyReason] = useState('');
  const inFlightRef = useRef(false);
  const mountedRef = useRef(true);
  const generationRef = useRef(0);
  const inputId = useId();
  const feedbackId = useId();
  const isQuestion = approval.kind === 'ask_user';
  const copy = useMemo(() => askUserCopy(locale), [locale]);
  const effectiveBusy = busy || localBusy;
  const currentReply = draft !== undefined ? draft : uncontrolledReply;
  const activeFeedback = feedback !== undefined ? feedback : uncontrolledFeedback;
  const isFeedbackControlled = feedback !== undefined;
  const isQuestionReceived = isQuestion && activeFeedback?.tone === 'status';

  const updateReply = (next: string): void => {
    if (draft === undefined) setUncontrolledReply(next);
    onDraftChange?.(next);
  };

  const updateFeedback = (next: ApprovalCardFeedback | null): void => {
    if (!isFeedbackControlled) setUncontrolledFeedback(next);
    onFeedbackChange?.(next);
  };

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      generationRef.current += 1;
    };
  }, []);

  // Reset local state and invalidate any stale in-flight promise when a standalone
  // caller swaps approval identity without changing key (P1-3 / P2-2).
  useEffect(() => {
    generationRef.current += 1;
    inFlightRef.current = false;
    setLocalBusy(false);
    setUncontrolledReply('');
    setUncontrolledFeedback(null);
    setDenyReason('');
  }, [approval.session_id, approval.call_id]);

  const formattedArgs = useMemo(
    () =>
      !isQuestion && approval.raw_arguments
        ? formatApprovalArguments(approval.tool_name, approval.raw_arguments)
        : '',
    [approval.raw_arguments, approval.tool_name, isQuestion],
  );

  const submitQuestionReply = async (
    text: string,
    clearCustomDraftOnSuccess: boolean,
  ): Promise<void> => {
    const trimmed = text.trim();
    if (!trimmed || effectiveBusy || inFlightRef.current) return;
    const gen = generationRef.current;
    inFlightRef.current = true;
    setLocalBusy(true);
    if (!isFeedbackControlled) setUncontrolledFeedback(null);
    try {
      const outcome = await onResolve(approval.call_id, 'answer', trimmed);
      if (!mountedRef.current || generationRef.current !== gen) return;
      if (isResolveApprovalOutcome(outcome)) {
        if (outcome.status === 'submitted') {
          if (clearCustomDraftOnSuccess && draft === undefined) setUncontrolledReply('');
          if (!isFeedbackControlled) {
            setUncontrolledFeedback({ tone: 'status', text: outcome.message ?? copy.received });
          }
        } else if (!isFeedbackControlled) {
          setUncontrolledFeedback({
            tone: 'error',
            text:
              outcome.message ??
              (outcome.status === 'unconfirmed' ? copy.unconfirmed : copy.notSubmittedStale),
          });
        }
      } else if (clearCustomDraftOnSuccess && draft === undefined) {
        setUncontrolledReply('');
      }
    } catch (err) {
      if (!mountedRef.current || generationRef.current !== gen) return;
      if (!isFeedbackControlled) {
        const classified = classifyAskUserResolveError(err, locale);
        setUncontrolledFeedback({ tone: 'error', text: classified.message ?? copy.unconfirmed });
      }
    } finally {
      if (generationRef.current === gen) {
        inFlightRef.current = false;
        if (mountedRef.current) setLocalBusy(false);
      }
    }
  };

  const handleQuestionFormSubmit = (e: React.FormEvent<HTMLFormElement>): void => {
    e.preventDefault();
    void submitQuestionReply(currentReply, true);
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
      className={`hitl-banner ${effectiveBusy ? 'busy' : ''}`.trim()}
      role={isQuestion ? 'region' : 'alert'}
      aria-label={isQuestion ? t('hitl.agentQuestion') : undefined}
      aria-busy={effectiveBusy || undefined}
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
            <MessageCircleQuestion
              size={15}
              aria-hidden="true"
              style={{ color: 'var(--warning-text)' }}
            />
          ) : (
            <ShieldAlert
              size={15}
              aria-hidden="true"
              style={{ color: 'var(--warning-text)' }}
            />
          )}
          <span className="mono hitl-call-id" style={{ color: 'var(--text-muted)' }}>
            {approval.call_id}
          </span>
        </div>
        <span className="hitl-status">
          <span className="status-dot warn" />
          {isQuestion
            ? isQuestionReceived
              ? copy.receivedStatus
              : effectiveBusy
                ? copy.submitting
                : copy.awaitingReply
            : busy
              ? t('hitl.resolving')
              : t('hitl.awaitingHuman')}
        </span>
      </div>

      <div className="hitl-reason">{approval.reason}</div>

      {formattedArgs && <pre className="code-well">{formattedArgs}</pre>}

      {isQuestion ? (
        <div className="hitl-question-body">
          {approval.options.length > 0 && (
            <div className="hitl-question-options">
              {approval.options.map((opt, idx) => (
                <button
                  key={`${idx}-${opt}`}
                  type="button"
                  className="btn hitl-option-btn"
                  disabled={effectiveBusy}
                  onClick={() => void submitQuestionReply(opt, false)}
                >
                  {opt}
                </button>
              ))}
            </div>
          )}
          <form className="hitl-question-form" onSubmit={handleQuestionFormSubmit}>
            <label htmlFor={inputId} className="hitl-visually-hidden">
              {copy.answerLabel}
            </label>
            <input
              id={inputId}
              name="ask_user_reply"
              type="text"
              className="text-input hitl-question-input"
              enterKeyHint="send"
              placeholder={copy.answerPlaceholder}
              value={currentReply}
              disabled={effectiveBusy}
              aria-invalid={activeFeedback?.tone === 'error' ? true : undefined}
              aria-describedby={activeFeedback ? feedbackId : undefined}
              onChange={(e) => {
                updateReply(e.target.value);
                if (activeFeedback) updateFeedback(null);
              }}
              onKeyDown={(e) => {
                if (e.key === 'Enter') {
                  e.preventDefault();
                  if (e.nativeEvent.isComposing || e.keyCode === 229) return;
                  e.currentTarget.form?.requestSubmit();
                }
              }}
            />
            <button
              type="submit"
              className="btn primary hitl-submit-btn"
              disabled={effectiveBusy || !currentReply.trim()}
            >
              {isQuestionReceived
                ? copy.receivedStatus
                : effectiveBusy
                  ? copy.submitting
                  : t('hitl.submitAnswer')}
            </button>
          </form>
          {(activeFeedback || (onDismiss && !effectiveBusy)) && (
            <div className="hitl-feedback-row">
              {activeFeedback && (
                <p
                  id={feedbackId}
                  className={`hitl-feedback ${activeFeedback.tone === 'error' ? 'error' : 'info'}`}
                  role={activeFeedback.tone === 'error' ? 'alert' : 'status'}
                  data-testid="hitl-question-feedback"
                >
                  {activeFeedback.text}
                </p>
              )}
              {onDismiss && !effectiveBusy && (
                <button
                  type="button"
                  className="btn ghost sm"
                  data-testid="hitl-question-dismiss"
                  onClick={onDismiss}
                >
                  {copy.dismissNotice}
                </button>
              )}
            </div>
          )}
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
