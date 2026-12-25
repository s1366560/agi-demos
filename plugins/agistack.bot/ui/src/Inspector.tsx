import { useLayoutEffect, useMemo, useRef, useState } from 'react';
import {
  ArrowLeft, ChevronRight, MessageSquarePlus, MessagesSquare,
  Search, Settings, X,
} from 'lucide-react';

import { MarkdownBody } from '@agistack/ui-primitives';
import { isActive, nameFor, type BotClient } from './client';
import { FailureNotice } from './FailureNotice';
import { RecoveryActions } from './RecoveryActions';
import { legacyCheckpointNotice } from './budget';
import { useDecision } from './ActionSessions';
import type { RequestGroup } from './requests';
import type { OpenExchange } from './Exchange';
import { ReadEvidence, ReviewProgress } from './Evidence';
import { ActionCard } from './ActionCard';
import { FileChanges } from './FileChanges';
import { Routines } from './Routines';
import { Library } from './Library';
import { Older } from './ThreadRows';
import { TaskArchive } from './TaskArchive';
import { useTimeline } from './timeline';
import { TaskSource, TaskState, Section, ordinaryQuestion, taskPrompts } from './TaskFeed';
import { eventKey, useBotI18n } from './i18n';
import { Avatar } from './shared';

import type { BotDefinition } from '@agistack/bot-contracts/generated/BotDefinition';
import type { BotEnvelope } from '@agistack/bot-contracts/generated/BotEnvelope';
import type { PluginUiSdk } from '@agistack/plugin-ui-sdk';
import type { BotRoom } from '@agistack/bot-contracts/generated/BotRoom';
import type { BotSnapshot } from '@agistack/bot-contracts/generated/BotSnapshot';
import type { BotTask } from '@agistack/bot-contracts/generated/BotTask';

export type InspectorMode = 'activity' | 'tasks' | 'library';

interface Props {
  center?: boolean;
  embedded?: boolean;
  sdk: PluginUiSdk;
  conversation: string;
  client: BotClient;
  exchange: OpenExchange;
  settings: (bot: BotDefinition, area?: 'model' | 'permissions') => void;
  groups: RequestGroup[];
  jumpToMessage: (task: BotTask) => void;
  data: BotSnapshot;
  bot?: BotDefinition;
  room?: BotRoom;
  members: BotDefinition[];
  tasks: BotTask[];
  messages: BotEnvelope[];
  control: BotClient['control'];
  mode: InspectorMode;
  change: (mode: InspectorMode) => void;
  edit: () => void;
  close: () => void;
  detail: string;
  setDetail: (id: string) => void;
  reply: (task: BotTask) => void;
}

function CancelAction({ task, control }: { task: BotTask; control: BotClient['control'] }) {
  const { bt } = useBotI18n();
  const { working, pendingAction, acceptedAction, submit } = useDecision(task, control);
  const stopping = task.state === 'cancelling' || pendingAction === 'cancel' || acceptedAction === 'cancel';
  return <button className="btn danger sm" aria-label={bt('bot.inspector.cancelTask')} disabled={working || task.state === 'cancelling'} onClick={() => void submit('cancel')}>
    {stopping ? bt('bot.activity.stopping') : bt('bot.inspector.cancelTask')}
  </button>;
}

function TaskNode({ task, descendants, data, select }: {
  task: BotTask; descendants: Map<string, BotTask[]>; data: BotSnapshot; select: (id: string) => void;
}) {
  return <div className="bot-tree">
    <button className="bot-entry" onClick={() => select(task.task_id)}>
      <span className="bot-row">
        <strong className="bot-cut">{task.objective}</strong>
        <TaskState task={task} bots={data.bots} />
      </span>
      <TaskSource task={task} data={data} />
    </button>
    {descendants.get(task.task_id)?.map(child =>
      <TaskNode key={child.task_id} task={child} descendants={descendants} data={data} select={select} />)}
  </div>;
}

interface ActivityProps {
  messages: BotEnvelope[];
  bots: BotDefinition[];
  task: BotTask;
  page: BotClient['page'];
}

