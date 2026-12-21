import { CheckCheck, ChevronRight, CircleAlert, Clock3, Reply, RotateCcw, X } from 'lucide-react';

import { MarkdownBody } from '@agistack/ui-primitives';
import { useI18n } from '@agistack/plugin-ui-sdk';
import { inChat, nameFor } from './client';
import { eventNames, StateLabel, useCopy } from './shared';
import { FailureNotice } from './FailureNotice';
import type { OpenExchange } from './Exchange';
import type { useTimeline } from './timeline';

import type { BotDefinition } from '@agistack/bot-contracts/generated/BotDefinition';
import type { BotEnvelope } from '@agistack/bot-contracts/generated/BotEnvelope';
import type { BotTask } from '@agistack/bot-contracts/generated/BotTask';
import type { Outbox } from './useOutbox';

export function Older({ timeline }: { timeline: ReturnType<typeof useTimeline> }) {
  const copy = useCopy();
  if (timeline.error) return <div className="bot-row bot-history-error" role="alert">
    <span>{timeline.error}</span>
    <button className="btn sm" onClick={timeline.fetchOlder}>{copy('重试', 'Retry')}</button>
  </div>;
  if (!timeline.more) return null;
  return <div className="bot-older"><button className="btn ghost sm" onClick={timeline.fetchOlder} disabled={timeline.loading}>
    {timeline.loading ? copy('正在加载…', 'Loading…') : copy('查看更早的消息', 'Show earlier messages')}
  </button></div>;
}

export function Outgoing({ outbox }: { outbox: Outbox }) {
  const copy = useCopy();
  return outbox.items.map(item => {
    const reselect = item.reselect && item.status === 'absent';
    const failed = item.status === 'unsaved' || item.status === 'unknown' || item.status === 'absent';
    const status = item.status === 'unsaved' ? copy('消息未发送，无法保存到本机。','Not sent. Could not save this message locally.')
      : item.status === 'unknown' ? copy('投递结果待确认，未重复发送。','Delivery unknown. No duplicate sent.')
      : reselect && item.reselect === 'acp' ? copy('未查到受理记录。请重选外发文件。','No acknowledgement. Select files again.')
      : reselect ? copy('未查到受理记录。恢复原文后请重选目录。','No acknowledgement. Restore the text and select the folder again.')
      : item.status === 'absent' ? copy('未查到受理记录，可以重新发送。','No acknowledgement. You can resend.')
      : item.status === 'checking' ? copy('正在核对回执…','Checking delivery…') : copy('正在发送…', 'Sending…');
    const sent = item.status === 'delivered';
    const Icon = failed ? CircleAlert : Clock3;
    return <article className="bot-user-line" key={item.message.message_id}>
      <div className="bot-outgoing">
        <div className="bot-bubble">{item.message.text}</div>
        {!sent && item.message.workspace_once && <small className="bot-text">
          {copy('仅本次只读','Read only for this request')} · {item.message.workspace_once}
        </small>}
        {!sent && <div className={'bot-row bot-sent' + (failed ? ' failed' : '')} role={failed ? 'alert' : 'status'}>
          <Icon size={12} />
          <span>{status}</span>
          {failed && <>
            <button className="btn sm" disabled={reselect && !!(outbox.draft.text || outbox.draft.reply)} onClick={() => outbox.retry(item)}>
              <RotateCcw size={12} />{reselect ? copy('恢复原文','Restore text') : item.status === 'unknown' ? copy('核对回执','Check delivery') : copy('重新发送','Retry')}</button>
            <button className="btn ghost sm icon-only" aria-label={copy('放弃发送', 'Discard message')}
              onClick={() => outbox.discard(item.message.message_id)}><X size={13} /></button>
          </>}
        </div>}
      </div>
    </article>;
  });
}

interface Props {
  event: BotEnvelope;
  task?: BotTask;
  bots: BotDefinition[];
  reply: (task: BotTask) => void;
  exchange: OpenExchange;
  controls?: React.ReactNode;
}

export function ThreadRow({ event, task, bots, reply, exchange, controls }: Props) {
  const copy = useCopy();
  const { locale } = useI18n();
  const answer = copy('回复这项任务', 'Reply to task');
  const who = event.from === 'user' ? copy('你', 'You') : nameFor(event.from, bots);
  const when = new Date(event.created_at).toLocaleTimeString(locale, {hour: '2-digit', minute: '2-digit'});
  if (!inChat(event)) {
    if (!task || event.type !== 'task.result') return null;
    const label = copy('收到 ' + who + ' 的回复', 'Result from ' + who);
    return <button className="bot-receipt bot-row bot-wrap" onClick={e => exchange({
      taskId:task.task_id, messageId:event.message_id, opener:e.currentTarget,
    })}>
      <CheckCheck size={14} /><span className="bot-cut">{label}</span>
      <time>{when}</time><ChevronRight size={13} />
    </button>;
  }
  const [zh, en] = eventNames[event.type];
  const raw = event.payload.text || event.payload.objective;
  const text = event.type === 'task.progress' &&
    event.payload.progress_code === 'acp_steer_unsupported'
    ? copy('该 ACP 执行者不支持中途追加，主持 Bot 会在验收时纳入补充要求。', raw)
    : raw;
  const replyButton = task && task.state !== 'unknown' && task.state !== 'cancelling' && !task.blocked_tool && !task.workspace_choices?.length &&
    <button className="btn ghost icon-only sm bot-reply-action" onClick={() => reply(task)}
    title={answer} aria-label={answer}><Reply size={14} /></button>;
  if (event.from === 'user' && event.type === 'message.send') {
    return <article className="bot-user-line">
      {replyButton}
      <div className="bot-outgoing">
        <div className="bot-bubble" title={when}>{text}</div>
      </div>
    </article>;
  }
  if (event.type === 'task.delegate' || (event.parent_task_id && event.type === 'message.send')) {
    const to = nameFor(event.to, bots);
    const view = copy('查看交流', 'View exchange');
    const sent = copy('已发给 ' + to, 'Sent to ' + to);
    return <button className="bot-transfer bot-row" onClick={e => exchange({
      taskId:event.task_id, messageId:event.message_id, opener:e.currentTarget,
    })} aria-label={view + ' · ' + sent}>
      <strong className="bot-cut">{sent}</strong>
      <time>{when}</time>
      {task && (task.state === 'cancelled' || task.state === 'failed') &&
        <span className="bot-row">{copy('当前','Now')} <StateLabel state={task.state}/></span>}
      <span className="bot-transfer-link">{view}</span><ChevronRight size={14} />
    </button>;
  }
  const cancelling = event.type === 'task.cancel';
  return <article className="bot-response">
    <div className="bot-row">
      <strong className="bot-cut">{who}</strong>
      <time>{when}</time>
      {replyButton}
    </div>
    {cancelling ? <span>{copy('已请求取消，等待确认。', 'Cancellation requested. Awaiting confirmation.')}</span>
      : event.type === 'task.input_required' && (task?.budget_block || task?.pending_control || task?.blocked_tool || task?.workspace_choices?.length) ? null
      : event.type === 'task.failed' && task?.failure ? <FailureNotice compact failure={task.failure} fallback={text || copy(zh,en)} />
      : <MarkdownBody text={text || copy(zh, en)} allowImages={false} />}
    {controls}
  </article>;
}
