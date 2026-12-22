import { type ReactNode, useCallback, useEffect, useRef, useState } from 'react';
import type { AgentSupervisionRequest } from '@agistack/plugin-contracts/generated/AgentSupervisionRequest';
import type { OperationReceipt } from '@agistack/plugin-contracts/generated/OperationReceipt';
import type { SupervisionAction } from '@agistack/plugin-contracts/generated/SupervisionAction';
import { useI18n, type PluginUiSdk } from '@agistack/plugin-ui-sdk';
import { useSessionStore } from './sessionStore';
import { latestReceipt, operationPath, remotePause, reservedAction, reviewActions, reviewIssue, type ReviewState } from './supervision';
import { ToolReview } from './ToolReview';
import { ComposerGate } from './composer/ComposerGate';

const causes = new Map([
  ['SUPERVISOR_TIMEOUT', 'timeout'],
  ['SUPERVISOR_TRUNCATED', 'invalid'],
  ['SUPERVISOR_MISSING_VERDICT', 'invalid'],
  ['SUPERVISOR_INVALID_VERDICT', 'invalid'],
  ['SUPERVISOR_MULTIPLE_VERDICTS', 'invalid'],
  ['SUPERVISOR_RATE_LIMITED', 'rate'],
  ['SUPERVISOR_TRANSPORT_FAILED', 'network'],
  ['SUPERVISOR_PROVIDER_FAILURE', 'provider'],
  ['SUPERVISOR_AUTH_ERROR', 'auth'],
  ['SUPERVISOR_INSUFFICIENT_QUOTA', 'quota'],
  ['SUPERVISOR_ACCESS_DENIED', 'denied'],
  ['SUPERVISOR_ROUTE_UNAVAILABLE', 'route'],
  ['SUPERVISOR_HISTORY_UNAVAILABLE', 'history'],
  ['SUPERVISOR_REFUSAL', 'refusal'],
  ['SUPERVISOR_CONTEXT_WINDOW_EXCEEDED', 'context'],
]);
const triggers = new Set(['progress_check','doom_loop','after_correction','cost_ceiling']);

function ReviewDetails({review}: {review: ReviewState}) {
  const {t} = useI18n();
  const cause = review.failure ? causes.get(review.failure) ?? 'other' : 'missing';
  const details = [
    review.trigger && triggers.has(review.trigger) && t('supervision.trigger.' + review.trigger),
    review.retries != null && t('supervision.retry', {count: review.retries}),
    (review.failure || review.phase === 'unavailable') && t('supervision.cause.' + cause),
  ];
  return <span className="hitl-reason">{details.filter(Boolean).join(' · ')}</span>;
}

export function ReviewProgress({review}: {review: ReviewState}) {
  const {t} = useI18n();
  const [now, setNow] = useState(Date.now);
  const {deadline, retryAt, phase} = review;
  useEffect(() => {
    if (phase !== 'checking' || !deadline) return;
    const id = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(id);
  }, [phase, deadline]);
  if (phase === 'guided') return <p role="status">{t('supervision.guided')}</p>;
  if (phase !== 'checking') return null;
  const seconds = (ms: number) => Math.max(0, Math.ceil((ms - now) / 1000));
  return <div className="turn-terminal-notice" data-testid="supervision-progress">
    <div role="status">
      <strong>{t('supervision.checking')}</strong> · <ReviewDetails review={review} />
    </div>
    <div className="hitl-reason" role="timer">
      {retryAt && retryAt > now && t('supervision.next', {count: seconds(retryAt)}) + ' · '}
      {deadline && t('supervision.remaining', {count: seconds(deadline)}) + ' · '}
      {t('supervision.waiting')}
    </div>
  </div>;
}

type Props = {
  children: ReactNode;
  sessionId: string;
  operationId: string;
  routes: Pick<PluginUiSdk['routes'], 'fetch'>;
  review?: ReviewState;
  onReload?: (id: string) => void;
  onOpenModelsSettings?: () => void;
};

