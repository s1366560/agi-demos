import { useState } from 'react';
import { AlertCircle, Clock3 } from 'lucide-react';
import { ConfirmDialog } from '@agistack/ui-primitives';
import { useI18n } from '@agistack/plugin-ui-sdk';
import type { LocalOperation, PluginUiSdk } from '@agistack/plugin-ui-sdk';
import { remotePause } from './supervision';
import { discardedSteerId } from './sessionStreamHelpers';
import { translateLocal } from './locale';
import type { OperationReceipt } from '@agistack/plugin-contracts/generated/OperationReceipt';
import type { SendMessageRequest } from '@agistack/plugin-contracts/generated/SendMessageRequest';
import type { SessionEventDto } from '@agistack/plugin-contracts/generated/SessionEventDto';
import type { SessionSnapshotDto } from '@agistack/plugin-contracts/generated/SessionSnapshotDto';
import { useRecoveryStore } from './recovery';
import { useSessionStore, type PendingUserInput } from './sessionStore';
import { receiptPath } from './ReviewInbox';
import './DeliveryNotice.css';

export function DeliveryNotice({sid, input, routes, restore}: {
  sid: string; input: PendingUserInput; routes: Pick<PluginUiSdk['routes'],'fetch'>;
  restore: (text:string)=>void;
}) {
  const storage = useRecoveryStore(sid);
  const { t, locale } = useI18n();
  const zh = locale === 'zh-CN';
  const tr = (key: Parameters<typeof translateLocal>[0]) => translateLocal(key, locale, t);
  const [busy,setBusy] = useState(false);
  const [remoteTask,setRemoteTask] = useState<string>();
  const task = input.remoteTask ?? remoteTask;
  const [message,setMessage] = useState('');
  const [status,setStatus] = useState<OperationReceipt['status']>();
  const [pendingResubmit, setPendingResubmit] = useState<LocalOperation | null>(null);
  const base = '/sessions/' + encodeURIComponent(sid);
  const state = useSessionStore.getState;
  const matches = (receipt: OperationReceipt) => {
    const created = state().sessionSummaries[sid]?.created_at_ms;
    return receipt.operation_id === input.id &&
      (receipt.session_id === sid || (receipt.status === 'not_found' && !receipt.session_id)) &&
      (created == null || receipt.session_created_at_ms == null || receipt.session_created_at_ms === created);
  };

  async function forget() {
    setBusy(true);
    try {
      if (!(await storage.forget(input.id))) throw new Error();
      state().clearPendingInput(sid,input.id);
    } catch {
      setMessage(tr('delivery.stopTrackingFailed'));
    } finally {
      setBusy(false);
    }
  }

  async function applyReceipt(receipt: OperationReceipt) {
    if (remotePause(receipt) && receipt.session_id === sid) {
      setRemoteTask(receipt.task_id);
      return;
    }
    setStatus(receipt.status);
    if (['rejected','not_found'].includes(receipt.status)) return;
    if (receipt.status === 'unknown' && !receipt.tool_reviews && !receipt.tool_review) return;
    const [events,snapshot] = await Promise.all([
      routes.fetch<SessionEventDto[]>(base + '/events'), routes.fetch<SessionSnapshotDto>(base)]);
    if (state().activeSessionId !== sid) return;
    if (snapshot.session_id !== sid) throw new Error();
    state().hydrateSession(sid, events, snapshot);
    const applied = events.some(e => e.payload.type === 'user_message' && e.payload.data.message_id === 'op-'+input.id);
    const discarded = input.placement === 'steering' && events.some(e => discardedSteerId(e) === input.id);
    if (input.placement === 'steering' && !applied && !discarded && receipt.status === 'completed') {
      setMessage(zh ? '指导已送达，尚未确认生效。' : 'Guidance delivered. Application unconfirmed.');
    } else if (applied || discarded || ['completed','failed','cancelled'].includes(receipt.status)) {
      await forget();
    }
  }

  async function confirmResubmit() {
    const op = pendingResubmit;
    setPendingResubmit(null);
    if (!op) return;
    setBusy(true);
    setMessage('');
    try {
      const body: SendMessageRequest = {
        operation_id: op.id,
        message: op.text ?? '',
        preset_id: op.preset ?? null,
        attachment_ids: op.attachmentIds ?? [],
      };
      const receipt = await routes.fetch<OperationReceipt>(base + '/messages',
        { method: 'POST', body: JSON.stringify(body) });
      if (state().activeSessionId !== sid) return;
      if (!matches(receipt)) throw new Error();
      await applyReceipt(receipt);
    } catch {
      setMessage(tr('delivery.unableToVerify'));
    } finally {
      setBusy(false);
    }
  }

  async function check() {
    setBusy(true);
    setMessage('');
    try {
      const op = (await storage.load()).operations.find(item => item.id === input.id);
      const receipt = await routes.fetch<OperationReceipt>(receiptPath(sid,input.id));
      if (state().activeSessionId !== sid) return;
      if (!matches(receipt)) throw new Error();
      if (task && (receipt.session_id !== sid || receipt.task_id !== task)) {
        setMessage(zh ? '远端任务回执尚未确认。' : 'Remote task receipt unconfirmed.');
        return;
      }
      if (receipt.status === 'not_found' && (op?.kind === 'steer' || input.placement === 'steering')) {
        setMessage(zh ? '未查到指导回执，已保留原请求。' : 'Guidance receipt unavailable. Original request retained.');
        return;
      }
      if (!task && receipt.status === 'not_found' && op?.kind === 'send') {
        if (op.attachmentIds?.some(id => !state().attachmentsBySession[sid]?.some(x => x.id === id))) {
          setMessage(tr('delivery.missingAttachments'));
          return;
        }
        setPendingResubmit(op);
        return;
      }
      await applyReceipt(receipt);
    } catch {
      setMessage(tr('delivery.unableToVerify'));
    } finally {
      setBusy(false);
    }
  }

  const rejected = status === 'rejected';
  const title = task ? (zh ? '远端任务正在等待人工处理，请到原远端会话继续。' : 'Open the original remote session to continue this task.')
    : rejected ? tr('delivery.rejected')
    : status === 'unknown' ? (zh ? '请求是否送达仍待确认' : 'Delivery unconfirmed')
    : status === 'not_found' ? (zh ? '未找到请求回执' : 'No receipt found')
    : tr('delivery.waitingTitle');
  const Icon = rejected ? AlertCircle : Clock3;
  return <section className="turn-result delivery-notice" data-tone={rejected ? 'error' : 'warning'}>
    <div className="turn-result-heading" role="status">
      <Icon size={15} aria-hidden="true" />
      <span>{title}</span>
      {input.text && <span className="delivery-preview">{input.text.slice(0,200)}</span>}
    </div>
    {message && <p role="alert">{message}</p>}
    <div className="delivery-actions">
      <button type="button" className="btn sm" disabled={busy}
        onClick={() => void check()}>{tr('delivery.checkReceipt')}</button>
      {input.text && !task && <button type="button" className="btn ghost sm" disabled={busy}
        onClick={() => restore(input.text)}>{tr('delivery.copyToDraft')}</button>}
      <button type="button" className="btn ghost sm" disabled={busy}
        onClick={() => void forget()}>{tr('delivery.stopTracking')}</button>
    </div>
    <ConfirmDialog
      open={pendingResubmit !== null}
      title={tr('delivery.confirmResubmitTitle')}
      description={tr('delivery.confirmResubmit')}
      confirmLabel={tr('common.confirm')}
      cancelLabel={tr('common.cancel')}
      onCancel={() => setPendingResubmit(null)}
      onConfirm={() => void confirmResubmit()}
    />
  </section>;
}
