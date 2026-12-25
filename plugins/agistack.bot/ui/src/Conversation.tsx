import { useEffect, useLayoutEffect, useMemo, useRef, useState, type KeyboardEvent } from 'react';
import {
  ArrowDown, ArrowUp, AtSign, CircleAlert, Plus, Reply, X,
} from 'lucide-react';

import { AcpSelection, sharingTargets } from './AcpSelection';
import { ActionCard } from './ActionCard';
import { legacyCheckpointNotice } from './budget';
import { errorText, inChat, isActive, type BotClient } from './client';
import { ComposerMenus, insertMentionAtSelection, type SlashCommandId } from './ComposerMenus';
import { Exchange, type ExchangeTarget } from './Exchange';
import { useBotI18n } from './i18n';
import { PrivateMemory } from './PrivateMemory';
import { RecoveryActions, RoomPausedCard } from './RecoveryActions';
import { Avatar } from './shared';
import { LiveActivityRow, Older, Outgoing, ThreadRow } from './ThreadRows';
import { useReadCursor, useReadingPosition, useTimeline, type Bookmarks, type Location } from './timeline';
import { isImeComposing } from './ui/motion';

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
  onGoalCommand?: (args?: string) => boolean | void | Promise<boolean | void>;
  onSideCommand?: (args?: string) => void;
  onRoutineCommand?: (args?: string) => void;
  onNewPartCommand?: (args?: string) => void | Promise<unknown>;
}

