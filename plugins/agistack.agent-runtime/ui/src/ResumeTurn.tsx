import { useEffect, useRef, useState } from 'react';
import { latestReceipt, operationPath } from './supervision';
import type { AgentResumeRequest } from '@agistack/plugin-contracts/generated/AgentResumeRequest';
import type { OperationReceipt } from '@agistack/plugin-contracts/generated/OperationReceipt';
import type { SessionEventDto } from '@agistack/plugin-contracts/generated/SessionEventDto';
import type { PluginUiSdk } from '@agistack/plugin-ui-sdk';
import { useI18n } from '@agistack/plugin-ui-sdk';
import { translateLocal } from './locale';

interface Props {
  sessionId: string;
  operationId: string;
  routes: Pick<PluginUiSdk['routes'], 'fetch'>;
}

export function ResumeTurn({sessionId, operationId, routes}: Props) {
  const { t, locale } = useI18n();
  const tr = (key: Parameters<typeof translateLocal>[0]) => translateLocal(key, locale, t);
  const path = operationPath(operationId);
  const [receipt, setReceipt] = useState<OperationReceipt>();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState(false);
  const request = useRef<AgentResumeRequest | undefined>(undefined);
  const [refresh, setRefresh] = useState(0);
  useEffect(() => {
    let stopped = false;
    setError(false);
    latestReceipt(routes, sessionId, operationId)
      .then(r => { if (!stopped) setReceipt(r); })
      .catch(() => { if (!stopped) setError(true); });
    return () => { stopped = true; };
  }, [sessionId, operationId, routes, refresh]);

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
    {tr('resume.connectionLost')}</button>;
  if (receipt?.status === 'completed') return <p role="status">{tr('resume.completed')}</p>;
  if (receipt && ['unknown','accepted','running','cancelling'].includes(receipt.status)) {
    return <div role="status">
      {receipt.status === 'unknown' ? tr('resume.continuationUnconfirmed') : tr('resume.resuming')}
      <button className="btn sm" onClick={() => setRefresh(n => n + 1)}>{tr('resume.checkProgress')}</button>
    </div>;
  }
  if (!receipt || receipt.operation_id !== operationId || receipt.status !== 'failed' ||
      !receipt.failure?.actions.includes('resume')) return null;
  const partial = receipt.failure.code === 'PARTIAL_RESPONSE';
  return <div role="status" className="turn-resume">
    {partial ? tr('resume.partialInterrupted') : tr('resume.checkpointSaved')}
    <button type="button" className="btn sm" disabled={busy} onClick={() => void resume()}>
      {partial ? tr('resume.confirmRegeneration') : tr('resume.continue')}
    </button>
  </div>;
}

export function TurnProgress({events, turn, status, sessionId, operationId, routes}: Omit<Props,'operationId'> & {
  events: readonly SessionEventDto[]; turn:number; status:string; operationId?:string;
}) {
  const { t, locale } = useI18n();
  const tr = (key: Parameters<typeof translateLocal>[0]) => translateLocal(key, locale, t);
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
      return <p role="status">{tr('resume.modelRetry')} · {data.attempt}/6</p>;
    }
  }
  return status === 'failed' && operationId
    ? <ResumeTurn key={sessionId + '/' + operationId} {...{sessionId,operationId,routes}} /> : null;
}
