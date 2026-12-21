import { useMemo, useState } from 'react';
import {
  ArrowLeft, CalendarClock, ChevronRight, MessageSquarePlus, MessagesSquare,
  Search, Settings, X,
} from 'lucide-react';

import { MarkdownBody } from '@agistack/ui-primitives';
import { inChat, isActive, nameFor, type BotClient } from './client';
import { FailureNotice } from './FailureNotice';
import { RecoveryActions } from './RecoveryActions';
import { checkpointHintKeys, contextBlocked, legacyCheckpointNotice } from './budget';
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
import { eventKey, useBotI18n } from './i18n';
import { Avatar, StateLabel } from './shared';

import type { BotDefinition } from '@agistack/bot-contracts/generated/BotDefinition';
import type { BotEnvelope } from '@agistack/bot-contracts/generated/BotEnvelope';
import type { PluginUiSdk } from '@agistack/plugin-ui-sdk';
import type { BotRoom } from '@agistack/bot-contracts/generated/BotRoom';
import type { BotSnapshot } from '@agistack/bot-contracts/generated/BotSnapshot';
import type { BotTask } from '@agistack/bot-contracts/generated/BotTask';

export type InspectorMode = 'activity' | 'tasks' | 'library';

interface Props {
  sdk: PluginUiSdk;
  conversation: string;
  client: BotClient;
  exchange: OpenExchange;
  settings: (bot: BotDefinition) => void;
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
  const { working, submit } = useDecision(task, control);
  return <button className="btn danger sm" disabled={working} onClick={() => void submit('cancel')}>
    {bt('bot.inspector.cancelTask')}
  </button>;
}

function ordinaryQuestion(task: BotTask) {
  return task.state === 'waiting_input' && !task.pending_control && !task.budget_block && !task.pending_reviews?.length;
}

function TaskState({ task, bots, checkpoint }: { task: BotTask; bots: BotDefinition[]; checkpoint?: BotEnvelope }) {
  const { bt } = useBotI18n();
  if (task.state === 'waiting_input' && !task.budget_block) {
    if (task.pending_control) return <span className="pill warn">{bt('bot.inspector.chooseTask')}</span>;
    if (task.pending_reviews?.length) return <span className="pill warn">{bt('bot.inspector.reviewNeeded')}</span>;
  }
  if (!task.budget_block || task.state !== 'waiting_input') return <StateLabel state={task.state} />;
  const bot = bots.find(item => item.id === task.bot_id);
  const blocked = contextBlocked(task.budget_block, bot, task.requirements_revision, checkpoint?.requirements_revision);
  return <span className="pill warn">{!bot || bot.disabled ? bt('bot.inspector.botUnavailable')
    : blocked ? bt('bot.inspector.contextLimit') : bt('bot.inspector.readyToResume')}</span>;
}

function TaskNode({ task, descendants, bots, select }: {
  task: BotTask; descendants: Map<string, BotTask[]>; bots: BotDefinition[]; select: (id: string) => void;
}) {
  return <div className="bot-tree">
    <button className="bot-entry" onClick={() => select(task.task_id)}>
      <span className="bot-row">
        <strong className="bot-cut">{nameFor(task.target, bots)}</strong>
        <TaskState task={task} bots={bots} />
      </span>
      <span className="bot-cut">{task.objective}</span>
    </button>
    {descendants.get(task.task_id)?.map(child =>
      <TaskNode key={child.task_id} task={child} descendants={descendants} bots={bots} select={select} />)}
  </div>;
}

interface ActivityProps {
  messages: BotEnvelope[];
  bots: BotDefinition[];
  task: BotTask;
  page: BotClient['page'];
}

function TaskDetails(props: ActivityProps) {
  const { bt } = useBotI18n();
  const [expanded, setExpanded] = useState(false);
  const { task, bots } = props;
  return <details onToggle={event => setExpanded(event.currentTarget.open)}>
    <summary>{bt('bot.inspector.taskDetails')}</summary>
    {expanded && <>
      <small>{nameFor(task.target, bots)}</small>
      <div className="bot-text"><code>{task.request_id}<br />{task.task_id}</code></div>
      <Activity {...props} />
    </>}
  </details>;
}