export function Conversation({
  data, conversation, bot, tasks, messages, authorized, mentions, client, input,
  outbox, foreground, exchangeTarget, exchange, inspect, reply, room, edit, connections, library,
  select, settings, jump, bookmarks, workspace, workspaceOnce, clearOnce,
  onGoalCommand, onSideCommand, onRoutineCommand, onNewPartCommand,
}: Props) {
  const { bt, t, locale } = useBotI18n();
  const { draft, setDraft } = outbox;
  const timeline = useTimeline(messages, client.page, '/history?conversation_id=' + encodeURIComponent(conversation));
  const byId = useMemo(() => new Map(tasks.map(item => [item.task_id, item])), [tasks]);
  const visible = useMemo(() => {
    const received = new Set<string>();
    const approvals = new Map<string, number>();
    const cancelledTasks = new Set<string>();
    for (const e of timeline.messages) {
      if (e.type === 'task.approval_required' && inChat(e)) approvals.set(e.task_id, e.seq);
      if (e.type === 'task.cancelled') cancelledTasks.add(e.task_id);
    }
    return timeline.messages.filter(event => {
      if (event.type === 'task.accepted') return false;
      if (event.type === 'task.cancel') {
        const task = byId.get(event.task_id);
        if (cancelledTasks.has(event.task_id) || (task && task.state !== 'cancelling')) {
          return false;
        }
      }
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
  const [stopping, setStopping] = useState(false);
  const [newPartPending, setNewPartPending] = useState(false);
  const [goalPending, setGoalPending] = useState(false);
  const [commandHint, setCommandHint] = useState('');
  const [caret, setCaret] = useState(() => draft.text.length);
  const draftTextRef = useRef(draft.text);
  draftTextRef.current = draft.text;
  const composerKeyRef = useRef<(event: KeyboardEvent<HTMLTextAreaElement>) => boolean>(() => false);
  const mountedRef = useRef(true);
  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);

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
  const runningTasks = useMemo(
    () => tasks.filter(t =>
      !t.control && isActive(t) && !['waiting_approval', 'waiting_input', 'unknown'].includes(t.state),
    ),
    [tasks],
  );
  const stoppableTasks = useMemo(
    () => runningTasks.filter(t => t.state !== 'cancelling'),
    [runningTasks],
  );
  const allCancelling = runningTasks.length > 0 && stoppableTasks.length === 0;
  const mentionTargets = useMemo(() => {
    if (!room) return authorized;
    const roomMembers = data.bots.filter(b => !b.archived && !b.disabled && room.members.includes(b.id));
    return roomMembers.length > 0 ? roomMembers : authorized;
  }, [room, data.bots, authorized]);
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
  }, [active, position.detached, position.seeking, visible.length, outbox.items.length, attention.length, runningTasks.length]);

  async function runNewPart(targetArg?: string, clearDraftOnSuccess = false) {
    if (newPartPending) return;
    setNewPartPending(true);
    setCommandHint('');
    client.setError('');
    try {
      if (onNewPartCommand) {
        await onNewPartCommand(targetArg);
      } else {
        await client.newPart(conversation, targetArg);
      }
      if (!mountedRef.current) return;
      if (clearDraftOnSuccess) {
        setDraft({ text: '' });
        setCaret(0);
      }
    } catch (err) {
      if (mountedRef.current) setCommandHint(errorText(err, client.getLocale()));
    } finally {
      if (mountedRef.current) setNewPartPending(false);
    }
  }

  async function runGoalCommand(goalArgs: string, clearDraftOnSuccess: boolean) {
    if (goalPending) return;
    const submittedText = draftTextRef.current;
    setGoalPending(true);
    setCommandHint('');
    try {
      const outcome = await onGoalCommand?.(goalArgs);
      if (!mountedRef.current || outcome === false) return;
      if (clearDraftOnSuccess && draftTextRef.current === submittedText) {
        setDraft({ text: '' });
        setCaret(0);
      }
    } catch (err) {
      if (mountedRef.current) setCommandHint(errorText(err, client.getLocale()));
    } finally {
      if (mountedRef.current) setGoalPending(false);
    }
  }

  const hasActiveAdmin = useMemo(
    () => Boolean(
      room?.host_id &&
      room.members.includes(room.host_id) &&
      data.bots.some(b => b.id === room.host_id && !b.archived && !b.disabled && !b.private),
    ),
    [room, data.bots],
  );

  function send() {
    const text = draft.text.trim();
    if (disabled || !text || privateMention || scopeConflict || reselect || outbox.requiresAcp) return;
    const sideMatch = /^\/side(?:\s+([\s\S]*))?$/i.exec(text);
    if (sideMatch) {
      if (room) {
        setCommandHint(bt('bot.side.roomRejected'));
        return;
      }
      if (bot) {
        const question = (sideMatch[1] ?? '').trim();
        setCommandHint('');
        setDraft({ text: '' });
        setCaret(0);
        onSideCommand?.(question);
      }
      return;
    }
    const newPartMatch = /^\/new-part(?:\s+([\s\S]*))?$/i.exec(text);
    if (newPartMatch) {
      const targetArg = (newPartMatch[1] ?? '').trim() || undefined;
      void runNewPart(targetArg, true);
      return;
    }
    const goalMatch = /^\/goal(?:\s+([\s\S]*))?$/i.exec(text);
    if (goalMatch) {
      if (!room || !hasActiveAdmin) {
        setCommandHint(bt('bot.goal.commandRequiresAdmin'));
        return;
      }
      const goalArgs = (goalMatch[1] ?? '').trim();
      void runGoalCommand(goalArgs, true);
      return;
    }
    setCommandHint('');
    client.setError('');
    outbox.send(mentions, workspaceOnce);
    setCaret(0);
    clearOnce();
  }

  function mention(botName: string) {
    const area = input.current;
    const useTrackedCaret = area && area.selectionStart === 0 && area.selectionEnd === 0 && caret > 0;
    const start = area ? (useTrackedCaret ? caret : area.selectionStart) : draft.text.length;
    const end = area ? (useTrackedCaret ? caret : area.selectionEnd) : draft.text.length;
    const { nextText, nextCaret } = insertMentionAtSelection(draft.text, start, end, botName);
    setDraft({ text: nextText });
    setCaret(nextCaret);
    setMenu(false);
    requestAnimationFrame(() => {
      area?.focus();
      area?.setSelectionRange(nextCaret, nextCaret);
    });
  }

  function chooseMemory() {
    const area = input.current;
    const selected = area?.value.slice(area.selectionStart, area.selectionEnd).trim();
    setMenu(false);
    if (area) setCaret(area.selectionStart);
    if (selected && draft.text.includes(selected) && [...selected].length <= 16000) {
      setDraft({ remember: selected });
      client.setError('');
    } else {
      client.setError(bt('bot.conversation.selectMemoryFirst'));
    }
    area?.focus();
  }

  function planRoutine(fromSlash = false) {
    setMenu(false);
    if ((!fromSlash && draft.text) || draft.reply || draft.nonce || workspaceOnce) {
      client.setError(bt('bot.conversation.draftSafeRoutine'));
    } else {
      const next = bt('bot.conversation.planRoutinePrompt');
      setDraft({ text: next });
      setCaret(next.length);
    }
    input.current?.focus();
  }

  function handleSlashCommand(command: SlashCommandId) {
    setMenu(false);
    setCommandHint('');
    if (command === 'goal') {
      if (!room || !hasActiveAdmin) setCommandHint(bt('bot.goal.commandRequiresAdmin'));
      else void runGoalCommand('', false);
    } else if (command === 'side') {
      if (room) setCommandHint(bt('bot.side.roomRejected'));
      else onSideCommand?.('');
    } else if (command === 'routine') {
      if (onRoutineCommand) onRoutineCommand();
      else planRoutine(true);
    } else if (command === 'new-part') {
      void runNewPart(undefined, false);
    }
  }

  async function handleStopLive() {
    if (stopping || stoppableTasks.length === 0) return;
    setStopping(true);
    try {
      if (room) {
        client.setError('');
        await client.stopRoom(room.id);
      } else {
        const runningIds = new Set(stoppableTasks.map(t => t.task_id));
        const targets = stoppableTasks.filter(t => !t.parent_task_id || !runningIds.has(t.parent_task_id));
        const toCancel = targets.length > 0 ? targets : stoppableTasks;
        await Promise.all(
          toCancel.map(t =>
            client.control({ action: 'cancel', task_id: t.task_id, expected_revision: t.revision }),
          ),
        );
      }
    } catch (e) {
      client.setError(errorText(e, client.getLocale()));
    } finally {
      if (mountedRef.current) setStopping(false);
    }
  }

  const hasThread = Boolean(
    visible.length || outbox.items.length || attention.length ||
    runningTasks.length || room?.idle_paused || timeline.more || timeline.error,
  );
  const isMultiline = draft.text.includes('\n');

  return <>
    {exchangeTarget && <Exchange key={exchangeTarget.taskId} target={exchangeTarget} bookmarks={bookmarks}
      tasks={tasks} page={client.page} bots={data.bots} live={timeline.messages}
      close={() => exchange()} open={exchange} inspect={inspect} select={select} />}
    <div className="bot-conversation" hidden={!!exchangeTarget}>
    <div className="bot-scroll" ref={scroll} role="log" onScroll={position.remember}>
      {position.missing && <p role="status">{bt('bot.conversation.originalMessageMissing')}</p>}
      {hasThread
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
                : <ThreadRow event={event} bots={data.bots} room={room} reply={reply} exchange={exchange}
                    task={task?.control ? related : task}
                    controls={showRecovery && <RecoveryActions compact task={task} tasks={tasks} control={client.control} inspect={inspect}
                      checkpointRevision={event.type === 'task.input_required' ? event.requirements_revision : undefined}
                      settings={settings} bots={data.bots} reply={reply} />} />}
              {!room && bot && task?.memory_receipt && lastResponse.get(event.task_id) === event.seq &&
                <PrivateMemory client={client} bot={bot.id} receipt={task.memory_receipt} />}
            </div>;
          })}
          {room?.idle_paused && <RoomPausedCard key={`${room.id}:${room.version}:paused`} room={room} control={client.control} />}
          <Outgoing outbox={outbox} />
          <LiveActivityRow
            tasks={tasks}
            runningTasks={runningTasks}
            bots={data.bots}
            room={room}
            stopping={stopping || allCancelling}
            onStop={() => void handleStopLive()}
          />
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
      <ComposerMenus
        text={draft.text}
        caret={caret}
        inputRef={input}
        room={room}
        bot={bot}
        bots={data.bots}
        mentionTargets={mentionTargets}
        suppressed={menu || !active || sharing}
        onChangeText={(nextText, nextCaret) => {
          setDraft({ text: nextText });
          setCaret(nextCaret);
        }}
        onSlashCommand={handleSlashCommand}
        keyHandlerRef={composerKeyRef}
      />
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
        <button className="bot-entry bot-row" onClick={() => planRoutine(false)}>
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
      {commandHint && <div className="bot-banner" role="alert">
        <CircleAlert size={16} />
        <span>{commandHint}</span>
        <button type="button" className="btn ghost icon-only sm" aria-label={t('common.close')}
          onClick={() => setCommandHint('')}><X size={14} /></button>
      </div>}
      <div className="bot-composer" data-multiline={isMultiline ? 'true' : undefined}>
        <button className="btn ghost icon-only" title={bt('bot.conversation.mentionOrReply')}
          aria-label={bt('bot.conversation.mentionOrReply')} aria-expanded={menu}
          onClick={() => setMenu(!menu)}><Plus size={18} /></button>
        <textarea ref={input} rows={1} aria-label={prompt} placeholder={prompt} value={draft.text}
          onChange={e => {
            if (commandHint) setCommandHint('');
            setDraft({ text: e.target.value });
            setCaret(e.target.selectionStart ?? e.target.value.length);
          }}
          onSelect={e => setCaret(e.currentTarget.selectionStart ?? 0)}
          onClick={e => setCaret(e.currentTarget.selectionStart ?? 0)}
          onKeyUp={e => setCaret(e.currentTarget.selectionStart ?? 0)}
          onKeyDown={e => {
            if (composerKeyRef.current(e)) return;
            if (isImeComposing(e)) return;
            if (e.key === 'Escape' && menu) { e.preventDefault(); e.stopPropagation(); setMenu(false); return; }
            if (e.key === 'Enter' && !e.shiftKey) { e.preventDefault(); setMenu(false); send(); }
          }} />
        <button className="btn primary icon-only" title={label} aria-label={label}
          disabled={!draft.text.trim() || !!privateMention || scopeConflict || reselect || outbox.requiresAcp || newPartPending}
          onClick={() => { setMenu(false); send(); }}><ArrowUp size={17} /></button>
      </div>
    </div>}
    </div>
  </>;
}
