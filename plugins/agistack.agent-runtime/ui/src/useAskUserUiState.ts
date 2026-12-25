import { useCallback, useEffect, useMemo, useRef, useState } from 'react';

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

export interface AskUserReceiptNotice {
  readonly callId: string;
  readonly text: string;
}

export interface AskUserUiState {
  readonly visibleApprovals: PendingApprovalDto[];
  readonly receiptNotice: AskUserReceiptNotice | null;
  readonly dismissReceiptNotice: () => void;
  readonly isBusy: (callId: string) => boolean;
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
 * Keeps unsubmitted drafts, honest inline receipt/error notices, and in-flight
 * or offline card visibility across transient `approvalsBySession` refreshes
 * without modifying shared `tool_approval`, `sessionStore`, `RecoveryStore`,
 * or backend execution paths.
 */
export function useAskUserUiState(
  activeSessionId: string | null,
  approvals: readonly PendingApprovalDto[],
  resolvingIds: ReadonlySet<string>,
  eventCount: number,
  locale: string,
  onResolveApproval?: ResolveApprovalHandler,
): AskUserUiState {
  const [drafts, setDrafts] = useState<Record<string, string>>({});
  const [feedback, setFeedback] = useState<Record<string, ApprovalCardFeedback | null>>({});
  const [retained, setRetained] = useState<Record<string, PendingApprovalDto>>({});
  const [inflight, setInflight] = useState<Record<string, boolean>>({});
  const [receiptsBySession, setReceiptsBySession] = useState<
    Record<string, { readonly callId: string; readonly text: string; readonly atEventCount: number }>
  >({});
  const inflightRef = useRef<Set<string>>(new Set());
  const eventCountRef = useRef(eventCount);
  eventCountRef.current = eventCount;

  const keyFor = useCallback(
    (callId: string): string => `${activeSessionId ?? ''}:${callId}`,
    [activeSessionId],
  );

  const liveAskCallIds = useMemo(
    () => new Set(approvals.filter((ap) => ap.kind === 'ask_user').map((ap) => ap.call_id)),
    [approvals],
  );

  // Drop retained fallback entries once the live approvals list contains the same
  // call_id AND no submission is currently in flight (P1-2).
  useEffect(() => {
    if (!activeSessionId || liveAskCallIds.size === 0) return;
    setRetained((prev) => {
      let changed = false;
      const next = { ...prev };
      for (const cid of liveAskCallIds) {
        const k = keyFor(cid);
        if (k in next && !inflight[k]) {
          delete next[k];
          changed = true;
        }
      }
      return changed ? next : prev;
    });
  }, [activeSessionId, inflight, keyFor, liveAskCallIds]);

  // Clear standalone receipt notice once new session events arrive in the active session.
  useEffect(() => {
    if (!activeSessionId) return;
    setReceiptsBySession((prev) => {
      const current = prev[activeSessionId];
      if (!current || eventCount <= current.atEventCount) return prev;
      const next = { ...prev };
      delete next[activeSessionId];
      return next;
    });
  }, [activeSessionId, eventCount]);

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

  // Surface standalone receipt notice after a consumed ask_user card unmounts (P1-4 / P1-1).
  const receiptNotice = useMemo<AskUserReceiptNotice | null>(() => {
    if (!activeSessionId) return null;
    const entry = receiptsBySession[activeSessionId];
    if (!entry || eventCount > entry.atEventCount) return null;
    if (visibleApprovals.some((ap) => ap.call_id === entry.callId)) return null;
    return { callId: entry.callId, text: entry.text };
  }, [activeSessionId, eventCount, receiptsBySession, visibleApprovals]);

  const dismissReceiptNotice = useCallback((): void => {
    if (!activeSessionId) return;
    setReceiptsBySession((prev) => {
      if (!(activeSessionId in prev)) return prev;
      const next = { ...prev };
      delete next[activeSessionId];
      return next;
    });
  }, [activeSessionId]);

  const isBusy = useCallback(
    (callId: string): boolean => Boolean(inflight[keyFor(callId)]),
    [inflight, keyFor],
  );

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
      const sid = activeSessionId ?? approval.session_id;
      const k = `${sid}:${approval.call_id}`;
      const copy = askUserCopy(locale);

      // Guard missing handler without wiping the user's draft (P2-2).
      if (!onResolveApproval) {
        const blocked: ResolveApprovalOutcome = {
          status: 'not_submitted',
          message: copy.notSubmittedBlocked,
        };
        setFeedback((prev) => ({ ...prev, [k]: { tone: 'error', text: copy.notSubmittedBlocked } }));
        return blocked;
      }

      // Guard concurrent submissions across unmount/remount or session switches (P1-3).
      if (inflightRef.current.has(k)) {
        return { status: 'not_submitted' };
      }

      // Snapshot the submitting session's event count BEFORE awaiting so durable
      // resumes and mid-flight session switches cannot leave a stuck or mis-scoped notice (P1-1).
      const startEventCount = eventCountRef.current;

      inflightRef.current.add(k);
      setInflight((prev) => ({ ...prev, [k]: true }));
      setRetained((prev) => ({ ...prev, [k]: approval }));
      setFeedback((prev) => ({ ...prev, [k]: null }));
      try {
        const outcome = await onResolveApproval(approval.call_id, decision, text);
        if (isResolveApprovalOutcome(outcome)) {
          if (outcome.status === 'submitted') {
            const receiptText = outcome.message ?? copy.received;
            setDrafts((prev) => ({ ...prev, [k]: '' }));
            setFeedback((prev) => ({
              ...prev,
              [k]: { tone: 'status', text: receiptText },
            }));
            setReceiptsBySession((prev) => ({
              ...prev,
              [sid]: {
                callId: approval.call_id,
                text: receiptText,
                atEventCount: startEventCount,
              },
            }));
            setRetained((prev) => {
              if (!(k in prev)) return prev;
              const next = { ...prev };
              delete next[k];
              return next;
            });
          } else {
            // Re-assert retention so an intermediate live refresh cannot drop the
            // card and hide the preserved draft / honest error notice (P1-2).
            setRetained((prev) => ({ ...prev, [k]: approval }));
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
        setRetained((prev) => ({ ...prev, [k]: approval }));
        setFeedback((prev) => ({
          ...prev,
          [k]: { tone: 'error', text: classified.message ?? copy.unconfirmed },
        }));
        return classified;
      } finally {
        inflightRef.current.delete(k);
        setInflight((prev) => {
          if (!(k in prev)) return prev;
          const next = { ...prev };
          delete next[k];
          return next;
        });
      }
    },
    [activeSessionId, locale, onResolveApproval],
  );

  return {
    visibleApprovals,
    receiptNotice,
    dismissReceiptNotice,
    isBusy,
    draftFor,
    feedbackFor,
    setDraftFor,
    setFeedbackFor,
    canDismiss,
    dismiss,
    resolveApproval,
  };
}
