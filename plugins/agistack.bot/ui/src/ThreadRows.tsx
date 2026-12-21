import { CheckCheck, ChevronRight, CircleAlert, Clock3, Reply, RotateCcw, X } from 'lucide-react';

import { MarkdownBody } from '@agistack/ui-primitives';
import { inChat, nameFor } from './client';
import { eventKey, useBotI18n } from './i18n';
import { StateLabel } from './shared';
import { FailureNotice } from './FailureNotice';
import type { OpenExchange } from './Exchange';
import type { useTimeline } from './timeline';

import type { BotDefinition } from '@agistack/bot-contracts/generated/BotDefinition';
import type { BotEnvelope } from '@agistack/bot-contracts/generated/BotEnvelope';
import type { BotTask } from '@agistack/bot-contracts/generated/BotTask';
import type { Outbox } from './useOutbox';

export function Older({ timeline }: { timeline: ReturnType<typeof useTimeline> }) {
  const { bt } = useBotI18n();
  if (timeline.error) return <div className="bot-row bot-history-error" role="alert">
    <span>{timeline.error}</span>
    <button className="btn sm" onClick={timeline.fetchOlder}>{bt('bot.common.retry')}</button>
  </div>;
  if (!timeline.more) return null;
  return <div className="bot-older"><button className="btn ghost sm" onClick={timeline.fetchOlder} disabled={timeline.loading}>
    {timeline.loading ? bt('bot.common.loading') : bt('bot.thread.showEarlier')}
  </button></div>;
}

export function Outgoing({ outbox }: { outbox: Outbox }) {
  const { bt } = useBotI18n();
  return outbox.items.map(item => {
    const reselect = item.reselect && item.status === 'absent';
    const failed = item.status === 'unsaved' || item.status === 'unknown' || item.status === 'absent';
    const status = item.status === 'unsaved' ? bt('bot.thread.unsaved')
      : item.status === 'unknown' ? bt('bot.thread.deliveryUnknown')
      : reselect && item.reselect === 'acp' ? bt('bot.thread.noAckAcp')
      : reselect ? bt('bot.thread.noAckFolder')
      : item.status === 'absent' ? bt('bot.thread.noAckResend')
      : item.status === 'checking' ? bt('bot.thread.checkingDelivery') : bt('bot.thread.sending');
    const sent = item.status === 'delivered';
    const Icon = failed ? CircleAlert : Clock3;
    return <article className="bot-user-line" key={item.message.message_id}>
      <div className="bot-outgoing">
        <div className="bot-bubble">{item.message.text}</div>
        {!sent && item.message.workspace_once && <small className="bot-text">
          {bt('bot.conversation.readOnlyForRequest')} · {item.message.workspace_once}
        </small>}
        {!sent && <div className={'bot-row bot-sent' + (failed ? ' failed' : '')} role={failed ? 'alert' : 'status'}>
          <Icon size={12} />
          <span>{status}</span>
          {failed && <>
            <button className="btn sm" disabled={reselect && !!(outbox.draft.text || outbox.draft.reply)} onClick={() => outbox.retry(item)}>
              <RotateCcw size={12} />{reselect ? bt('bot.thread.restoreText') : item.status === 'unknown' ? bt('bot.thread.checkDelivery') : bt('bot.common.retry')}</button>
            <button className="btn ghost sm icon-only" aria-label={bt('bot.thread.discardMessage')}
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
  const { bt, locale } = useBotI18n();
  const answer = bt('bot.thread.replyToTask');
  const who = event.from === 'user' ? bt('bot.common.you') : nameFor(event.from, bots);
  const when = new Date(event.created_at).toLocaleTimeString(locale, { hour: '2-digit', minute: '2-digit' });
  if (!inChat(event)) {
    if (!task || event.type !== 'task.result') return null;
    const label = bt('bot.thread.resultFrom', { who });
    return <button className="bot-receipt bot-row bot-wrap" onClick={e => exchange({
      taskId: task.task_id, messageId: event.message_id, opener: e.currentTarget,
    })}>
      <CheckCheck size={14} /><span className="bot-cut">{label}</span>
      <time>{when}</time><ChevronRight size={13} />
    </button>;
  }
  const eventLabel = bt(eventKey(event.type));
  const raw = event.payload.text || event.payload.objective;
  const text = event.type === 'task.progress' &&
    event.payload.progress_code === 'acp_steer_unsupported'
    ? bt('bot.thread.acpSteerUnsupported')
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
    const view = bt('bot.thread.viewExchange');
    const sent = bt('bot.thread.sentTo', { to });
    return <button className="bot-transfer bot-row" onClick={e => exchange({
      taskId: event.task_id, messageId: event.message_id, opener: e.currentTarget,
    })} aria-label={view + ' · ' + sent}>
      <strong className="bot-cut">{sent}</strong>
      <time>{when}</time>
      {task && (task.state === 'cancelled' || task.state === 'failed') &&
        <span className="bot-row">{bt('bot.common.now')} <StateLabel state={task.state} /></span>}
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
    {cancelling ? <span>{bt('bot.thread.cancelRequested')}</span>
      : event.type === 'task.input_required' && (task?.budget_block || task?.pending_control || task?.blocked_tool || task?.workspace_choices?.length) ? null
      : event.type === 'task.failed' ? <FailureNotice compact failure={task?.failure} />
      : <MarkdownBody text={text || eventLabel} allowImages={false} />}
    {controls}
  </article>;
}
