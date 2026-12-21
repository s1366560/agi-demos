import { useRef, useState } from 'react';

import type { AgentToolOutcome } from '@agistack/plugin-contracts/generated/AgentToolOutcome';
import type { AgentToolReviewRequest } from '@agistack/plugin-contracts/generated/AgentToolReviewRequest';
import type { OperationReceipt } from '@agistack/plugin-contracts/generated/OperationReceipt';
import type { PluginUiSdk } from '@agistack/plugin-ui-sdk';
import { useI18n } from '@agistack/plugin-ui-sdk';
import { translateLocal } from './locale';
import './ToolReview.css';

interface Props {
  sessionId: string;
  operationId: string;
  routes: Pick<PluginUiSdk['routes'], 'fetch'>;
}

export function ToolReview({ sessionId, operationId, routes }: Props) {
  const { t, locale } = useI18n();
  const tr = (key: Parameters<typeof translateLocal>[0]) => translateLocal(key, locale, t);
  const [receipt, setReceipt] = useState<OperationReceipt>();
  const [outcome, setOutcome] = useState<AgentToolOutcome | ''>('');
  const [text, setText] = useState('');
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState(false);
  const submission = useRef<AgentToolReviewRequest | undefined>(undefined);
  const path = '/operations/' + encodeURIComponent(operationId);
  const review = receipt?.tool_review;
  const labels: Record<AgentToolOutcome, string> = {
    verified: tr('toolReview.outcome.verified'),
    unsatisfactory: tr('toolReview.outcome.unsatisfactory'),
    not_executed: tr('toolReview.outcome.not_executed'),
    uncertain: tr('toolReview.outcome.uncertain'),
  };

  async function update(action?: AgentToolReviewRequest['action']) {
    if (busy) return;
    setBusy(true);
    setError(false);
    try {
      let next: OperationReceipt;
      if (!action) {
        next = await routes.fetch<OperationReceipt>(path + '?session_id=' + encodeURIComponent(sessionId));
      } else {
        if (receipt?.revision == null || !review || review.tracking_stopped) return;
        const evidence = text.trim();
        if (action === 'review_evidence' && (!outcome || !evidence)) return;
        const previous = submission.current;
        const body: AgentToolReviewRequest = {
          session_id: sessionId,
          expected_revision: receipt.revision,
          call_id: review.call_id,
          action,
          review_id: previous?.review_id ?? crypto.randomUUID(),
          ...(action === 'review_evidence' && outcome ? { outcome, evidence } : {}),
        };
        if (previous && JSON.stringify(previous) !== JSON.stringify(body)) body.review_id = crypto.randomUUID();
        submission.current = body;
        next = await routes.fetch<OperationReceipt>(path + '/review', {
          method: 'POST', body: JSON.stringify(body),
        });
      }
      if (next.operation_id !== operationId || next.session_id !== sessionId ||
          next.status !== 'unknown' || !next.tool_review || next.revision == null) {
        setError(true);
        return;
      }
      setReceipt(next);
      if (action) {
        submission.current = undefined;
        setOutcome('');
        setText('');
      }
    } catch {
      setError(true);
    } finally {
      setBusy(false);
    }
  }

  return <div className="tool-review">
    {error && <p role="alert">{tr('toolReview.verifyError')}</p>}
    {review?.tracking_stopped
      ? <p>{tr('toolReview.trackingStopped')}</p>
      : <>
        {(!review || error) && <button type="button" className="btn sm" disabled={busy}
          onClick={() => void update()}>{tr('toolReview.reviewEvidence')}</button>}
        {review && <fieldset disabled={busy}>
          <legend>{tr('toolReview.manualReview')} · {review.call_id}</legend>
          {review.outcome && <p>{tr('toolReview.evidenceSaved')} · {labels[review.outcome]}</p>}
          <select className="text-input" value={outcome} aria-label={tr('toolReview.outcomeLabel')}
            onChange={e => setOutcome(e.target.value as AgentToolOutcome | '')}>
            <option value="">{tr('toolReview.chooseOutcome')}</option>
            {Object.entries(labels).map(([id, label]) => <option key={id} value={id}>{label}</option>)}
          </select>
          <textarea className="text-input" maxLength={2000} value={text}
            aria-label={tr('toolReview.evidenceLabel')} onChange={e => setText(e.target.value)}
            placeholder={tr('toolReview.evidencePlaceholder')} />
          <small>{tr('toolReview.evidenceHint')}</small>
          <div className="turn-error-actions">
            <button className="btn sm" type="button" disabled={!outcome || !text.trim()}
              onClick={() => void update('review_evidence')}>{tr('toolReview.saveReview')}</button>
            <button className="btn sm" type="button" onClick={() => void update('stop_tracking')}>
              {tr('toolReview.stopTracking')}</button>
          </div>
        </fieldset>}
      </>}
  </div>;
}
