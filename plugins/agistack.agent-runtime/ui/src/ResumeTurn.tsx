import { useEffect, useRef, useState } from 'react';
import type { AgentResumeRequest } from '@agistack/plugin-contracts/generated/AgentResumeRequest';
import type { OperationReceipt } from '@agistack/plugin-contracts/generated/OperationReceipt';
import type { SessionEventDto } from '@agistack/plugin-contracts/generated/SessionEventDto';
import type { PluginUiSdk } from '@agistack/plugin-ui-sdk';
import { useI18n } from '@agistack/plugin-ui-sdk';

interface Props {
  sessionId: string;
  operationId: string;
  routes: Pick<PluginUiSdk['routes'], 'fetch'>;
}

export function ResumeTurn({sessionId, operationId, routes}: Props) {
  const zh = useI18n().locale === 'zh-CN';
  const path = '/operations/' + encodeURIComponent(operationId);
  const [receipt, setReceipt] = useState<OperationReceipt>();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState(false);
  const request = useRef<AgentResumeRequest | undefined>(undefined);
  const [refresh, setRefresh] = useState(0);
  useEffect(() => {
    let stopped = false;
    setError(false);
    routes.fetch<OperationReceipt>(path + '?session_id=' + encodeURIComponent(sessionId))
      .then(async r => {
        if (stopped || r.operation_id !== operationId || r.session_id !== sessionId) return;
        if (r.successor_id && !r.failure?.actions.includes('resume')) {
          const next = await routes.fetch<OperationReceipt>('/operations/' +
            encodeURIComponent(r.successor_id) + '?session_id=' + encodeURIComponent(sessionId));
          if (!stopped && next.operation_id === r.successor_id && next.session_id === sessionId) setReceipt(next);
        } else setReceipt(r);
      }).catch(() => { if (!stopped) setError(true); });
    return () => { stopped = true; };
  }, [sessionId, operationId, path, routes, refresh]);

  async function resume() {
    if (busy || receipt?.revision == null) return;
    setBusy(true);
    try {
      request.current ??= { session_id:sessionId, expected_revision:receipt.revision, request_id:crypto.randomUUID() };
      const next = await routes.fetch<OperationReceipt>(path + '/review?action=resume', {
        method:'POST', body:JSON.stringify(request.current),
      });
      if (next.session_id !== sessionId) throw new Error();
      setReceipt(next);
    } catch { setError(true); }
    finally { setBusy(false); }
  }
  if (error) return <button className="btn sm" onClick={() => setRefresh(n => n + 1)}>
    {zh ? '连接中断，重新核对进度' : 'Connection lost. Check progress'}</button>;
  if (receipt?.status === 'completed') return <p role="status">{zh ? '已完成' : 'Completed'}</p>;
  if (receipt && ['unknown','accepted','running','cancelling'].includes(receipt.status)) {
    return <div role="status">
      {receipt.status === 'unknown' ? (zh ? '继续执行的结果待核实' : 'Continuation unconfirmed')
        : (zh ? '正在继续执行' : 'Resuming')}
      <button className="btn sm" onClick={() => setRefresh(n => n + 1)}>{zh ? '核对进度' : 'Check progress'}</button>
    </div>;
  }
  if (!receipt || receipt.operation_id !== operationId || receipt.status !== 'failed' ||
      !receipt.failure?.actions.includes('resume')) return null;
  const partial = receipt.failure.code === 'PARTIAL_RESPONSE';
  return <div role="status" className="turn-terminal-notice warn">
    {partial ? (zh ? '回复中断，已保留可见内容。' : 'Response interrupted. Visible text was preserved.')
      : (zh ? '已保存断点' : 'Checkpoint saved')} · {receipt.failure.code}
    <button type="button" className="btn sm" disabled={busy} onClick={() => void resume()}>
      {partial ? (zh ? '确认重新生成' : 'Confirm regeneration') : (zh ? '继续' : 'Continue')}
    </button>
  </div>;
}

export function TurnProgress({events, turn, status, sessionId, operationId, routes}: Omit<Props,'operationId'> & {
  events: readonly SessionEventDto[]; turn:number; status:string; operationId?:string;
}) {
  const zh = useI18n().locale === 'zh-CN';
  for (let i = events.length - 1; i >= 0; i--) {
    const e = events[i].payload;
    if (status === 'running' && (e.type === 'assistant_message' || e.type === 'step_end')) break;
    if (e.type !== 'plugin_custom' || e.data.plugin_id !== 'agistack.agent-runtime') continue;
    const data = e.data.payload;
    if (!data || typeof data !== 'object' || !('turn' in data) || data.turn !== turn) continue;
    if (e.data.event_type === 'operation.bound.v1' && 'message' in data &&
        typeof data.message === 'string' && data.message.startsWith('op-')) {
      operationId = data.message.slice(3);
      break;
    }
    if (status === 'running' && e.data.event_type === 'model.retry.v1' &&
        'attempt' in data && typeof data.attempt === 'number' && 'code' in data && typeof data.code === 'string') {
      return <p role="status">{zh ? '模型重试' : 'Model retry'} · {data.attempt}/6 · {data.code}</p>;
    }
    if (status === 'awaiting_human' && e.data.event_type === 'supervisor.review.v1' && 'decision' in data) {
      if (data.decision === 'unavailable') return <p>{zh ? '无法评估执行进度，已暂停。' : 'Review unavailable. Progress saved.'}</p>;
      if (data.decision === 'paused') return <p>{zh ? '调整后仍无进展，请补充指令。' : 'No progress after adjustment. Add instructions.'}</p>;
    }
  }
  return status === 'failed' && operationId
    ? <ResumeTurn key={sessionId + '/' + operationId} {...{sessionId,operationId,routes}} /> : null;
}
