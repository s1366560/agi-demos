import { useEffect, useRef, useState } from 'react';
import { useI18n, type PluginUiSdk } from '@agistack/plugin-ui-sdk';
import type { OperationReceipt } from '@agistack/plugin-contracts/generated/OperationReceipt';
import { MarkdownBody } from '@agistack/ui-primitives';
import { getSessionStoreResetEpoch, useSessionStore, type PendingUserInput } from './sessionStore';
import { remoteAnswer, remoteReceipt, type RemoteDelivery } from './remoteDelivery';
import { receiptPath } from './ReviewInbox';
import { UserAttachments } from './timeline/MessagePrimitives';

const polling = new Set(['accepted','running','pending','cancelling','unknown']);
const labels = {
  accepted: ['远端已接收任务', 'Remote task accepted'],
  running: ['远端正在执行任务', 'Running remotely'],
  pending: ['远端任务已排队', 'Remote task queued'],
  cancelling: ['远端正在取消任务', 'Cancelling remote task'],
  awaiting_user: ['远端任务正在等待人工处理，请到原远端会话继续。', 'Open the original remote session to continue this task.'],
  failed: ['远端任务失败', 'Remote task failed'],
  cancelled: ['远端任务已取消', 'Remote task cancelled'],
  rejected: ['远端任务被拒绝', 'Remote task rejected'],
  completed: ['远端任务已完成', 'Remote task completed'],
  unknown: ['尚未确认远端任务结果', 'Remote outcome unconfirmed'],
  not_found: ['未找到远端任务回执', 'Remote task receipt not found'],
};

export function RemoteTurn({sid, input, initial, routes, forget, stopping, error, onReply}: {
  sid: string; input: PendingUserInput; initial: RemoteDelivery; onReply?: () => void;
  routes: Pick<PluginUiSdk['routes'],'fetch'>; forget: () => Promise<void>; stopping: boolean; error: string;
}) {
  const zh = useI18n().locale === 'zh-CN';
  const binding = useRef(initial);
  const [latest,setLatest] = useState(initial);
  const [answer,setAnswer] = useState<string>();
  const [unconfirmed,setUnconfirmed] = useState(false);
  const [checking,setChecking] = useState(false);
  const [manual,setManual] = useState(0);
  const created = useSessionStore(s => s.sessionSummaries[sid]?.created_at_ms);
  const attachments = useSessionStore(s => s.attachmentsBySession[sid]);
  const active = useSessionStore(s => s.activeSessionId === sid);
  const id = input.id;
  const stale = created != null && latest.session_created_at_ms != null &&
    latest.session_created_at_ms !== created;

  useEffect(() => {
    if (!active || stale) return;
    const epoch = getSessionStoreResetEpoch();
    let cancelled = false;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const current = () => !cancelled && getSessionStoreResetEpoch() === epoch &&
      useSessionStore.getState().activeSessionId === sid &&
      useSessionStore.getState().sessionSummaries[sid]?.created_at_ms === created;
    const path = receiptPath(sid,id);
    let observed = binding.current;
    let polls = 0;
    const read = async (includeAnswer = false) => {
      if (!current()) return;
      setChecking(true);
      try {
        if (!includeAnswer) {
          const receipt = await routes.fetch<OperationReceipt>(path);
          if (!current()) return;
          const next = remoteReceipt(receipt,sid,id,created,observed);
          if (!next) throw new Error();
          binding.current = observed = next;
          setLatest(next);
        }
        if (observed.status === 'completed') {
          const result = await routes.fetch<OperationReceipt>(path+'&include_final_text=true',{cache:'no-store'});
          if (!current()) return;
          const text = remoteAnswer(result,sid,id,created,observed);
          if (text == null) throw new Error();
          setAnswer(text);
          onReply?.();
        }
        setUnconfirmed(false);
        if (polling.has(observed.status)) schedule();
      } catch {
        if (!current()) return;
        setUnconfirmed(true);
        if (polling.has(observed.status)) schedule();
      } finally {
        if (current()) setChecking(false);
      }
    };
    function schedule() {
      // Back off for offline devices. A manual check always starts a fresh window.
      if (polls < 20) timer = setTimeout(() => void read(), Math.min(1500 * 2 ** polls++, 15000));
    }
    if (manual) void read();
    else if (observed.status === 'completed') void read(true);
    else if (polling.has(observed.status)) schedule();
    return () => { cancelled = true; clearTimeout(timer); };
  }, [routes,sid,id,active,created,stale,manual,onReply]);

  if (!active) return null;
  const uncertain = stale || unconfirmed;
  const completed = !uncertain && latest.status === 'completed' && answer !== undefined;
  const title = uncertain ? (zh ? '远端任务回执尚未确认。' : 'Remote task receipt unconfirmed.')
    : latest.status === 'completed' && !completed ? (zh ? '正在核对远端回答' : 'Verifying the remote reply')
    : labels[latest.status][zh ? 0 : 1];
  return <section className="remote-turn" data-testid="remote-turn">
    <div className="user-turn-row">
      {!!input.attachmentIds?.length && <UserAttachments imageIds={input.attachmentIds}
        attachmentMetaById={new Map(attachments?.map(item => [item.id,item]))} />}
      {input.text && <article className="message-card user"><MarkdownBody text={input.text}/></article>}
    </div>
    <div className="remote-status">
      <span role="status">{title}</span>
      {!completed && <div className="delivery-actions">
        <button type="button" className="btn sm" disabled={stopping || checking || stale}
          onClick={() => setManual(n=>n+1)}>{zh ? '核对回执' : 'Check receipt'}</button>
        <button type="button" className="btn ghost sm" disabled={stopping}
          onClick={() => void forget()}>{zh ? '停止跟进' : 'Stop tracking'}</button>
      </div>}
    </div>
    {error && <p role="alert">{error}</p>}
    {completed && <article className="assistant-prose"><MarkdownBody text={answer}/></article>}
  </section>;
}