function TaskDetails(props: ActivityProps) {
  const { bt, locale } = useBotI18n();
  const [expanded, setExpanded] = useState(false);
  const { task, bots } = props;
  const recent = props.messages.filter(event => projectedEvent(event, task)).slice(-4);
  return <>
    {!expanded && recent.length > 0 && <ol className="bot-milestones" aria-label={bt('bot.inspector.recentActivity')}>
      {recent.map(event => <li key={event.message_id}>
        <time>{new Date(event.created_at).toLocaleTimeString(locale, { hour: '2-digit', minute: '2-digit' })}</time>
        <span>{event.type === 'task.input_required' ? bt('bot.inspector.inputRequested') : bt(eventKey(event.type))}</span>
        <small className="bot-cut">{event.from === 'user' ? bt('bot.common.you') : nameFor(event.from, bots)}</small>
      </li>)}
    </ol>}
    <details onToggle={event => setExpanded(event.currentTarget.open)}>
      <summary>{bt('bot.inspector.taskDetails')}</summary>
      {expanded && <>
        <small>{nameFor(task.target, bots)}</small>
        <div className="bot-text"><code>{task.request_id}<br />{task.task_id}</code></div>
        <Activity {...props} />
      </>}
    </details>
  </>;
}

function projectedEvent(event: BotEnvelope, task: BotTask) {
  return event.task_id === task.task_id && event.conversation_id === task.conversation_id &&
    event.audience !== 'agent' && (event.visible !== false || event.audience === 'activity') &&
    !legacyCheckpointNotice(event);
}

function Activity({ messages, bots, task, page }: ActivityProps) {
  const { bt, locale } = useBotI18n();
  const query = '/history?conversation_id=' + encodeURIComponent(task.conversation_id) + '&task_id=' + encodeURIComponent(task.task_id);
  const timeline = useTimeline(messages, page, query);
  return <>
    {timeline.messages.slice().reverse().map(event => {
      if (!projectedEvent(event, task)) return null;
      const by = event.from === 'user' ? bt('bot.common.you') : nameFor(event.from, bots);
      return <section key={event.seq} className="bot-activity">
        <div className="bot-row">
          <strong>{bt(eventKey(event.type))}</strong>
          <time>{new Date(event.created_at).toLocaleString(locale)}</time>
        </div>
        <span className="bot-text">
          {by}{event.type !== 'task.failed' && <> · {event.payload.text || event.payload.objective || nameFor(event.to, bots)}</>}
        </span>
      </section>;
    })}
    <Older timeline={timeline} />
    {timeline.archived && <button className="btn ghost sm" onClick={() => void timeline.reloadLatest()}>
      {bt('bot.conversation.jumpToLatest')}</button>}
  </>;
}

