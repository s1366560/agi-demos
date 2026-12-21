import { useLayoutEffect, useMemo, useRef, useState } from 'react';
import {
  ArrowDown, ArrowUp, AtSign, CircleAlert, Plus, Reply, X,
} from 'lucide-react';

import { inChat, isActive, type BotClient } from './client';
import { AcpSelection, sharingTargets } from './AcpSelection';
import { ActionCard } from './ActionCard';
import { legacyCheckpointNotice } from './budget';
import { useBotI18n } from './i18n';
import { PrivateMemory } from './PrivateMemory';
import { RecoveryActions } from './RecoveryActions';
import { Exchange, type ExchangeTarget } from './Exchange';
import { Older, Outgoing, ThreadRow } from './ThreadRows';
import { useReadCursor, useReadingPosition, useTimeline, type Bookmarks, type Location } from './timeline';
import { Avatar } from './shared';

import type { BotDefinition } from '@agistack/bot-contracts/generated/BotDefinition';
import type { BotEnvelope } from '@agistack/bot-contracts/generated/BotEnvelope';
import type { BotRoom } from '@agistack/bot-contracts/generated/BotRoom';
import type { BotSnapshot } from '@agistack/bot-contracts/generated/BotSnapshot';
import type { BotTask } from '@agistack/bot-contracts/generated/BotTask';

import type { Outbox } from './useOutbox';

interface Props {
  data: BotSnapshot;
  conversation: string;
  bot?: BotDefinition;
  room?: BotRoom;
  tasks: BotTask[];
  messages: BotEnvelope[];
  authorized: BotDefinition[];
  mentions: string[];
  client: BotClient;
  input: React.RefObject<HTMLTextAreaElement | null>;
  outbox: Outbox;
  foreground: boolean;
  exchangeTarget?: ExchangeTarget;
  exchange: (target?: ExchangeTarget) => void;
  select: (conversation: string) => void;
  settings: (bot: BotDefinition, area?: 'model' | 'permissions') => void;
  jump?: Location;
  bookmarks: Bookmarks;
  workspace: () => void;
  workspaceOnce?: string;
  clearOnce: () => void;
  library: () => void;
  inspect: (task: BotTask) => void;
  reply: (task: BotTask) => void;
  edit: () => void;
  connections: () => void;
}

