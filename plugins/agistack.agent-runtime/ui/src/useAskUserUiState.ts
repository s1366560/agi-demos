import { useCallback, useEffect, useMemo, useState } from 'react';

import type { PendingApprovalDto } from '@agistack/plugin-contracts/generated/PendingApprovalDto';
import type { ApprovalCardFeedback } from './ApprovalCard';
import {
  askUserCopy,
  classifyAskUserResolveError,
  isResolveApprovalOutcome,
  type ResolveApprovalOutcome,
} from './askUserFeedback';

export type ResolveApprovalHandler = (
  callId: string,
  decision: string,
  text?: string,
) => void | ResolveApprovalOutcome | Promise<ResolveApprovalOutcome | void>;

export interface AskUserUiState {
  readonly visibleApprovals: PendingApprovalDto[];
  readonly draftFor: (callId: string) => string;
  readonly feedbackFor: (callId: string) => ApprovalCardFeedback | null;
  readonly setDraftFor: (callId: string, value: string) => void;
  readonly setFeedbackFor: (callId: string, next: ApprovalCardFeedback | null) => void;
  readonly canDismiss: (callId: string) => boolean;
  readonly dismiss: (callId: string) => void;
  readonly resolveApproval: (
    approval: PendingApprovalDto,
    decision: string,
    text?: string,
  ) => Promise<ResolveApprovalOutcome | void>;
}

/**
 * Pure UI presentation state for `ask_user` cards inside `ChatWorkbench`.
 *
 * Keeps unsubmitted drafts and honest inline status/error feedback visible
 * across transient `approvalsBySession` refreshes (including network failures
 * where `listApprovals` cannot restore the card) without modifying shared
 * `tool_approval`, `sessionStore`, `RecoveryStore`, or backend execution paths.
 */
export function useAskUserUiState(
  activeSessionId: string | null,
  approvals: readonly PendingApprovalDto[],
  resolvingIds: ReadonlySet<string>,
  locale: string,
  onResolveApproval?: ResolveApprovalHandler,
): AskUserUiState {
  const [drafts, setDrafts] = useState<Record<string, string>>({});
  const [feedback, setFeedback] = useState<Record<string, ApprovalCardFeedback | null>>({});
  const [retained, setRetained] = useState<Record<string, PendingApprovalDto>>({});
  const [inflight, setInflight] = useState<Record<string, boolean>>({});

  const keyFor = useCallback(
    (callId: string): string => `${activeSessionId ?? ''}:${callId}`,
    [activeSessionId],
  );

  const liveAskCallIds = useMemo(
    () => new Set(approvals.filter((ap) => ap.kind === 'ask_user').map((ap) => ap.call_id)),
    [approvals],
  );

  // Drop retained fallback entries once the live approvals list contains the same call_id.
  useEffect(() => {
    if (!activeSessionId || liveAskCallIds.size === 0) return;
    setRetained((prev) => {
      let changed = false;
      const next = { ...prev };
      for (const cid of liveAskCallIds) {
        const k = keyFor(cid);
        if (k in next) {
          delete next[k];
          changed = true;
        }
      }
      return changed ? next : prev;
    });
  }, [activeSessionId, keyFor, liveAskCallIds]);

  const visibleApprovals = useMemo(() => {
    const base = approvals.filter(
      (ap) => ap.kind === 'ask_user' || !resolvingIds.has(ap.call_id),
    );
    if (!activeSessionId) return base;
    const present = new Set(base.map((ap) => ap.call_id));
    const prefix = `${activeSessionId}:`;
    const extras: PendingApprovalDto[] = [];
    for (const [k, ap] of Object.entries(retained)) {
      if (k.startsWith(prefix) && !present.has(ap.call_id)) {
        extras.push(ap);
      }
    }
    return extras.length > 0 ? [...base, ...extras] : base;
  }, [activeSessionId, approvals, resolvingIds, retained]);

  const draftFor = useCallback(
    (callId: string): string => drafts[keyFor(callId)] ?? '',
    [drafts, keyFor],
  );

  const feedbackFor = useCallback(
    (callId: string): ApprovalCardFeedback | null => feedback[keyFor(callId)] ?? null,
    [feedback, keyFor],
  );

  const setDraftFor = useCallback(
    (callId: string, value: string): void => {
      const k = keyFor(callId);
      setDrafts((prev) => (prev[k] === value ? prev : { ...prev, [k]: value }));
    },
    [keyFor],
  );

  const setFeedbackFor = useCallback(
    (callId: string, next: ApprovalCardFeedback | null): void => {
      const k = keyFor(callId);
      setFeedback((prev) => ({ ...prev, [k]: next }));
    },
    [keyFor],
  );

  const canDismiss = useCallback(
    (callId: string): boolean => {
      const k = keyFor(callId);
      return Boolean(retained[k]) && !liveAskCallIds.has(callId) && !inflight[k];
    },
    [inflight, keyFor, liveAskCallIds, retained],
  );

  const dismiss = useCallback(
    (callId: string): void => {
      const k = keyFor(callId);
      setRetained((prev) => {
        if (!(k in prev)) return prev;
        const next = { ...prev };
        delete next[k];
        return next;
      });
      setFeedback((prev) => ({ ...prev, [k]: null }));
    },
    [keyFor],
  );

  const resolveApproval = useCallback(
    async (
      approval: PendingApprovalDto,
      decision: string,
      text?: string,
    ): Promise<ResolveApprovalOutcome | void> => {
      if (approval.kind !== 'ask_user') {
        return onResolveApproval?.(approval.call_id, decision, text);
      }
      const k = keyFor(approval.call_id);
      const copy = askUserCopy(locale);
      setInflight((prev) => ({ ...prev, [k]: true }));
      setRetained((prev) => ({ ...prev, [k]: approval }));
      setFeedback((prev) => ({ ...prev, [k]: null }));
      try {
        const outcome = await onResolveApproval?.(approval.call_id, decision, text);
        if (isResolveApprovalOutcome(outcome)) {
          if (outcome.status === 'submitted') {
            setDrafts((prev) => ({ ...prev, [k]: '' }));
            setFeedback((prev) => ({
              ...prev,
              [k]: { tone: 'status', text: outcome.message ?? copy.received },
            }));
            setRetained((prev) => {
              if (!(k in prev)) return prev;
              const next = { ...prev };
              delete next[k];
              return next;
            });
          } else {
            setFeedback((prev) => ({
              ...prev,
              [k]: {
                tone: 'error',
                text:
                  outcome.message ??
                  (outcome.status === 'unconfirmed' ? copy.unconfirmed : copy.notSubmittedStale),
              },
            }));
          }
          return outcome;
        }
        setDrafts((prev) => ({ ...prev, [k]: '' }));
        setRetained((prev) => {
          if (!(k in prev)) return prev;
          const next = { ...prev };
          delete next[k];
          return next;
        });
        return outcome;
      } catch (err) {
        const classified = classifyAskUserResolveError(err, locale);
        setFeedback((prev) => ({
          ...prev,
          [k]: { tone: 'error', text: classified.message ?? copy.unconfirmed },
        }));
        return classified;
      } finally {
        setInflight((prev) => {
          if (!(k in prev)) return prev;
          const next = { ...prev };
          delete next[k];
          return next;
        });
      }
    },
    [keyFor, locale, onResolveApproval],
  );

  return {
    visibleApprovals,
    draftFor,
    feedbackFor,
    setDraftFor,
    setFeedbackFor,
    canDismiss,
    dismiss,
    resolveApproval,
  };
}