export function Inspector({ center, embedded, sdk, conversation, client, exchange, data, bot, room, members, tasks, messages, control, mode, change, edit, close,
  detail, setDetail, reply, settings, groups, jumpToMessage }: Props) {
  const { bt, t } = useBotI18n();
  const task = tasks.find(item => item.task_id === detail);
  const prompts = useMemo(() => taskPrompts(messages, conversation), [messages, conversation]);
  const prompt = task && prompts.get(task.task_id);
  const labels = {
    activity: bt('bot.inspector.tabActivity'),
    tasks: bt('bot.inspector.tabTasks'),
    library: bt('bot.inspector.tabLibrary'),
  };
  const [search, setSearch] = useState('');
  const work = tasks.filter(item => !item.control);
  const active = groups.filter(group => group.active);
  const attention = groups.filter(group => group.attention);
  const running = active.filter(group => !group.attention);
  const latest = groups.filter(group => !group.attention && !group.active)
    .sort((a, b) => b.root.updated_at - a.root.updated_at);
  const group = groups.find(g => g.root.task_id === task?.root_task_id);
  const query = search.trim().toLocaleLowerCase();
  const roots = new Set(work.filter(t => [t.objective, t.result, t.workspace, nameFor(t.target, data.bots),
    data.rooms.find(r => 'room:' + r.id === t.conversation_id)?.name]
    .join(' ').toLocaleLowerCase().includes(query)).map(t => t.root_task_id));
  const selected = task?.task_id;
  const back = useRef<HTMLButtonElement>(null);
  const currentTab = useRef<HTMLButtonElement>(null);
  useLayoutEffect(() => {
    if (center) (selected ? back : currentTab).current?.focus({ preventScroll: true });
  }, [selected, center]);
  const descendants = useMemo(() => {
    const byParent = new Map<string, BotTask[]>();
    for (const child of tasks) {
      if (child.control || !child.parent_task_id) continue;
      const items = byParent.get(child.parent_task_id) ?? [];
      items.push(child);
      byParent.set(child.parent_task_id, items);
    }
    return byParent;
  }, [tasks]);
  return <>
    {!center && !embedded && <div className="bot-row bot-inspector-head">
      <Avatar bot={bot} group={!!room} />
      <div className="bot-identity">
        <strong className="bot-cut">{room?.name ?? bot?.name}</strong>
        <span className="bot-cut">{room ? bt('bot.inspector.ledBy') + ' · ' + bot?.name :
          bot?.role || bot?.description || bot?.model || bt('bot.inspector.personalBot')}</span>
      </div>
      <button className="btn ghost sm" onClick={edit}><Settings size={14} />{bt('bot.inspector.manage')}</button>
      <button className="btn ghost icon-only" aria-label={t('common.close')} onClick={close}><X size={16} /></button>
    </div>}
    {!embedded && room && <div className="bot-row bot-members">
      {members.map(member => <span className="pill" key={member.id}>{member.name}</span>)}
    </div>}
    {!embedded && <div className="bot-tabs bot-row">
      {(['activity', 'tasks', 'library'] as const).filter(tab => !center || tab !== 'library').map(tab =>
        <button ref={tab === mode ? currentTab : undefined} aria-pressed={tab === mode} key={tab} onClick={() => change(tab)}>
          {labels[tab]}{tab === 'tasks' && active.length > 0 && <span className="count-badge">{active.length}</span>}
        </button>)}
    </div>}
    <div className="bot-inspector-content" key={selected ?? mode}>
      {task ? <div className="bot-stack">
        <div className="bot-row">
          <button className="btn ghost sm" ref={back} onClick={() => setDetail('')}><ArrowLeft size={14} />{labels[mode]}</button>
          {!task.budget_block && <TaskState task={task} bots={data.bots} />}
        </div>
        {task.parent_task_id && group && <button className="btn ghost sm bot-origin" onClick={() => setDetail(group.root.task_id)}>
          <ArrowLeft size={13} /><span className="bot-cut">{group.root.objective}</span>
        </button>}
        <strong className="bot-text">{task.objective}</strong>
        <TaskSource task={task} data={data} full />
        {task.activity && <small role="status">{{
          tool: bt('bot.inspector.awaitingTool'),
          peer: bt('bot.inspector.awaitingPeer'),
          model: bt('bot.inspector.awaitingModel'),
        }[task.activity]}</small>}
        <ReviewProgress task={task} members={group?.members} bots={data.bots} />
        <ReadEvidence tasks={task.parent_task_id ? [task] : group?.members ?? [task]} bots={data.bots} />
        <RecoveryActions checkpointRevision={prompt?.requirements_revision} control={control} task={task} tasks={tasks} bots={data.bots} settings={settings} reply={reply} />
        <ActionCard key={task.approval_id} task={task} control={control} bots={data.bots} />
        <FileChanges files={task.changes} />
        {ordinaryQuestion(task) && prompt?.payload.text && <p className="bot-text">{prompt.payload.text}</p>}
        {task.progress && isActive(task) && task.state !== 'waiting_input' && <p className="bot-text">{task.progress}</p>}
        {task.steer_receipts?.map(item => <small key={item.steer_id} className="bot-text">
          {bt('bot.inspector.followUp')} {item.revision} · {{
            queued: bt('bot.inspector.steerQueued'),
            accepted: bt('bot.inspector.steerAccepted'),
            rejected: bt('bot.inspector.steerRejected'),
            unknown: bt('bot.inspector.steerUnknown'),
          }[item.status]}
        </small>)}
        {task.state === 'failed' ? <FailureNotice failure={task.failure} />
          : task.result && task.state !== 'unknown' && task.state !== 'waiting_input' && <MarkdownBody text={task.result} variant="compact" allowImages={false} />}
        <div className="bot-row bot-wrap">
          {task.state !== 'cancelling' && task.state !== 'unknown' && !task.budget_block && !task.blocked_tool && !task.workspace_choices?.length &&
            <button className="btn sm" onClick={() => reply(task)}>
              <MessageSquarePlus size={13} />{bt('bot.inspector.followUpAction')}</button>}
          {task.parent_task_id && <button className="btn sm" onClick={e => exchange({ taskId: task.task_id, opener: e.currentTarget })}>
            <MessagesSquare size={13} />{bt('bot.thread.viewExchange')}</button>}
          {task.successor_id && <button className="btn sm" onClick={() => setDetail(task.successor_id!)}>
            {bt('bot.inspector.viewRetry')}</button>}
          {task.retry_of && <button className="btn sm" onClick={() => setDetail(task.retry_of!)}>
            {bt('bot.inspector.viewOriginal')}</button>}
          {isActive(task) && task.state !== 'cancelling' && task.state !== 'unknown' &&
            !(task.state === 'waiting_input' && (task.blocked_tool || task.workspace_choices?.length)) &&
            <CancelAction task={task} control={control} />}
          <button className="btn ghost sm" onClick={() => jumpToMessage(task)}>{bt('bot.inspector.viewInChat')}</button>
        </div>
        {descendants.get(task.task_id)?.map(child => <button key={child.task_id} className="bot-entry bot-row"
          onClick={() => setDetail(child.task_id)}>
          <strong className="bot-cut">{nameFor(child.target, data.bots)}</strong><TaskState task={child} bots={data.bots} /><ChevronRight size={13} />
        </button>)}
        <TaskDetails key={task.task_id} task={task} page={client.page}
          messages={messages.filter(m => m.task_id === task.task_id)} bots={data.bots} />
      </div> : <>
        {mode === 'activity' && <>
          <Section data={data} control={control} prompts={prompts} title={bt('bot.inspector.sectionAttention')} tasks={attention} select={setDetail} />
          <Section data={data} control={control} prompts={prompts} title={bt('bot.inspector.sectionInProgress')} tasks={running} select={setDetail} />
          <Section data={data} control={control} prompts={prompts} title={bt('bot.inspector.sectionRecent')} tasks={latest} select={setDetail} />
          {!center && <Routines sdk={sdk} conversation={conversation} tasks={tasks} data={data}
            inspect={item => setDetail(item.task_id)} refresh={client.refresh} />}
          {!active.length && !attention.length && !latest.length && <div className="bot-empty">
            {bt('bot.inspector.activityEmpty')}
          </div>}
        </>}
        {mode === 'tasks' && <>
          <label className="bot-row bot-search">
            <Search size={15} /><input placeholder={bt('bot.inspector.searchTasks')} type="search"
              value={search} onChange={e => setSearch(e.target.value)} />
          </label>
          <h2 className="bot-row bot-task-count">{bt('bot.inspector.allTasks')} · {roots.size}</h2>
          {groups.filter(g => roots.has(g.root.task_id)).map(({ root: item }) =>
            <TaskNode key={item.task_id} task={item} descendants={descendants} data={data} select={setDetail} />)}
          {!roots.size && <div className="bot-empty">{search ? bt('bot.inspector.noMatchingTasks')
            : bt('bot.inspector.tasksEmpty')}</div>}
          <TaskArchive live={tasks} search={query} jump={jumpToMessage} key={conversation} sdk={sdk} conversation={conversation} bots={data.bots} />
        </>}
        {mode === 'library' && <Library sdk={sdk} conversation={conversation} data={data} tasks={tasks}
          inspect={item => setDetail(item.task_id)} />}
      </>}
    </div>
  </>;
}
