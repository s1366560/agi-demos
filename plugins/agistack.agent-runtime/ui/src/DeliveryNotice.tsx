import { useState } from 'react';
import { ConfirmDialog } from '@agistack/ui-primitives';
import type { LocalOperation, PluginUiSdk } from '@agistack/plugin-ui-sdk';
import { useI18n } from '@agistack/plugin-ui-sdk';
import { useRecoveryStore } from './recovery';
import { translateLocal } from './locale';
import type { OperationReceipt } from '@agistack/plugin-contracts/generated/OperationReceipt';
import type { SendMessageRequest } from '@agistack/plugin-contracts/generated/SendMessageRequest';
import type { SteerRequest } from '@agistack/plugin-contracts/generated/SteerRequest';
import type { SessionEventDto } from '@agistack/plugin-contracts/generated/SessionEventDto';
import type { SessionSnapshotDto } from '@agistack/plugin-contracts/generated/SessionSnapshotDto';
import { useSessionStore, type PendingUserInput } from './sessionStore';

export function DeliveryNotice({sid, input, routes, restore}: {
  sid: string; input: PendingUserInput; routes: Pick<PluginUiSdk['routes'],'fetch'>;
  restore: (text:string)=>void;
}) {
  const storage = useRecoveryStore(sid);
  const { t, locale } = useI18n();
  const tr = (key: Parameters<typeof translateLocal>[0]) => translateLocal(key, locale, t);
  const [busy, setBusy] = useState(false);
  const [message, setMessage] = useState('');
  const [pendingResubmit, setPendingResubmit] = useState<LocalOperation | null>(null);
  const base = '/sessions/' + encodeURIComponent(sid);

  const settleReceipt = async (receipt: OperationReceipt) => {
    const state = useSessionStore.getState;
    const [events, snapshot] = await Promise.all([
      routes.fetch<SessionEventDto[]>(base + '/events'),
      routes.fetch<SessionSnapshotDto>(base),
    ]);
    if (state().activeSessionId !== sid) return;
    state().hydrateSession(sid, events, snapshot);
    if (events.some(e => e.payload.type === 'user_message' && e.payload.data.message_id === 'op-' + input.id)
      || (receipt.operation_id === input.id && ['completed', 'failed', 'cancelled'].includes(receipt.status))) {
      await storage.forget(input.id);
      state().clearPendingInput(sid, input.id);
    } else {
      setMessage(receipt.status === 'rejected' ? tr('delivery.rejected') : tr('delivery.noFinalReceipt'));
    }
  };

  const confirmResubmit = async () => {
    const op = pendingResubmit;
    setPendingResubmit(null);
    if (!op) return;
    setBusy(true);
    try {
      const body: SteerRequest | SendMessageRequest = op.kind === 'steer'
        ? { operation_id: op.id, message: op.text ?? '', expected_turn: op.turn }
        : { operation_id: op.id, message: op.text ?? '', preset_id: op.preset ?? null, attachment_ids: op.attachmentIds ?? [] };
      const receipt = await routes.fetch<OperationReceipt>(base + (op.kind === 'steer' ? '/steer' : '/messages'),
        { method: 'POST', body: JSON.stringify(body) });
      await settleReceipt(receipt);
    } catch {
      setMessage(tr('delivery.unableToVerify'));
    } finally {
      setBusy(false);
    }
  };

  const check = async () => {
    setBusy(true);
    const state = useSessionStore.getState;
    try {
      const op = (await storage.load()).operations.find(item => item.id === input.id);
      const receipt = await routes.fetch<OperationReceipt>(
        '/operations/' + encodeURIComponent(input.id) + '?session_id=' + encodeURIComponent(sid));
      if (receipt.operation_id !== input.id || state().activeSessionId !== sid ||
          (receipt.session_id && receipt.session_id !== sid)) return;
      if (receipt.status === 'not_found' && op && (op.kind === 'send' || op.kind === 'steer')) {
        if (op.attachmentIds?.some(id => !state().attachmentsBySession[sid]?.some(x => x.id === id))) {
          setMessage(tr('delivery.missingAttachments'));
          return;
        }
        setPendingResubmit(op);
        return;
      }
      await settleReceipt(receipt);
    } catch { setMessage(tr('delivery.unableToVerify')); }
    finally { setBusy(false); }
  };

  return <section className="turn-terminal-notice error" role="status">
    <div><strong>{tr('delivery.waitingTitle')}</strong>
      <p>{input.text.slice(0,200)}</p>{message}</div>
    <button className="btn sm" disabled={busy} onClick={() => void check()}>{tr('delivery.checkReceipt')}</button>
    {input.text && <button className="btn sm" disabled={busy}
      onClick={() => restore(input.text)}>{tr('delivery.copyToDraft')}</button>}
    <button className="btn sm" disabled={busy} onClick={() => {
      void storage.forget(input.id).then(saved => {
        if (saved) useSessionStore.getState().clearPendingInput(sid, input.id);
        else setMessage(tr('delivery.stopTrackingFailed'));
      });
    }}>{tr('delivery.stopTracking')}</button>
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
