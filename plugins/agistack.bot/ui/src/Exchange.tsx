import { useEffect, useMemo, useRef } from 'react';
import { ArrowLeft, ArrowRight, ArrowDown, ListTree, LockKeyhole } from 'lucide-react';
import { useI18n } from '@agistack/plugin-ui-sdk';
import { MathText } from '@agistack/ui-primitives';
import { isActive, nameFor, type BotClient } from './client';
import { eventNames, StateLabel, useCopy } from './shared';
import { useReadingPosition, useTimeline, type Bookmarks } from './timeline';
import { exchangeText } from './exchangeText';
import { legacyCheckpointNotice } from './budget';
import { Older } from './ThreadRows';

import type { BotDefinition } from '@agistack/bot-contracts/generated/BotDefinition';
import type { BotEnvelope } from '@agistack/bot-contracts/generated/BotEnvelope';
import type { BotTask } from '@agistack/bot-contracts/generated/BotTask';

export interface ExchangeTarget {
  taskId: string;
  messageId?: string;
  opener?: HTMLElement;
}
export type OpenExchange = (target: ExchangeTarget) => void;

// Exchange navigation never changes the scope of the composer or its draft.
// Page only the selected delegation. Other requests are labels in a selector.
export function Exchange({ target, tasks, bots, live, page, close, inspect, open, select, bookmarks }: {
  bookmarks: Bookmarks;
  target: ExchangeTarget; tasks: BotTask[]; bots: BotDefinition[]; live: BotEnvelope[]; page: BotClient['page'];
  close: () => void; inspect: (task: BotTask) => void; open: OpenExchange; select: (id: string) => void;
}) {
  const copy = useCopy();
  const { locale } = useI18n();
  const task = tasks.find(t => t.task_id === target.taskId);
  const byId = new Map(tasks.map(t => [t.task_id, t]));
  const parentOf = (item: BotTask) => byId.get(item.parent_task_id ?? '')?.target;
  const parent = byId.get(task?.parent_task_id ?? '');
  const events = useMemo(() => live.filter(e => e.task_id === target.taskId), [live, target.taskId]);
  const timeline = useTimeline(events, page, '/exchange?task_id=' + encodeURIComponent(target.taskId));
  const scroll = useRef<HTMLDivElement>(null);
  const back = useRef<HTMLButtonElement>(null);
  const jump = target.messageId ? target : undefined;
  const position = useReadingPosition(scroll, timeline, bookmarks, 'exchange:' + target.taskId, true, jump);
  const sent = timeline.messages.find(e => e.type === 'task.delegate' || e.type === 'message.send');
  const sender = task && parentOf(task) || sent?.from;
  const recipient = task?.target ?? sent?.to;
  const related = task && sender && recipient ? tasks.filter(t => {
    if (!t.parent_task_id || t.control) return false;
    const from = parentOf(t);
    return (from === sender && t.target === recipient) || (from === recipient && t.target === sender);
  }) : [];
  const label = copy('协作交流记录', 'Collaboration transcript');

  useEffect(() => {
    if (!scroll.current?.contains(document.activeElement)) back.current?.focus({preventScroll:true});
  }, []);
  function senderName(name: string) {
    return name === 'user' ? copy('你', 'You') : exchangeText(nameFor(name, bots));
  }
  function participant(name: string) {
    const text = senderName(name);
    if (!bots.some(bot => !bot.archived && name === 'bot:' + bot.id)) return <strong className="bot-cut">{text}</strong>;
    return <button className="btn ghost sm" onClick={() => select(name)}
      aria-label={copy('打开与 ' + text + ' 的对话', 'Open chat with ' + text)}><span className="bot-cut">{text}</span></button>;
  }
  return <section className="bot-exchange-view" role="region" aria-label={label}
    onKeyDown={e => {
      if (e.key !== 'Escape' && !(e.altKey && e.key === 'ArrowLeft') && !(e.metaKey && e.key === '[')) return;
      e.preventDefault();
      e.stopPropagation();
      close();
    }}>
    <header className="bot-row bot-wrap">
      <button ref={back} className="btn ghost sm" onClick={close} aria-label={copy('返回对话','Back to conversation')}>
        <ArrowLeft size={15}/>{copy('返回','Back')}
      </button>
      <div className="bot-row bot-exchange-pair">
        {sender && recipient ? <>{participant(sender)}<ArrowRight size={14}/>{participant(recipient)}</> : label}
      </div>
      <span className="bot-row bot-readonly"><LockKeyhole size={13}/>{copy('只读', 'Read-only')}</span>
    </header>
    {task && <div className="bot-row bot-wrap bot-exchange-links">
      {related.length > 1 ? <select className="select-input" value={task.task_id}
        aria-label={copy('双方的其他交流','Exchanges between these participants')}
        onChange={e => open({taskId:e.target.value, opener:target.opener})}>
        {related.map(t => <option key={t.task_id} value={t.task_id}>
          {new Date(t.created_at).toLocaleString(locale)} · {exchangeText(t.objective).slice(0,100)}
        </option>)}
      </select> : <strong className="bot-cut">{exchangeText(task.objective)}</strong>}
      <StateLabel state={task.state} />
      <button className="btn sm" onClick={() => inspect(task)}>
        <ListTree size={14}/>{copy('查看任务', 'View task')}
      </button>
    </div>}
    <div className="bot-exchange bot-scroll" ref={scroll} onScroll={position.remember}>
      <div className="bot-thread">
        <Older timeline={timeline}/>
        {position.missing && <p role="status">{copy('未找到原消息，以下为仍可查看的记录。','Original message unavailable. Showing accessible entries.')}</p>}
        {!timeline.messages.length && !timeline.error && <div className="bot-empty">
          {timeline.loading ? copy('正在加载…', 'Loading…') : copy('还没有交流记录', 'No exchanges yet')}
        </div>}
        {timeline.messages.map(event => {
          const [zh, en] = eventNames[event.type];
          const body = event.type === 'task.failed' ? '' : legacyCheckpointNotice(event)
            ? copy('已保存任务进度。','Checkpoint saved.') : event.payload.text || event.payload.objective;
          return <article className="bot-exchange-line" key={event.message_id} tabIndex={-1}
            data-message-id={event.message_id} aria-current={target.messageId === event.message_id ? 'location' : undefined}>
            <div className="bot-row bot-wrap">
              <strong className="bot-cut">{senderName(event.from)}</strong><ArrowRight size={12}/>
              <span className="bot-cut">{senderName(event.to)}</span>
              <time>{new Date(event.created_at).toLocaleString(locale)}</time>
            </div>
            <div className="bot-exchange-type">{copy(zh,en)}
              {event.requirements_revision != null && <span> · {copy('要求','Requirements')} v{event.requirements_revision}</span>}
            </div>
            {body && <div className="bot-text">{event.type === 'task.result'
              ? <MathText text={exchangeText(body)} /> : exchangeText(body)}</div>}
          </article>;
        })}
      </div>
    </div>
    <footer className="bot-row bot-wrap">
      {parent && isActive(parent) && task?.state === 'completed' && <strong>
        {copy('待主持验收','Review pending')}
      </strong>}
      <span>{copy('仅供查看。返回对话后可发送消息。','Return to the conversation to send a message.')}</span>
      {position.detached && <button className="btn sm" onClick={position.latest}>
        <ArrowDown size={14}/>{copy('跳到最新消息','Jump to latest')}
      </button>}
    </footer>
  </section>;
}
