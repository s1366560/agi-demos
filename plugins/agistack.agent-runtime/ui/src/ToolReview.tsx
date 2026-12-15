import { useRef, useState } from 'react';

import type { AgentToolOutcome } from '@agistack/plugin-contracts/generated/AgentToolOutcome';
import type { AgentToolReviewRequest } from '@agistack/plugin-contracts/generated/AgentToolReviewRequest';
import type { OperationReceipt } from '@agistack/plugin-contracts/generated/OperationReceipt';
import type { PluginUiSdk } from '@agistack/plugin-ui-sdk';
import { useI18n } from '@agistack/plugin-ui-sdk';
import './ToolReview.css';

interface Props {
  sessionId: string;
  operationId: string;
  routes: Pick<PluginUiSdk['routes'], 'fetch'>;
}

export function ToolReview({ sessionId, operationId, routes }: Props) {
  const zh = useI18n().locale === 'zh-CN';
  const [receipt, setReceipt] = useState<OperationReceipt>();
  const [outcome, setOutcome] = useState<AgentToolOutcome | ''>('');
  const [text, setText] = useState('');
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState(false);
  const submission = useRef<AgentToolReviewRequest | undefined>(undefined);
  const path = '/operations/' + encodeURIComponent(operationId);
  const review = receipt?.tool_review;
  const labels: Record<AgentToolOutcome, string> = {
    verified: zh ? '已执行，结果符合要求' : 'Executed as expected',
    unsatisfactory: zh ? '已执行，结果不符合要求' : 'Executed with unexpected results',
    not_executed: zh ? '已确认没有执行' : 'Confirmed not executed',
    uncertain: zh ? '仍然无法确认' : 'Still uncertain',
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
    {error && <p role="alert">{zh ? '无法核对最新记录，请重新查询。' : 'Could not verify the latest record. Check again.'}</p>}
    {review?.tracking_stopped
      ? <p>{zh ? '已停止跟进，执行结果仍未知。' : 'Tracking stopped. The execution outcome remains unknown.'}</p>
      : <>
        {(!review || error) && <button type="button" className="btn sm" disabled={busy}
          onClick={() => void update()}>{zh ? '核实执行结果' : 'Review evidence'}</button>}
        {review && <fieldset disabled={busy}>
          <legend>{zh ? '人工核实' : 'Manual review'} · {review.call_id}</legend>
          {review.outcome && <p>{zh ? '已记录核实依据' : 'Evidence saved'} · {labels[review.outcome]}</p>}
          <select className="text-input" value={outcome} aria-label={zh ? '核实结论' : 'Outcome'}
            onChange={e => setOutcome(e.target.value as AgentToolOutcome | '')}>
            <option value="">{zh ? '请选择核实结论' : 'Choose an outcome'}</option>
            {Object.entries(labels).map(([id, label]) => <option key={id} value={id}>{label}</option>)}
          </select>
          <textarea className="text-input" maxLength={2000} value={text}
            aria-label={zh ? '核实依据' : 'Evidence'} onChange={e => setText(e.target.value)}
            placeholder={zh ? '填写核实依据，请勿包含密钥' : 'Enter evidence without credentials'} />
          <small>{zh ? '只记录核实依据，保留原执行状态，不会重新执行。'
            : 'This records evidence only. The original status is preserved and no tool runs again.'}</small>
          <div className="turn-error-actions">
            <button className="btn sm" type="button" disabled={!outcome || !text.trim()}
              onClick={() => void update('review_evidence')}>{zh ? '提交核实' : 'Save review'}</button>
            <button className="btn sm" type="button" onClick={() => void update('stop_tracking')}>
              {zh ? '停止跟进' : 'Stop tracking'}</button>
          </div>
        </fieldset>}
      </>}
  </div>;
}
