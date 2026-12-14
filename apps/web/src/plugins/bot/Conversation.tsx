import { useLayoutEffect, useMemo, useRef, useState } from 'react';
import {
  ArrowDown, ArrowUp, AtSign, CircleAlert, Plus, Reply, X,
} from 'lucide-react';

import { useI18n } from '@/i18n/localeRuntime';
import { inChat, isActive, memberMentions, type BotClient } from './client';
import { ActionCard } from './ActionCard';
import { PrivateMemory } from './PrivateMemory';
import { Exchange, Older, Outgoing, ThreadRow } from './ThreadRows';
import { useReadCursor, useTimeline } from './timeline';
import { Avatar, StateLabel, useCopy } from './shared';

import type { BotDefinition } from '@/generated/BotDefinition';
import type { BotEnvelope } from '@/generated/BotEnvelope';
import type { BotRoom } from '@/generated/BotRoom';
import type { BotSnapshot } from '@/generated/BotSnapshot';
import type { BotTask } from '@/generated/BotTask';

import type { Outbox } from './useOutbox';

interface Props {
  data: BotSnapshot;
  conversation: string;
  bot?: BotDefinition;
  room?: BotRoom;
  tasks: BotTask[];
  messages: BotEnvelope[];
  members: BotDefinition[];
  client: BotClient;
  input: React.RefObject<HTMLTextAreaElement | null>;
  outbox: Outbox;
  foreground: boolean;
  exchangeId: string;
  exchange: (taskId: string) => void;
  library: () => void;
  inspect: (task: BotTask) => void;
  reply: (task: BotTask) => void;
  edit: () => void;
  connections: () => void;
}

