import { useLayoutEffect, useRef } from 'react';
import { ArrowRight, CheckCheck, ChevronRight, CircleAlert, Clock3, ListTree, LockKeyhole, MessageSquarePlus, Reply, RotateCcw, X } from 'lucide-react';

import { MarkdownBody } from '@/components/MarkdownBody';
import { useI18n } from '@/i18n/localeRuntime';
import { inChat, nameFor, type BotClient } from './client';
import { eventNames, Modal, StateLabel, useCopy } from './shared';
import { FailureNotice } from './FailureNotice';
import { useTimeline } from './timeline';

import type { BotDefinition } from '@/generated/BotDefinition';
import type { BotEnvelope } from '@/generated/BotEnvelope';
import type { BotTask } from '@/generated/BotTask';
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

export function Exchange({ id, bots, live, page, close, inspect }: {
  id: string; bots: BotDefinition[]; live: BotEnvelope[]; page: BotClient['page']; close: () => void;
  inspect?: () => void;
}) {
  const copy = useCopy();
  const { locale } = useI18n();
  const timeline = useTimeline(live.filter(e => e.task_id === id), page, '/exchange?task_id=' + encodeURIComponent(id));
  const scroll = useRef<HTMLDivElement>(null);
  const follow = useRef(true);
  useLayoutEffect(() => {
    if (follow.current && scroll.current) scroll.current.scrollTop = scroll.current.scrollHeight;
  }, [timeline.messages.length]);
  function sender(name: string) {
    return name === 'user' ? copy('你', 'You') : nameFor(name, bots);
  }
  return <Modal title={copy('协作交流记录', 'Collaboration transcript')} close={close}>
    <div className="bot-exchange bot-form" ref={scroll} onScroll={e => {
      const el = e.currentTarget;
      follow.current = el.scrollHeight - el.scrollTop - el.clientHeight < 60;
    }}>
      <Older timeline={timeline} />
      {!timeline.messages.length && !timeline.error && <div className="bot-empty">
        {timeline.loading ? copy('正在加载…', 'Loading…') : copy('还没有交流记录', 'No exchanges yet')}
      </div>}
      {timeline.messages.map(event => {
        const [zh, en] = eventNames[event.type];
        const body = event.payload.text || event.payload.objective;
        return <article className="bot-exchange-line" key={event.message_id}>
          <div className="bot-row bot-wrap">
            <strong className="bot-cut">{sender(event.from)}</strong><ArrowRight size={12} />
            <span className="bot-cut">{sender(event.to)}</span>
            <time>{new Date(event.created_at).toLocaleString(locale)}</time>
          </div>
          <div className="bot-exchange-type">{copy(zh, en)}</div>
          {body && <div className="bot-text">{body}</div>}
        </article>;
      })}
    </div>
    <footer className="bot-row">
      <span className="bot-row bot-readonly"><LockKeyhole size={13} />{copy('只读', 'Read-only')}</span>
      {inspect && <button className="btn" onClick={inspect}><ListTree size={14} />{copy('查看任务', 'View task')}</button>}
    </footer>
  </Modal>;
}

export function Outgoing({ outbox }: { outbox: Outbox }) {
  const copy = useCopy();
  return outbox.items.map(item => {
    const failed = item.status === 'unknown' || item.status === 'absent';
    const status = item.status === 'unknown' ? copy('投递结果待确认，未重复发送。','Delivery unknown. No duplicate sent.')
      : item.status === 'absent' ? copy('未查到受理记录，可以重新发送。','No acknowledgement. You can resend.')
      : item.status === 'checking' ? copy('正在核对回执…','Checking delivery…') : copy('正在发送…', 'Sending…');
    const sent = item.status === 'delivered';
    const Icon = failed ? CircleAlert : sent ? CheckCheck : Clock3;
    return <article className="bot-user-line" key={item.message.message_id}>
      <div className="bot-outgoing">
        <div className="bot-bubble">{item.message.text}</div>
        <div className={'bot-row bot-sent' + (failed ? ' failed' : '')} role={failed ? 'alert' : 'status'}>
          <Icon size={12} />
          <span>{sent ? copy('已送达', 'Delivered') : status}</span>
          {failed && <>
            <button className="btn sm" onClick={() => outbox.retry(item)}>
              <RotateCcw size={12} />{item.status === 'unknown' ? copy('核对回执','Check delivery') : copy('重新发送','Retry')}</button>
            <button className="btn ghost sm icon-only" aria-label={copy('放弃发送', 'Discard message')}
              onClick={() => outbox.discard(item.message.message_id)}><X size={13} /></button>
          </>}
        </div>
      </div>
    </article>;
  });
}