export function Conversation({ data, conversation, bot, tasks, messages, authorized, mentions, client, input,
  outbox, foreground, exchangeTarget, exchange, inspect, reply, room, edit, connections, library,
  select, settings, jump, bookmarks, workspace, workspaceOnce, clearOnce }: Props) {
  const { bt, t, locale } = useBotI18n();
  const { draft, setDraft } = outbox;
  const timeline = useTimeline(messages, client.page, '/history?conversation_id=' + encodeURIComponent(conversation));
  const byId = useMemo(() => new Map(tasks.map(item => [item.task_id, item])), [tasks]);
  const visible = useMemo(() => {
    const received = new Set<string>();
    const approvals = new Map<string, number>();
    for (const e of timeline.messages) {
      if (e.type === 'task.approval_required' && inChat(e)) approvals.set(e.task_id, e.seq);
    }
    return timeline.messages.filter(event => {
      if (event.type === 'task.accepted') return false;
      if (legacyCheckpointNotice(event) && !byId.get(event.task_id)?.budget_block) return false;
      if (event.type === 'task.approval_required') {
        const task = byId.get(event.task_id);
        return approvals.get(event.task_id) === event.seq && task?.state === 'waiting_approval' && !task.tracking_stopped;
      }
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
  const active = foreground && !exchangeTarget;
  const position = useReadingPosition(scroll, timeline, bookmarks, conversation, active, jump);
  useReadCursor(scroll, client.control, conversation, visible, active && !position.seeking);
  const [menu, setMenu] = useState(false);
  const [sharing, setSharing] = useState(false);
  const canShare = !room && !draft.reply && !draft.remember && !workspaceOnce && !mentions.length &&
    (!draft.nonce || outbox.requiresAcp) && sharingTargets(bot).length > 0;
  const lastResponse = useMemo(() => {
    const last = new Map<string, number>();
    for (const item of visible) {
      if (item.from !== 'user') last.set(item.task_id, item.seq);
    }
    return last;
  }, [visible]);
  const target = draft.reply ? byId.get(draft.reply) : undefined;
  const privateMention = draft.remember && mentions.length > 0;
  const reselect = outbox.requiresWorkspace && !workspaceOnce;
  const scopeConflict = !!workspaceOnce && !!(mentions.length || draft.reply || draft.remember || room || bot?.workspace);
  const disabled = !bot || bot.disabled || bot.archived;
  // Pin each decision to its original turn so a newer independent answer
  // stays last. Older, unpaged actions are still available above the thread.
  const attention = tasks.filter(t => !t.control && isActive(t) && (t.state === 'waiting_approval' || t.state === 'unknown' ||
    (t.state === 'waiting_input' && (t.blocked_tool || t.workspace_choices?.length) && !lastResponse.has(t.task_id))));
  const decisionAt = useMemo(() => {
    const positions = new Map<string, number>();
    for (const e of visible) {
      const task = byId.get(e.task_id);
      if (e.type === 'task.approval_required' ||
          (task?.state === 'unknown' && !task.tracking_stopped && e.type === 'task.progress')) positions.set(e.task_id, e.seq);
    }
    return positions;
  }, [visible, byId]);
  const introducing = !visible.length && tasks.some(task => task.control && isActive(task));
  const label = bt('bot.conversation.sendMessage');
  const prompt = room || authorized.length
    ? bt('bot.conversation.promptMention')
    : bt('bot.conversation.promptPlain');

  useLayoutEffect(() => {
    if (!input.current) return;
    input.current.style.height = 'auto';
    input.current.style.height = Math.min(input.current.scrollHeight, 175) + 'px';
  }, [draft.text, input, exchangeTarget]);

  useLayoutEffect(() => {
    if (active && !position.detached && !position.seeking && scroll.current) {
      scroll.current.scrollTop = scroll.current.scrollHeight;
    }
  }, [active, position.detached, position.seeking, visible.length, outbox.items.length, attention.length]);

  function send() {
    const text = draft.text.trim();
    if (disabled || !text || privateMention || scopeConflict || reselect || outbox.requiresAcp) return;
    client.setError('');
    outbox.send(mentions, workspaceOnce);
    clearOnce();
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
      setDraft({ remember: selected });
      client.setError('');
    } else {
      client.setError(bt('bot.conversation.selectMemoryFirst'));
    }
    area?.focus();
  }

  function planRoutine() {
    setMenu(false);
    if (draft.text || draft.reply || draft.nonce || workspaceOnce) {
      client.setError(bt('bot.conversation.draftSafeRoutine'));
    } else {
      setDraft({ text: bt('bot.conversation.planRoutinePrompt') });
    }
    input.current?.focus();
  }

  return <>
    {exchangeTarget && <Exchange key={exchangeTarget.taskId} target={exchangeTarget} bookmarks={bookmarks}
      tasks={tasks} page={client.page} bots={data.bots} live={timeline.messages}
      close={() => exchange()} open={exchange} inspect={inspect} select={select} />}
    <div className="bot-conversation" hidden={!!exchangeTarget}>
    <div className="bot-scroll" ref={scroll} role="log" onScroll={position.remember}>
      {position.missing && <p role="status">{bt('bot.conversation.originalMessageMissing')}</p>}
      {visible.length || outbox.items.length || attention.length || timeline.more || timeline.error
        ? <div className="bot-thread">
          <Older timeline={timeline} />
          {attention.filter(t => !decisionAt.has(t.task_id)).map(task => task.state === 'waiting_input'
            ? <RecoveryActions key={task.task_id} task={task} tasks={tasks} control={client.control} inspect={inspect}
                settings={settings} bots={data.bots} reply={reply} />
            : <ActionCard key={task.approval_id ?? task.task_id} task={task} control={client.control} bots={data.bots} />)}
          {visible.map((event, i) => {
            const task = byId.get(event.task_id);
            const latest = lastResponse.get(event.task_id) === event.seq;
            const showRecovery = task && latest && !task.control && inChat(event);
            const related = task?.related_task_id ? byId.get(task.related_task_id) : undefined;
            const when = new Date(event.created_at);
            const day = !i || new Date(visible[i - 1].created_at).toDateString() !== when.toDateString();
            return <div key={event.message_id} id={'bot-event-' + event.message_id} data-bot-seq={inChat(event) ? event.seq : undefined} data-bot-task={event.task_id}
              data-message-id={event.message_id} tabIndex={-1}>
              {day && <div className="bot-day">
                {when.toLocaleDateString(locale, { weekday: 'short', month: 'short', day: 'numeric' })}
              </div>}
              {task && decisionAt.get(task.task_id) === event.seq
                ? <ActionCard key={task.approval_id ?? task.task_id} task={task} control={client.control} bots={data.bots} />
                : <ThreadRow event={event} bots={data.bots} reply={reply} exchange={exchange}
                    task={task?.control ? related : task}
                    controls={showRecovery && <RecoveryActions compact task={task} tasks={tasks} control={client.control} inspect={inspect}
                      checkpointRevision={event.type === 'task.input_required' ? event.requirements_revision : undefined}
                      settings={settings} bots={data.bots} reply={reply} />} />}
              {!room && bot && task?.memory_receipt && lastResponse.get(event.task_id) === event.seq &&
                <PrivateMemory client={client} bot={bot.id} receipt={task.memory_receipt} />}
            </div>;
          })}
          <Outgoing outbox={outbox} />
        </div>
        : <div className="bot-welcome">
          <Avatar bot={bot} group={!!room} />
          <h1>{room?.name ?? bot?.name}</h1>
          <p>{introducing ? bt('bot.conversation.preparingIntro')
            : room ? bt('bot.conversation.coordinator') + ' · ' + bot?.name
            : bot?.greeting || bot?.description || bot?.role || bt('bot.conversation.defaultGreeting')}</p>
          {!room && bot && !disabled && <div className="bot-row bot-wrap">
            {!bot.workspace && <button className="btn sm" onClick={workspace}>
              {bot.autonomous ? bt('bot.editor.sectionPermissions') : bt('bot.conversation.chooseWorkspace')}</button>}
            <button className="btn sm" onClick={connections}>{bt('bot.conversation.configureConnections')}</button>
          </div>}
          {room && <div className="bot-row bot-wrap">{authorized.map(member =>
            <button className="btn sm" key={member.id} onClick={() => mention(member.name)}>@{member.name}</button>)}</div>}
        </div>}
    </div>
    {disabled ? <div className="bot-banner">
      <CircleAlert size={16} />{bt('bot.conversation.botUnavailable')}
      <button className="btn sm" onClick={edit}>{bt('bot.conversation.editSettings')}</button>
    </div> : <div className="bot-dock">
      {position.detached && <button className="btn icon-only bot-latest" aria-label={bt('bot.conversation.jumpToLatest')}
        onClick={position.latest}><ArrowDown size={16} /></button>}
      {menu && <section className="bot-popover">
        <div className="bot-row">
          <strong>{bt('bot.conversation.mentionOrReply')}</strong>
          <button className="btn ghost icon-only sm" onClick={() => setMenu(false)} aria-label={t('common.close')}><X size={14} /></button>
        </div>
        {authorized.map(item => <button className="bot-entry bot-row" key={item.id} onClick={() => mention(item.name)}>
          <AtSign size={14} />{item.name}</button>)}
        {!room && <button className="bot-entry bot-row" onClick={() => { setMenu(false); workspace(); }}>
          <Plus size={14} />{bot?.autonomous ? bt('bot.editor.sectionPermissions') : bt('bot.conversation.chooseWorkspace')}
        </button>}
        <button className="bot-entry bot-row" onClick={planRoutine}>
          <Plus size={14} />{bt('bot.conversation.planRoutine')}
        </button>
        {!room && <button className="bot-entry bot-row" onClick={() => { setMenu(false); library(); }}>
          <Plus size={14} />{bt('bot.conversation.addFileOrLink')}
        </button>}
        {!room && !draft.reply && !workspaceOnce && draft.text.trim() && <button className="bot-entry bot-row" onClick={chooseMemory}>
          <Plus size={14} />{bt('bot.conversation.rememberSelected')}
        </button>}
        <button className="bot-entry bot-row" onClick={() => { setMenu(false); if (room) edit(); else connections(); }}>
          <Plus size={15} />{room ? bt('bot.conversation.manageMembers') : bt('bot.conversation.configureConnections')}
        </button>
      </section>}
      {canShare && draft.text.trim() && <div className="bot-row bot-reply bot-wrap">
        <span>{outbox.requiresAcp ? bt('bot.conversation.selectFilesAgain') : bt('bot.conversation.normalSendsAcp')}</span>
        <button className="btn sm" onClick={() => { setMenu(false); setSharing(true); }}>{bt('bot.conversation.chooseFilesAcp')}</button>
      </div>}
      {sharing && canShare && bot && <AcpSelection key={bot.version} bot={bot} client={client} close={() => setSharing(false)}
        send={scope => { outbox.send([], undefined, scope); setSharing(false); }} />}
      {workspaceOnce && <div className="bot-row bot-reply">
        <span className="bot-cut" title={workspaceOnce}>{bt('bot.conversation.readOnlyForRequest')} · {workspaceOnce}</span>
        <button className="btn ghost icon-only sm" aria-label={bt('bot.conversation.removeTempWorkspace')}
          onClick={clearOnce}><X size={14} /></button>
      </div>}
      {target && <div className="bot-row bot-reply">
        <Reply size={14} /><span className="bot-cut">{bt('bot.conversation.followUpOn')} · {target.objective}</span>
        <button className="btn ghost icon-only sm" aria-label={bt('bot.conversation.removeReply')}
          onClick={() => setDraft({ reply: undefined })}><X size={14} /></button>
      </div>}
      {draft.remember && <div className="bot-row bot-reply">
        <span className="bot-cut" title={draft.remember}>{bt('bot.conversation.rememberOnSend')} · {draft.remember}</span>
        <button className="btn ghost icon-only sm" aria-label={bt('bot.conversation.removeMemorySelection')}
          onClick={() => setDraft({ remember: undefined })}><X size={14} /></button>
      </div>}
      {privateMention && <div className="bot-banner" role="alert">
        <CircleAlert size={16} />
        <span>{bt('bot.conversation.privateMentionError')}</span>
      </div>}
      {reselect && <div className="bot-banner" role="alert">
        <span>{bt('bot.conversation.reselectFolderError')}</span>
        <button className="btn sm" onClick={workspace}>{bt('bot.conversation.chooseWorkspace')}</button>
      </div>}
      {scopeConflict && <div className="bot-banner" role="alert">
        <CircleAlert size={16} />
        <span>{bt('bot.conversation.scopeConflictError')}</span>
      </div>}
      <div className="bot-composer">
        <button className="btn ghost icon-only" title={bt('bot.conversation.mentionOrReply')}
          aria-label={bt('bot.conversation.mentionOrReply')} aria-expanded={menu}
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
          disabled={!draft.text.trim() || !!privateMention || scopeConflict || reselect || outbox.requiresAcp} onClick={() => { setMenu(false); send(); }}><ArrowUp size={17} /></button>
      </div>
    </div>}
    </div>
  </>;
}
