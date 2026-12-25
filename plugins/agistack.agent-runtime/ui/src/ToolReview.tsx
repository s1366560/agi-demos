import { useEffect, useRef, useState } from 'react';
import { ChevronDown, ChevronRight } from 'lucide-react';

import type { AgentToolOutcome } from '@agistack/plugin-contracts/generated/AgentToolOutcome';
import type { AgentToolReview } from '@agistack/plugin-contracts/generated/AgentToolReview';
import type { AgentToolReviewItem } from '@agistack/plugin-contracts/generated/AgentToolReviewItem';
import type { AgentToolReviewRequest } from '@agistack/plugin-contracts/generated/AgentToolReviewRequest';
import type { OperationReceipt } from '@agistack/plugin-contracts/generated/OperationReceipt';
import type { PluginUiSdk } from '@agistack/plugin-ui-sdk';
import { useI18n } from '@agistack/plugin-ui-sdk';
import { translateLocal } from './locale';
import { useReviewFocus } from './timeline/reviewFocus';
import type { TimelineToolItem } from './timeline/timelineExtractors';
import { pending, receiptPath } from './ReviewInbox';
import { useSessionStore } from './sessionStore';
import './ToolReview.css';

interface Props {
  sessionId: string;
  operationId: string;
  routes: Pick<PluginUiSdk['routes'], 'fetch'>;
  receipt?: OperationReceipt;
  onReceipt?: (receipt: OperationReceipt) => void;
}

type Review = AgentToolReview | AgentToolReviewItem;
type Row = { review: Review; tool?: TimelineToolItem };
const sequence = (item: Review) => 'seq' in item ? item.seq : undefined;

function rowsFor(receipt: OperationReceipt, sessionId: string, operationId: string,
  tools?: TimelineToolItem[]): Row[] {
  const { session_created_at_ms, tool_reviews, tool_review } = receipt;
  const created = useSessionStore.getState().sessionSummaries[sessionId]?.created_at_ms;
  if (receipt.operation_id !== operationId || receipt.session_id !== sessionId ||
      receipt.status !== 'unknown' || receipt.revision == null || !Number.isSafeInteger(receipt.revision) ||
      (created != null && session_created_at_ms != null && created !== session_created_at_ms)) return [];

  // A legacy receipt has no sequence. In a timeline, only the sole unambiguous
  // matching record may be reviewed. Never downgrade a malformed new receipt.
  if (tool_reviews === undefined) {
    if (!tool_review?.call_id || (tools && (tools.length !== 1 || tools[0].callId !== tool_review.call_id))) return [];
    return [{ review: tool_review, tool: tools?.[0] }];
  }
  if (!Array.isArray(tool_reviews) || tool_reviews.some(r => !r?.call_id ||
      !Number.isSafeInteger(r.seq) || !Number.isSafeInteger(r.turn) || !Number.isSafeInteger(r.step)) ||
      new Set(tool_reviews.map(r => r.seq)).size !== tool_reviews.length) return [];
  if (!tools) return tool_reviews.map(review => ({ review }));
  return tools.flatMap(tool => {
    const review = tool_reviews.find(r => r.call_id === tool.callId && r.turn === tool.resultTurn &&
      r.step === tool.step && r.seq === tool.resultSeq);
    return review ? [{review, tool}] : [];
  });
}

function ReviewRow({review, tool, busy, revision, sessionId, multiple, submit}: Row & {
  busy: boolean;
  revision: number;
  sessionId: string;
  multiple: boolean;
  submit: (body: AgentToolReviewRequest) => Promise<boolean>;
}) {
  const { t, locale } = useI18n();
  const zh = locale === 'zh-CN';
  const tr = (key: Parameters<typeof translateLocal>[0]) => translateLocal(key, locale, t);
  const focus = useReviewFocus();
  const submission = useRef<AgentToolReviewRequest | undefined>(undefined);
  const labels: Record<AgentToolOutcome, string> = {
    verified: tr('toolReview.outcome.verified'),
    unsatisfactory: tr('toolReview.outcome.unsatisfactory'),
    not_executed: tr('toolReview.outcome.not_executed'),
    uncertain: tr('toolReview.outcome.uncertain'),
  };
  async function stopTracking() {
    if (busy || !pending(review)) return;
    const previous = submission.current;
    const body: AgentToolReviewRequest = {
      session_id: sessionId,
      expected_revision: revision,
      call_id: review.call_id,
      seq: sequence(review),
      action: 'stop_tracking',
      review_id: previous?.review_id ?? crypto.randomUUID(),
    };
    if (previous && JSON.stringify(previous) !== JSON.stringify(body)) body.review_id = crypto.randomUUID();
    submission.current = body;
    if (await submit(body)) {
      submission.current = undefined;
    }
  }
  const title = [
    tool?.name ?? review.call_id,
    ...('seq' in review ? [zh ? '步骤 ' + review.step : 'Step ' + review.step, '#' + review.seq] : []),
  ].join(' · ');
  const isPending = pending(review);

  return <fieldset disabled={busy} data-selected={tool && focus?.selected === tool && multiple || undefined}>
    <legend>{title}</legend>
    {review.outcome && <p role="status">{tr('toolReview.evidenceSaved')} · {labels[review.outcome]}</p>}
    {review.tracking_stopped && <p role="status">{tr('toolReview.trackingStopped')}</p>}
    {isPending && <p role="status">{tr('toolReview.statusUnconfirmed')}</p>}
    {(tool || isPending) && <div className="turn-error-actions">
      {tool && <button type="button" className="btn ghost sm" onClick={() => focus?.reveal(tool)}>
        {zh ? '查看执行记录' : 'View execution'}</button>}
      {isPending && <button className="btn ghost sm" type="button" onClick={() => void stopTracking()}>
        {tr('toolReview.stopTracking')}</button>}
    </div>}
  </fieldset>;
}