function Activity({ messages, bots, task, page }: ActivityProps) {
  const { bt, locale } = useBotI18n();
  const query = '/history?conversation_id=' + encodeURIComponent(task.conversation_id) + '&task_id=' + encodeURIComponent(task.task_id);
  const timeline = useTimeline(messages, page, query);
  return <>
    {timeline.messages.slice().reverse().map(event => {
      if (legacyCheckpointNotice(event)) return null;
      const by = event.from === 'user' ? bt('bot.common.you') : nameFor(event.from, bots);
      return <section key={event.seq} className="bot-activity">
        <div className="bot-row">
          <strong>{bt(eventKey(event.type))}</strong>
          <time>{new Date(event.created_at).toLocaleString(locale)}</time>
        </div>
        <span className="bot-text">
          {by} · {event.payload.text || event.payload.objective || nameFor(event.to, bots)}
        </span>
      </section>;
    })}
    <Older timeline={timeline} />
    {timeline.archived && <button className="btn ghost sm" onClick={() => void timeline.reloadLatest()}>
      {bt('bot.conversation.jumpToLatest')}</button>}
  </>;
}

function Section({ title, tasks, bots, select, prompts }: {
  prompts: Map<string, BotEnvelope>;
  title: string; tasks: RequestGroup[]; bots: BotDefinition[]; select: (id: string) => void;
}) {
  const { bt } = useBotI18n();
  const [limit, setLimit] = useState(5);
  if (!tasks.length) return null;
  return <section className="bot-section">
    <h2 className="bot-row">{title}<span>{tasks.length}</span></h2>
    {tasks.slice(0, limit).map(({ root, primary: task, members }) => {
      const prompt = prompts.get(task.task_id);
      const question = ordinaryQuestion(task) ? prompt?.payload.text.trim() : undefined;
      const summary = task.state === 'waiting_input' ? question
        : task.state === 'failed' && task.failure?.code === 'BUDGET_EXHAUSTED'
          ? bt(checkpointHintKeys.BUDGET_EXHAUSTED) : task.result || task.progress;
      return <button className="bot-entry" key={root.task_id} onClick={() => select(task.task_id)}>
        <span className="bot-row">
          {root.routine_id && <CalendarClock size={14} />}
          <strong className="bot-cut">{root.objective}</strong>
          <ChevronRight size={13} />
        </span>
        {(!question || members.length > 1) && <span className="bot-row">
          {task.state !== 'completed' && !question && <TaskState task={task} bots={bots} checkpoint={prompt} />}
          <span className="bot-cut">{nameFor(task.target, bots)}</span>
          {members.length > 1 && <small>{members.length - 1} {bt('bot.inspector.delegated')}</small>}
        </span>}
        {summary && summary !== root.objective && <span className={question ? 'bot-question' : 'bot-cut'}>{summary}</span>}
      </button>;
    })}
    {tasks.length > limit && <button className="btn ghost sm" onClick={() => setLimit(n => n + 10)}>
      {bt('bot.inspector.showMore')}</button>}
  </section>;
}