export function Conversation({ data, conversation, bot, tasks, messages, members, client, input,
  outbox, foreground, exchangeId, exchange, inspect, reply, room, edit, connections, library }: Props) {
  const copy = useCopy();
  const { t, locale } = useI18n();
  const { draft, setDraft } = outbox;
  const timeline = useTimeline(messages, client.page, '/history?conversation_id=' + encodeURIComponent(conversation));
  const byId = useMemo(() => new Map(tasks.map(item => [item.task_id, item])), [tasks]);
  const visible = useMemo(() => {
    const received = new Set<string>();
    return timeline.messages.filter(event => {
      if (inChat(event)) return true;
      // A direct result produces a receipt only. Its internal body remains
      // confined to the read-only exchange and is not a user read cursor.
      if (event.type !== 'task.result' || !event.parent_task_id || event.parent_task_id !== event.root_task_id
        || event.from === 'user' || received.has(event.task_id)) return false;
      const task = byId.get(event.task_id);
      if (!task || task.control || task.state !== 'completed') return false;
      received.add(event.task_id);
      return true;
    });
  }, [timeline.messages, byId]);
  const scroll = useRef<HTMLDivElement>(null);
  const follow = useRef(true);
  const [showJump, setShowJump] = useState(false);
  useReadCursor(scroll, client.control, conversation, visible, foreground && !exchangeId);
  const [menu, setMenu] = useState(false);
  const lastResponse = useMemo(() => {
    const last = new Map<string, number>();
    for (const item of visible) {
      if (item.from !== 'user') last.set(item.task_id, item.seq);
    }
    return last;
  }, [visible]);
  const target = draft.reply ? byId.get(draft.reply) : undefined;
  const authorized = room ? members.filter(m => m.id !== bot?.id)
    : data.bots.filter(item => !item.disabled && !item.archived && bot?.targets.includes('bot:' + item.id));
  const privateMention = draft.remember && memberMentions(draft.text.trim(), authorized).length > 0;
  const disabled = !bot || bot.disabled || bot.archived;
  const available = tasks.filter(task => isActive(task) && !task.control);
  const attention = available.filter(task => task.state === 'waiting_approval' || task.state === 'unknown');
  const introducing = !visible.length && tasks.some(task => task.control && isActive(task));
  const label = copy('发送消息', 'Send message');
  const prompt = room || authorized.length
    ? copy('发送消息，或 @ 一位 Bot…', 'Send a message or @ a Bot…')
    : copy('发送消息…', 'Send a message…');

  useLayoutEffect(() => {
    if (follow.current && scroll.current) scroll.current.scrollTop = scroll.current.scrollHeight;
  }, [visible.length, outbox.items.length, attention.length]);
  useLayoutEffect(() => {
    if (!input.current) return;
    input.current.style.height = 'auto';
    input.current.style.height = Math.min(input.current.scrollHeight, 175) + 'px';
  }, [draft.text, input]);

  function send() {
    const text = draft.text.trim();
    if (disabled || !text || privateMention) return;
    client.setError('');
    follow.current = true;
    outbox.send(memberMentions(text, authorized));
  }

  function mention(botName: string) {
    const prefix = draft.text.trimEnd().replace(/@$/, '').trimEnd();
    setDraft({ text: (prefix ? prefix + ' ' : '') + '@' + botName + ' ' });
    setMenu(false);
    input.current?.focus();
  }

  function chooseMemory() {
    const area = input.current;
    const selected = area?.value.slice(area.selectionStart, area.selectionEnd).trim();
    setMenu(false);
    if (selected && draft.text.includes(selected) && [...selected].length <= 16000) {
      setDraft({remember: selected});
      client.setError('');
    } else {
      client.setError(copy('请先在输入框中选中要记住的文字，最多 16,000 个字符。',
        'Select the text to remember in the composer first, up to 16,000 characters.'));
    }
    area?.focus();
  }

  const activeExchange = byId.get(exchangeId);
  return <>
    <div className="bot-scroll" ref={scroll} role="log"
      onScroll={e => {
        const el = e.currentTarget;
        follow.current = el.scrollHeight - el.scrollTop - el.clientHeight < 60;
        setShowJump(!follow.current);
      }}>
      {visible.length || outbox.items.length || attention.length || timeline.more || timeline.error
        ? <div className="bot-thread">
          <Older timeline={timeline} />
          {visible.map((event, i) => {
            const task = byId.get(event.task_id);
            const when = new Date(event.created_at);
            const day = !i || new Date(visible[i - 1].created_at).toDateString() !== when.toDateString();
            return <div key={event.message_id} id={'bot-event-' + event.message_id} data-bot-seq={inChat(event) ? event.seq : undefined} data-bot-task={event.task_id}>
              {day && <div className="bot-day">
                {when.toLocaleDateString(locale, { weekday: 'short', month: 'short', day: 'numeric' })}
              </div>}
              <ThreadRow event={event} bots={data.bots} inspect={inspect} reply={reply} exchange={exchange}
                latest={lastResponse.get(event.task_id) === event.seq}
                task={task?.related_task_id ? byId.get(task.related_task_id) : task?.control ? undefined : task} />
              {!room && bot && task?.memory_receipt && lastResponse.get(event.task_id) === event.seq &&
                <PrivateMemory client={client} bot={bot.id} receipt={task.memory_receipt} />}
            </div>;
          })}
          <Outgoing outbox={outbox} />
          {attention.map(task => <ActionCard key={task.approval_id ?? task.task_id}
            task={task} control={client.control} bots={data.bots} />)}
        </div>
        : <div className="bot-welcome">
          <Avatar bot={bot} group={!!room} />
          <h1>{room?.name ?? bot?.name}</h1>
          <p>{introducing ? copy('正在准备介绍，你可以直接发送消息。', 'Preparing an introduction. You can send a message now.')
            : room ? copy('主持 Bot', 'Coordinator') + ' · ' + bot?.name
            : bot?.greeting || bot?.description || bot?.role || copy('今天想做什么？', 'What would you like to work on?')}</p>
          {room && <div className="bot-row bot-wrap">{authorized.map(member =>
            <button className="btn sm" key={member.id} onClick={() => mention(member.name)}>@{member.name}</button>)}</div>}
        </div>}
    </div>
    {exchangeId && <Exchange key={exchangeId} id={exchangeId} page={client.page} bots={data.bots}
      live={timeline.messages} close={() => exchange('')}
      inspect={activeExchange ? () => { exchange(''); inspect(activeExchange); } : undefined} />}
    {disabled ? <div className="bot-banner">
      <CircleAlert size={16} />{copy('负责此会话的 Bot 已停用', 'The coordinating Bot is unavailable')}
      <button className="btn sm" onClick={edit}>{copy('修改设置', 'Edit settings')}</button>
    </div> : <div className="bot-dock">
      {showJump && <button className="btn icon-only bot-latest" aria-label={copy('跳到最新消息', 'Jump to latest')}
        onClick={() => {
          if (scroll.current) scroll.current.scrollTop = scroll.current.scrollHeight;
          follow.current = true;
          setShowJump(false);
        }}><ArrowDown size={16} /></button>}
      {available.length > 0 && <div className="bot-queue">{available.map(task =>
        <button className="btn ghost sm" key={task.task_id} onClick={() => inspect(task)}>
          <StateLabel state={task.state} /><span className="bot-cut">{task.objective}</span>
        </button>)}</div>}
      {menu && <section className="bot-popover">
        <div className="bot-row">
          <strong>{copy('提及或回复', 'Mention or reply')}</strong>
          <button className="btn ghost icon-only sm" onClick={() => setMenu(false)} aria-label={t('common.close')}><X size={14} /></button>
        </div>
        {authorized.map(item => <button className="bot-entry bot-row" key={item.id} onClick={() => mention(item.name)}>
          <AtSign size={14} />{item.name}</button>)}
        {!room && <button className="bot-entry bot-row" onClick={() => { setMenu(false); library(); }}>
          <Plus size={14} />{copy('添加文件或公开链接', 'Add file or public link')}
        </button>}
        {!room && !draft.reply && draft.text.trim() && <button className="bot-entry bot-row" onClick={chooseMemory}>
          <Plus size={14} />{copy('将选中文字加入私人记忆', 'Remember selected text privately')}
        </button>}
        {tasks.filter(t => !t.control).slice(0, 12).map(task => <button className="bot-entry bot-row" key={task.task_id}
          onClick={() => { setMenu(false); reply(task); }}><Reply size={14} /><span className="bot-cut">{task.objective}</span></button>)}
        <button className="bot-entry bot-row" onClick={() => { setMenu(false); if (room) edit(); else connections(); }}>
          <Plus size={15} />{room ? copy('管理成员', 'Manage members') : copy('管理连接', 'Configure connections')}
        </button>
      </section>}
      {target && <div className="bot-row bot-reply">
        <Reply size={14} /><span className="bot-cut">{target.objective}</span>
        <button className="btn ghost icon-only sm" aria-label={copy('取消关联', 'Remove reply')}
          onClick={() => setDraft({reply: undefined})}><X size={14} /></button>
      </div>}
      {draft.remember && <div className="bot-row bot-reply">
        <span className="bot-cut" title={draft.remember}>{copy('发送时记住', 'Remember on send')} · {draft.remember}</span>
        <button className="btn ghost icon-only sm" aria-label={copy('取消记忆授权', 'Remove memory selection')}
          onClick={() => setDraft({remember: undefined})}><X size={14} /></button>
      </div>}
      {privateMention && <div className="bot-banner" role="alert">
        <CircleAlert size={16} />
        <span>{copy('请将私人记忆和 @ 提及分开发送。移除提及后，重新选中要记住的文字。',
          'Send private memories separately from @mentions. Remove the mention, then select the text to remember again.')}</span>
      </div>}
      <div className="bot-composer">
        <button className="btn ghost icon-only" title={copy('提及或回复', 'Mention or reply')}
          aria-label={copy('提及或回复', 'Mention or reply')} aria-expanded={menu}
          onClick={() => setMenu(!menu)}><Plus size={18} /></button>
        <textarea ref={input} rows={1} aria-label={prompt} placeholder={prompt} value={draft.text}
          onChange={e => {
            setDraft({ text: e.target.value });
            setMenu(authorized.length > 0 && /(^|\s)@$/.test(e.target.value));
          }}
          onKeyDown={e => {
            if (e.nativeEvent.isComposing) return;
            if (e.key === 'Escape' && menu) { e.preventDefault(); setMenu(false); }
            if (e.key === 'Enter' && !e.shiftKey) { e.preventDefault(); setMenu(false); send(); }
          }} />
        <button className="btn primary icon-only" title={label} aria-label={label}
          disabled={!draft.text.trim() || !!privateMention} onClick={() => { setMenu(false); send(); }}><ArrowUp size={17} /></button>
      </div>
    </div>}
  </>;
}