export function SupervisionPanel({children, sessionId, operationId, routes, review, onReload, onOpenModelsSettings}: Props) {
  const {t} = useI18n();
  const [guidance, setGuidance] = useState('');
  const [confirmed, setConfirmed] = useState(false);
  const [receipt, setReceipt] = useState<OperationReceipt>();
  const [busy, setBusy] = useState(true);
  const [error, setError] = useState<ReturnType<typeof reviewIssue>>();
  const writing = useRef(false);
  const generation = useRef(0);
  const connected = useSessionStore(s => s.wsConnected);
  const canReload = () => useSessionStore.getState().activeSessionId === sessionId;

  const check = useCallback(async () => {
    if (writing.current) return;
    const current = ++generation.current;
    setConfirmed(false);
    setBusy(true);
    setError(undefined);
    setReceipt(undefined);
    try {
      const next = await latestReceipt(routes, sessionId, operationId);
      if (current === generation.current) setReceipt(next);
    } catch (cause) {
      if (current === generation.current) setError(reviewIssue(cause, operationId));
    } finally {
      if (current === generation.current) setBusy(false);
    }
  }, [routes, sessionId, operationId]);

  useEffect(() => {
    void check();
    return () => { generation.current++; };
  }, [check]);
  const wasConnected = useRef(connected);
  useEffect(() => {
    if (connected && !wasConnected.current) void check();
    wasConnected.current = connected;
  }, [connected, check]);

  const isParent = receipt?.operation_id === operationId;
  // The final event can arrive before the operation journal commits the pause.
  const settleReads = useRef(0);
  useEffect(() => {
    if (!isParent || error || !receipt || !['accepted','running'].includes(receipt.status) ||
        settleReads.current >= 3) return;
    const timer = setTimeout(() => {
      settleReads.current++;
      void check();
    }, 250 * 2 ** settleReads.current);
    return () => clearTimeout(timer);
  }, [isParent, error, receipt, check]);

  const actions = !error && isParent && review ? reviewActions(review, receipt) : [];
  const reserved = reservedAction(receipt);
  const target = receipt?.supervision_target;
  const restriction = !error && isParent ? receipt?.supervision_restriction : undefined;
  const restrictionText = restriction && t('supervision.restriction.' + restriction);
  const checkModel = restriction === 'binding' ||
    (!!review?.failure && ['route','auth','quota','denied'].includes(causes.get(review.failure) ?? ''));
  const text = guidance.trim();
  const tooLong = new TextEncoder().encode(text).length > 2048;
  const enabled = (action: SupervisionAction) => !busy && (reserved === action || action === 'end_task' ||
    (!tooLong && (action !== 'guide' || !!text) && (!target || (confirmed && !!target.binding))));

  async function submit(action: SupervisionAction) {
    if (writing.current || !canReload() || receipt?.revision == null ||
        !actions.includes(action) || !enabled(action)) return;
    writing.current = true;
    const current = ++generation.current;
    setBusy(true);
    try {
      const request: AgentSupervisionRequest = {
        session_id: sessionId,
        expected_revision: receipt.revision,
        request_id: crypto.randomUUID(),
        action,
        ...(!reserved && action !== 'end_task' && text ? {guidance:text} : {}),
        ...(!reserved && action !== 'end_task' && target ? {confirmed_binding:target.binding} : {}),
      };
      const endpoint = reserved ? 'supervision_retry' : 'supervision';
      const child = await routes.fetch<OperationReceipt>(operationPath(operationId) + '/review?action=' + endpoint, {
        method:'POST', body:JSON.stringify(request),
      });
      if (current !== generation.current) return;
      if (child.session_id !== sessionId || !child.operation_id || child.operation_id === operationId ||
          (reserved ? child.operation_id !== receipt.successor_id :
            child.request_id && child.request_id !== request.request_id)) throw new Error();
      setReceipt(child);
      if (canReload()) onReload?.(sessionId);
    } catch (cause) {
      if (current === generation.current) setError(reviewIssue(cause, operationId));
    } finally {
      writing.current = false;
      if (current === generation.current) setBusy(false);
    }
  }

  if (!error && receipt && !isParent && ['completed','cancelled'].includes(receipt.status)) {
    // The paused turn keeps its awaiting_human history after the successor settles.
    return <><div role="status">{t('supervision.' + receipt.status)}</div>{children}</>;
  }
  if (!actions.length || !review) {
    const running = receipt && ['accepted','running','cancelling'].includes(receipt.status);
    const status = busy ? 'checkingReceipt' : error ?? (remotePause(receipt) ? 'remote'
      : running ? 'running' : review || !isParent ? 'updated' : 'unknown');
    return <ComposerGate><div className="hitl-actions">
      <span role="status">{restrictionText || t('supervision.' + status)}</span>
      {!busy && <button type="button" className="btn sm" onClick={() => {
        void check();
        if (canReload()) onReload?.(sessionId);
      }}>{t('supervision.inspect')}</button>}
      {!error && receipt?.status === 'unknown' && receipt.tool_review &&
        <ToolReview routes={routes} operationId={receipt.operation_id} sessionId={sessionId} />}
    </div></ComposerGate>;
  }

  if (reserved) return <ComposerGate><section className="hitl-banner supervision-panel" aria-busy={busy}>
    <div role="status">{t('supervision.reserved', {action:t('supervision.' + reserved)})}</div>
    <div className="hitl-actions">
      <button type="button" className="btn sm primary" disabled={busy} onClick={() => void submit(reserved)}>
        {t('supervision.continue')}
      </button>
      <button type="button" className="btn sm" disabled={busy} onClick={() => void check()}>
        {t('supervision.inspect')}
      </button>
    </div>
  </section></ComposerGate>;

  return <ComposerGate><section className="hitl-banner supervision-panel" data-testid="supervision-panel" aria-busy={busy}>
    <div role="status">
      <strong>{t('supervision.' + review.phase)}</strong>
      <div><ReviewDetails review={review} /></div>
      {restrictionText && <div>{restrictionText}</div>}
    </div>
    {actions.some(action => action !== 'end_task') && <>
      <label>
        {t('supervision.guidance')}
        {!actions.includes('guide') && <span className="hitl-reason"> · {t('supervision.optional')}</span>}
        <textarea value={guidance} rows={2} disabled={busy} aria-label={t('supervision.guidance')}
          aria-invalid={tooLong} onChange={event => setGuidance(event.target.value)} />
      </label>
      {tooLong && <span role="alert">{t('supervision.size')}</span>}
      {(actions.includes('skip_once') || actions.includes('guide')) &&
        <span className="hitl-reason">{t('supervision.explain')}</span>}
      {target && <label>
        <input type="checkbox" disabled={busy} checked={confirmed} onChange={event => setConfirmed(event.target.checked)} />
        {t('supervision.target', {provider:target.provider, model:target.model})}
      </label>}
    </>}
    <div className="hitl-actions">
      {checkModel && onOpenModelsSettings &&
        <button type="button" className="btn sm" disabled={busy} onClick={() => onOpenModelsSettings()}>
          {t('timeline.network.models')}
        </button>}
      {(checkModel || actions.every(action => action === 'end_task')) &&
        <button type="button" className="btn sm" disabled={busy} onClick={() => {
          void check();
          if (restriction === 'approval' && canReload()) onReload?.(sessionId);
        }}>
          {t('supervision.inspect')}
        </button>}
      {actions.map(action => <button type="button" key={action}
        className={'btn sm ' + (action === 'end_task' ? 'danger' : action === 'skip_once' ? '' : 'primary')}
        disabled={!enabled(action)} onClick={() => void submit(action)}>
        {t('supervision.' + action)}
      </button>)}
    </div>
  </section></ComposerGate>;
}