export function Inspector({ sdk, conversation, client, exchange, data, bot, room, members, tasks, messages, control, mode, change, edit, close,
  detail, setDetail, reply, settings, groups, jumpToMessage }: Props) {
  const { bt, t } = useBotI18n();
  const task = tasks.find(item => item.task_id === detail);
  const prompts = useMemo(() => {
    const byTask = new Map<string, BotEnvelope>();
    for (const event of messages) {
      if (event.type !== 'task.input_required' || event.conversation_id !== conversation) continue;
      if (event.to !== 'user' || event.audience === 'agent' || !inChat(event)) byTask.delete(event.task_id);
      else byTask.set(event.task_id, event);
    }
    return byTask;
  }, [messages, conversation]);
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
  const latest = groups.filter(group => !group.attention && group.root.state === 'completed')
    .sort((a, b) => b.root.updated_at - a.root.updated_at).slice(0, 5);
  const group = groups.find(g => g.root.task_id === task?.root_task_id);
  const roots = new Set(work.filter(t => [t.objective, t.result, nameFor(t.target, data.bots)]
    .join(' ').toLocaleLowerCase().includes(search.trim().toLocaleLowerCase())).map(t => t.root_task_id));
  const selected = task?.task_id;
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
    <div className="bot-row bot-inspector-head">
      <Avatar bot={bot} group={!!room} />
      <div className="bot-identity">
        <strong className="bot-cut">{room?.name ?? bot?.name}</strong>
        <span className="bot-cut">{room ? bt('bot.inspector.ledBy') + ' · ' + bot?.name :
          bot?.role || bot?.description || bot?.model || bt('bot.inspector.personalBot')}</span>
      </div>
      <button className="btn ghost sm" onClick={edit}><Settings size={14} />{bt('bot.inspector.manage')}</button>
      <button className="btn ghost icon-only" aria-label={t('common.close')} onClick={close}><X size={16} /></button>
    </div>
    {room && <div className="bot-row bot-members">
      {members.map(member => <span className="pill" key={member.id}>{member.name}</span>)}
    </div>}
    <div className="bot-tabs bot-row">
      {(['activity', 'tasks', 'library'] as const).map(tab =>
        <button aria-pressed={tab === mode} key={tab} onClick={() => change(tab)}>
          {labels[tab]}{tab === 'tasks' && active.length > 0 && <span className="count-badge">{active.length}</span>}
        </button>)}
    </div>
    <div className="bot-inspector-content" key={selected ?? mode}>
      {task ? <div className="bot-stack">
        <div className="bot-row">
          <button className="btn ghost sm" onClick={() => setDetail('')}><ArrowLeft size={14} />{labels[mode]}</button>
          {!task.budget_block && <TaskState task={task} bots={data.bots} />}
        </div>
        {task.parent_task_id && group && <button className="btn ghost sm bot-origin" onClick={() => setDetail(group.root.task_id)}>
          <ArrowLeft size={13} /><span className="bot-cut">{group.root.objective}</span>
        </button>}
        <strong className="bot-text">{task.objective}</strong>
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
        {task.failure && task.state === 'failed' ? <FailureNotice failure={task.failure} fallback={task.result} />
          : task.result && task.state !== 'unknown' && task.state !== 'waiting_input' && <MarkdownBody text={task.result} variant="compact" allowImages={false} />}
        <div className="bot-row bot-wrap">
          {task.state !== 'cancelling' && task.state !== 'unknown' && !task.budget_block && <button className="btn sm" onClick={() => reply(task)}>
            <MessageSquarePlus size={13} />{bt('bot.inspector.followUpAction')}</button>}
          {task.parent_task_id && <button className="btn sm" onClick={e => exchange({ taskId: task.task_id, opener: e.currentTarget })}>
            <MessagesSquare size={13} />{bt('bot.thread.viewExchange')}</button>}
          {task.successor_id && <button className="btn sm" onClick={() => setDetail(task.successor_id!)}>
            {bt('bot.inspector.viewRetry')}</button>}
          {task.retry_of && <button className="btn sm" onClick={() => setDetail(task.retry_of!)}>
            {bt('bot.inspector.viewOriginal')}</button>}
          {isActive(task) && task.state !== 'cancelling' && task.state !== 'unknown' &&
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
          <Section prompts={prompts} title={bt('bot.inspector.sectionAttention')} tasks={attention} bots={data.bots} select={setDetail} />
          <Section prompts={prompts} title={bt('bot.inspector.sectionInProgress')} tasks={running} bots={data.bots} select={setDetail} />
          <Section prompts={prompts} title={bt('bot.inspector.sectionRecent')} tasks={latest} bots={data.bots} select={setDetail} />
          <Routines sdk={sdk} conversation={conversation} tasks={tasks} data={data}
            inspect={item => setDetail(item.task_id)} refresh={client.refresh} />
          {!active.length && !attention.length && !latest.length && <div className="bot-empty">
            {bt('bot.inspector.activityEmpty')}
          </div>}
        </>}
        {mode === 'tasks' && <>
          <label className="bot-row bot-search">
            <Search size={15} /><input placeholder={bt('bot.inspector.searchTasks')} type="search"
              value={search} onChange={e => setSearch(e.target.value)} />
          </label>
          {work.filter(x => !x.parent_task_id && roots.has(x.task_id)).map(item =>
            <TaskNode key={item.task_id} task={item} descendants={descendants} bots={data.bots} select={setDetail} />)}
          {!roots.size && <div className="bot-empty">{search ? bt('bot.inspector.noMatchingTasks')
            : bt('bot.inspector.tasksEmpty')}</div>}
          <TaskArchive key={conversation} sdk={sdk} conversation={conversation} bots={data.bots} />
        </>}
        {mode === 'library' && <Library sdk={sdk} conversation={conversation} data={data} tasks={tasks}
          inspect={item => setDetail(item.task_id)} />}
      </>}
    </div>
  </>;
}
