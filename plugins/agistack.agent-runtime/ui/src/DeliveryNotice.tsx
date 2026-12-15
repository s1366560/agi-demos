import { useState } from 'react';
import type { PluginUiSdk } from '@agistack/plugin-ui-sdk';
import { useRecoveryStore } from './recovery';
import { useI18n } from '@agistack/plugin-ui-sdk';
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
  const zh = useI18n().locale === 'zh-CN';
  const [busy,setBusy] = useState(false);
  const [message,setMessage] = useState('');
  const base = '/sessions/' + encodeURIComponent(sid);
  const check = async () => {
    setBusy(true);
    const state = useSessionStore.getState;
    try {
      const op = (await storage.load()).operations.find(item => item.id === input.id);
      let receipt = await routes.fetch<OperationReceipt>(
        '/operations/' + encodeURIComponent(input.id) + '?session_id=' + encodeURIComponent(sid));
      if (receipt.operation_id !== input.id || state().activeSessionId !== sid ||
          (receipt.session_id && receipt.session_id !== sid)) return;
      if (receipt.status === 'not_found' && op && (op.kind === 'send' || op.kind === 'steer')) {
        if (op.attachmentIds?.some(id => !state().attachmentsBySession[sid]?.some(x => x.id === id))) {
          setMessage(zh ? '附件不可用，请重新选择。' : 'Select the missing attachments again.');
          return;
        }
        if (!window.confirm(zh ? '未查到原回执。使用相同编号重新提交可能产生模型费用，继续吗？'
          : 'No receipt found. Resubmit with the same ID? Model charges may apply.')) return;
        const body: SteerRequest | SendMessageRequest = op.kind === 'steer'
          ? {operation_id:op.id, message:op.text ?? '', expected_turn:op.turn}
          : {operation_id:op.id, message:op.text ?? '', preset_id:op.preset ?? null,attachment_ids:op.attachmentIds ?? []};
        receipt = await routes.fetch<OperationReceipt>(base + (op.kind === 'steer' ? '/steer' : '/messages'),
          {method:'POST',body:JSON.stringify(body)});
      }
      const [events,snapshot] = await Promise.all([
        routes.fetch<SessionEventDto[]>(base + '/events'), routes.fetch<SessionSnapshotDto>(base)]);
      if (state().activeSessionId !== sid) return;
      state().hydrateSession(sid, events, snapshot);
      if (events.some(e => e.payload.type === 'user_message' && e.payload.data.message_id === 'op-'+input.id)
        || (receipt.operation_id === input.id && ['completed','failed','cancelled'].includes(receipt.status))) {
        await storage.forget(input.id);
        state().clearPendingInput(sid,input.id);
      } else setMessage(receipt.status === 'rejected' ? (zh ? '请求被拒绝' : 'Request rejected')
        : (zh ? '尚无最终回执' : 'No final receipt yet'));
    } catch { setMessage(zh ? '暂时无法核实，已保留原请求。' : 'Unable to verify. Request retained.'); }
    finally { setBusy(false); }
  };
  return <section className="turn-terminal-notice error" role="status">
    <div><strong>{zh ? '正在等待请求确认' : 'Waiting for confirmation'}</strong>
      <p>{input.text.slice(0,200)}</p>{message}</div>
    <button className="btn sm" disabled={busy} onClick={() => void check()}>{zh ? '核对回执' : 'Check receipt'}</button>
    {input.text && <button className="btn sm" disabled={busy}
      onClick={() => restore(input.text)}>{zh ? '复制到草稿' : 'Copy to draft'}</button>}
    <button className="btn sm" disabled={busy} onClick={() => {
      void storage.forget(input.id).then(saved => {
        if (saved) useSessionStore.getState().clearPendingInput(sid,input.id);
        else setMessage(zh ? '未能保存停止跟进状态，请重试。' : 'Could not save your choice. Try again.');
      });
    }}>{zh ? '停止跟进' : 'Stop tracking'}</button>
  </section>;
}