interface Props {
  event: BotEnvelope;
  task?: BotTask;
  latest: boolean;
  bots: BotDefinition[];
  inspect: (task: BotTask) => void;
  reply: (task: BotTask) => void;
  exchange: (taskId: string) => void;
}

export function ThreadRow({ event, task, latest, bots, inspect, reply, exchange }: Props) {
  const copy = useCopy();
  const { locale } = useI18n();
  const answer = copy('回复这项任务', 'Reply to task');
  const who = event.from === 'user' ? copy('你', 'You') : nameFor(event.from, bots);
  const when = new Date(event.created_at).toLocaleTimeString(locale, {hour: '2-digit', minute: '2-digit'});
  if (!inChat(event)) {
    if (!task || event.type !== 'task.result') return null;
    const label = copy('收到 ' + who + ' 的结果', 'Result from ' + who);
    return <button className="bot-receipt bot-row" onClick={() => exchange(task.task_id)}>
      <CheckCheck size={14} /><span className="bot-cut">{label}</span>
      <time>{when}</time><ChevronRight size={13} />
    </button>;
  }
  const [zh, en] = eventNames[event.type];
  const raw = event.payload.text || event.payload.objective;
  const text = event.type === 'task.progress' &&
    raw === 'This ACP agent cannot accept changes during a turn. The coordinator will include your update in its review.'
    ? copy('该 ACP 执行者不支持中途追加，主持 Bot 会在验收时纳入补充要求。', raw)
    : raw;
  const replyButton = task && <button className="btn ghost icon-only sm" onClick={() => reply(task)}
    title={answer} aria-label={answer}><Reply size={14} /></button>;
  if (event.from === 'user' && event.type === 'message.send') {
    return <article className="bot-user-line">
      {replyButton}
      <div className="bot-outgoing">
        <div className="bot-bubble">{text}</div>
        <div className="bot-row bot-sent">
          <time>{when}</time><CheckCheck size={13} />{copy('已送达', 'Delivered')}
        </div>
      </div>
    </article>;
  }
  if (event.type === 'task.delegate' || (event.parent_task_id && event.type === 'message.send')) {
    const to = nameFor(event.to, bots);
    const view = copy('查看交流', 'View exchange');
    return <button className="bot-transfer bot-row" onClick={() => exchange(event.task_id)}
      aria-label={view + ' · ' + who + ' → ' + to}>
      <span className="bot-cut">{who}</span><ArrowRight size={13} />
      <strong className="bot-cut">{to}</strong>
      {task && (task.state === 'accepted'
        ? <span className="pill">{copy('已排队', 'Queued')}</span> : <StateLabel state={task.state} />)}
      <span className="bot-transfer-link">{view}</span><ChevronRight size={14} />
    </button>;
  }
  const approval = event.type === 'task.approval_required';
  // ACP approval details are a one-line title followed by optional raw
  // arguments. Keep each file request distinct without copying its arguments.
  const approvalTitle = approval && task?.changes?.length && event.from.startsWith('acp:')
    ? text.split('\n', 1)[0].slice(0, 160) : '';
  const cancelling = event.type === 'task.cancel';
  return <article className="bot-response">
    <div className="bot-row">
      <strong className="bot-cut">{who}</strong>
      <time>{when}</time>
      {replyButton}
    </div>
    {approval ? <span>{copy('已发起审批', 'Approval requested')} · {approvalTitle || task?.objective}</span>
      : cancelling ? <span>{copy('已请求取消，等待确认。', 'Cancellation requested. Awaiting confirmation.')}</span>
      : event.type === 'task.failed' && task?.failure ? <FailureNotice failure={task.failure} fallback={text || copy(zh,en)} />
      : <MarkdownBody text={text || copy(zh, en)} allowImages={false} />}
    {task && latest && <div className="bot-row bot-wrap">
      {event.type === 'task.input_required' && task.state === 'waiting_input' &&
        <button className="btn sm" onClick={() => reply(task)}><MessageSquarePlus size={13} />{copy('补充信息', 'Add details')}</button>}
      <button className="btn ghost sm" onClick={() => inspect(task)}>
        <ListTree size={13} /><StateLabel state={task.state} /><ChevronRight size={13} />
      </button>
    </div>}
  </article>;
}