export function ToolReview(props: Props) {
  // Pending submission IDs must never follow the user into another session.
  return <OperationReview key={JSON.stringify([props.sessionId, props.operationId])} {...props} />;
}

function OperationReview({sessionId, operationId, routes, receipt: external, onReceipt}: Props) {
  const { t, locale } = useI18n();
  const zh = locale === 'zh-CN';
  const tr = (key: Parameters<typeof translateLocal>[0]) => translateLocal(key, locale, t);
  const focus = useReviewFocus();
  const tools = focus?.tools.filter(item => item.reviewOperationId === operationId);
  const target = focus?.selected?.reviewOperationId === operationId ? focus.token : undefined;
  const [local, setLocal] = useState<OperationReceipt>();
  const [expanded, setExpanded] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<'stale' | 'failed'>();
  const receipt = external && (external.revision ?? -1) >= (local?.revision ?? -1) ? external : local;
  const rows = receipt ? rowsFor(receipt,sessionId,operationId,tools) : [];
  const count = rows.filter(r => pending(r.review)).length;
  const get = () => routes.fetch<OperationReceipt>(receiptPath(sessionId, operationId));
  async function update(body?: AgentToolReviewRequest) {
    if (busy) return false;
    setBusy(true);
    setError(undefined);
    try {
      let next: OperationReceipt;
      let stale = false;
      try {
        next = body ? await routes.fetch<OperationReceipt>('/operations/' + encodeURIComponent(operationId) + '/review',
          { method:'POST', body:JSON.stringify(body) }) : await get();
      } catch (err) {
        if (!(body && err && typeof err === 'object' && 'status' in err && err.status === 409)) throw err;
        stale = true;
        next = await get();
      }
      const updated = rowsFor(next,sessionId,operationId,tools);
      if (!updated.length || (receipt?.revision ?? -1) > (next.revision ?? -1) ||
          (receipt?.session_created_at_ms != null && next.session_created_at_ms !== receipt.session_created_at_ms) ||
          (body && !stale && !updated.some(({review}) => review.call_id === body.call_id &&
            sequence(review) === body.seq && review.tracking_stopped))) throw new Error();
      setLocal(next);
      onReceipt?.(next);
      if (stale) setError('stale');
      return !stale;
    } catch {
      setError('failed');
      return false;
    } finally {
      setBusy(false);
    }
  }

  useEffect(() => {
    if (!target) return;
    setExpanded(true);
    if (!receipt) void update();
  }, [target]);

  const label = !rows.length || count ? tr('toolReview.inspectStatus')
    : !expanded && rows.every(r => r.review.tracking_stopped) ? (zh ? '已停止跟进' : 'Tracking stopped')
    : tr('toolReview.historicalRecord');
  const mismatch = !!receipt && (!rows.length || (tools && tools.length !== rows.length));
  return <div className="tool-review" data-expanded={expanded}>
    <button type="button" className="btn ghost sm" aria-expanded={expanded} disabled={busy}
      onClick={() => {
        setExpanded(!expanded);
        if (!expanded && !rows.length) void update();
      }}>
      {expanded ? <ChevronDown size={13} /> : <ChevronRight size={13} />}
      {label}{rows.length > 1 && count > 0 && ' (' + count + ')'}
    </button>
    <div className="tool-review-body" hidden={!expanded}>
      {(error || mismatch) && <div role="alert">
        {error === 'stale' ? (zh ? '记录已更新，请核对后再操作。' : 'Record updated. Check before trying again.')
          : (zh ? '无法核对最新记录。' : 'Could not verify the latest record.')}
        <button type="button" className="btn ghost sm" disabled={busy} onClick={() => void update()}>
          {zh ? '重新查询' : 'Check again'}</button>
      </div>}
      {count > 0 && <p>{tr('toolReview.nextStepHint')}</p>}
      {rows.map(row => <ReviewRow key={JSON.stringify([row.review.call_id, sequence(row.review)])}
        {...row} multiple={rows.length > 1} busy={busy} revision={receipt!.revision!}
        sessionId={sessionId} submit={update} />)}
    </div>
  </div>;
}
