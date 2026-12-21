import { useLayoutEffect, useMemo, useRef, useState } from 'react';
import {
  ArrowLeft, ChevronRight, MessageSquarePlus, MessagesSquare,
  Search, Settings, X,
} from 'lucide-react';

import { MarkdownBody } from '@agistack/ui-primitives';
import { useI18n } from '@agistack/plugin-ui-sdk';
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
import { Avatar, eventNames, useCopy } from './shared';

import type { BotDefinition } from '@agistack/bot-contracts/generated/BotDefinition';
import type { BotEnvelope } from '@agistack/bot-contracts/generated/BotEnvelope';
import type { PluginUiSdk } from '@agistack/plugin-ui-sdk';
import type { BotRoom } from '@agistack/bot-contracts/generated/BotRoom';
import type { BotSnapshot } from '@agistack/bot-contracts/generated/BotSnapshot';
import type { BotTask } from '@agistack/bot-contracts/generated/BotTask';

export type InspectorMode = 'activity' | 'tasks' | 'library';

interface Props {
  center?: boolean;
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

function CancelAction({task,control}: {task: BotTask; control: BotClient['control']}) {
  const copy = useCopy();
  const { working, submit } = useDecision(task, control);
  return <button className="btn danger sm" disabled={working} onClick={() => void submit('cancel')}>
    {copy('取消任务', 'Cancel task')}
  </button>;
}

function TaskNode({ task, descendants, data, select }: {
  task: BotTask; descendants: Map<string, BotTask[]>; data: BotSnapshot; select: (id: string) => void;
}) {
  return <div className="bot-tree">
    <button className="bot-entry" onClick={() => select(task.task_id)}>
      <span className="bot-row">
        <strong className="bot-cut">{task.objective}</strong>
        <TaskState task={task} bots={data.bots}/>
      </span>
      <TaskSource task={task} data={data}/>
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
  const copy = useCopy();
  const { locale } = useI18n();
  const [expanded, setExpanded] = useState(false);
  const {task,bots} = props;
  const recent = props.messages.filter(event => projectedEvent(event,task)).slice(-4);
  return <>
    {!expanded && recent.length > 0 && <ol className="bot-milestones" aria-label={copy('最近动态','Recent activity')}>
      {recent.map(event => {
        const [zh,en] = eventNames[event.type];
        return <li key={event.message_id}>
          <time>{new Date(event.created_at).toLocaleTimeString(locale,{hour:'2-digit',minute:'2-digit'})}</time>
          <span>{event.type === 'task.input_required' ? copy('请求确认','Input requested') : copy(zh,en)}</span>
          <small className="bot-cut">{event.from === 'user' ? copy('你','You') : nameFor(event.from,bots)}</small>
        </li>;
      })}
    </ol>}
    <details onToggle={event => setExpanded(event.currentTarget.open)}>
      <summary>{copy('任务详情','Task details')}</summary>
      {expanded && <>
        <small>{nameFor(task.target, bots)}</small>
        <div className="bot-text"><code>{task.request_id}<br />{task.task_id}</code></div>
        <Activity {...props}/>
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
  const copy = useCopy();
  const { locale } = useI18n();
  const query = '/history?conversation_id=' + encodeURIComponent(task.conversation_id) + '&task_id=' + encodeURIComponent(task.task_id);
  const timeline = useTimeline(messages, page, query);
  return <>
    {timeline.messages.slice().reverse().map(event => {
      if (!projectedEvent(event,task)) return null;
      const [zh, en] = eventNames[event.type];
      const by = event.from === 'user' ? copy('你', 'You') : nameFor(event.from, bots);
      return <section key={event.seq} className="bot-activity">
        <div className="bot-row">
          <strong>{copy(zh, en)}</strong>
          <time>{new Date(event.created_at).toLocaleString(locale)}</time>
        </div>
        <span className="bot-text">
          {by} · {event.payload.text || event.payload.objective || nameFor(event.to, bots)}
        </span>
      </section>;
    })}
    <Older timeline={timeline} />
    {timeline.archived && <button className="btn ghost sm" onClick={() => void timeline.reloadLatest()}>
      {copy('跳到最新消息','Jump to latest')}</button>}
  </>;
}

export function Inspector({ center, sdk, conversation, client, exchange, data, bot, room, members, tasks, messages, control, mode, change, edit, close,
  detail, setDetail, reply, settings, groups, jumpToMessage }: Props) {
  const copy = useCopy();
  const { t } = useI18n();
  const task = tasks.find(item => item.task_id === detail);
  const prompts = useMemo(() => taskPrompts(messages, conversation), [messages,conversation]);
  const prompt = task && prompts.get(task.task_id);
  const labels = { activity: copy('动态', 'Activity'), tasks: copy('任务', 'Tasks'), library: copy('资料库', 'Library') };
  const [search, setSearch] = useState('');
  const work = tasks.filter(item => !item.control);
  const active = groups.filter(group => group.active);
  const attention = groups.filter(group => group.attention);
  const running = active.filter(group => !group.attention);
  const latest = groups.filter(group => !group.attention && !group.active)
    .sort((a,b) => b.root.updated_at-a.root.updated_at);
  const group = groups.find(g => g.root.task_id === task?.root_task_id);
  const query = search.trim().toLocaleLowerCase();
  const roots = new Set(work.filter(t => [t.objective, t.result, t.workspace, nameFor(t.target,data.bots),
    data.rooms.find(r => 'room:' + r.id === t.conversation_id)?.name]
    .join(' ').toLocaleLowerCase().includes(query)).map(t => t.root_task_id));
  const selected = task?.task_id;
  const back = useRef<HTMLButtonElement>(null);
  const currentTab = useRef<HTMLButtonElement>(null);
  useLayoutEffect(() => {
    if (center) (selected ? back : currentTab).current?.focus({preventScroll:true});
  },[selected, center]);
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
    {!center && <div className="bot-row bot-inspector-head">
      <Avatar bot={bot} group={!!room} />
      <div className="bot-identity">
        <strong className="bot-cut">{room?.name ?? bot?.name}</strong>
        <span className="bot-cut">{room ? copy('主持', 'Led by') + ' · ' + bot?.name :
          bot?.role || bot?.description || bot?.model || copy('个人 Bot', 'Personal Bot')}</span>
      </div>
      <button className="btn ghost sm" onClick={edit}><Settings size={14} />{copy('管理', 'Manage')}</button>
      <button className="btn ghost icon-only" aria-label={t('common.close')} onClick={close}><X size={16} /></button>
    </div>}
    {room && <div className="bot-row bot-members">
      {members.map(member => <span className="pill" key={member.id}>{member.name}</span>)}
    </div>}
    <div className="bot-tabs bot-row">
      {(['activity', 'tasks', 'library'] as const).filter(tab => !center || tab !== 'library').map(tab =>
        <button ref={tab === mode ? currentTab : undefined} aria-pressed={tab === mode} key={tab} onClick={() => change(tab)}>
          {labels[tab]}{tab === 'tasks' && active.length > 0 && <span className="count-badge">{active.length}</span>}
        </button>)}
    </div>
    <div className="bot-inspector-content" key={selected ?? mode}>
      {task ? <div className="bot-stack">
        <div className="bot-row">
          <button className="btn ghost sm" ref={back} onClick={() => setDetail('')}><ArrowLeft size={14} />{labels[mode]}</button>
          {!task.budget_block && <TaskState task={task} bots={data.bots}/>}
        </div>
        {task.parent_task_id && group && <button className="btn ghost sm bot-origin" onClick={() => setDetail(group.root.task_id)}>
          <ArrowLeft size={13}/><span className="bot-cut">{group.root.objective}</span>
        </button>}
        <strong className="bot-text">{task.objective}</strong>
        <TaskSource task={task} data={data} full/>
        {task.activity && <small role="status">{{
          tool: copy('等待工具结果', 'Awaiting tool result'),
          peer: copy('等待执行者回复', 'Awaiting agent response'),
          model: copy('等待模型回复', 'Awaiting model response'),
        }[task.activity]}</small>}
        <ReviewProgress task={task} members={group?.members} bots={data.bots}/>
        <ReadEvidence tasks={task.parent_task_id ? [task] : group?.members ?? [task]} bots={data.bots}/>
        <RecoveryActions checkpointRevision={prompt?.requirements_revision} control={control} task={task} tasks={tasks} bots={data.bots} settings={settings} reply={reply}/>
        <ActionCard key={task.approval_id} task={task} control={control} bots={data.bots} />
        <FileChanges files={task.changes} />
        {ordinaryQuestion(task) && prompt?.payload.text && <p className="bot-text">{prompt.payload.text}</p>}
        {task.progress && isActive(task) && task.state !== 'waiting_input' && <p className="bot-text">{task.progress}</p>}
        {task.steer_receipts?.map(item => <small key={item.steer_id} className="bot-text">
          {copy('补充要求', 'Follow-up')} {item.revision} · {{
            queued: copy('等待执行者确认', 'Awaiting receipt'),
            accepted: copy('执行者已收件，待验收', 'Received by agent, subject to review'),
            rejected: copy('未能送达', 'Not delivered'),
            unknown: copy('收件情况待核实', 'Receipt unconfirmed'),
          }[item.status]}
        </small>)}
        {task.failure && task.state === 'failed' ? <FailureNotice failure={task.failure} fallback={task.result} />
          : task.result && task.state !== 'unknown' && task.state !== 'waiting_input' && <MarkdownBody text={task.result} variant="compact" allowImages={false} />}
        <div className="bot-row bot-wrap">
          {task.state !== 'cancelling' && task.state !== 'unknown' && !task.budget_block && !task.blocked_tool && !task.workspace_choices?.length &&
          <button className="btn sm" onClick={() => reply(task)}>
            <MessageSquarePlus size={13} />{copy('补充要求', 'Follow up')}</button>}
          {task.parent_task_id && <button className="btn sm" onClick={e => exchange({taskId:task.task_id,opener:e.currentTarget})}>
            <MessagesSquare size={13} />{copy('查看交流', 'View exchange')}</button>}
          {task.successor_id && <button className="btn sm" onClick={() => setDetail(task.successor_id!)}>
            {copy('查看重试任务','View retry')}</button>}
          {task.retry_of && <button className="btn sm" onClick={() => setDetail(task.retry_of!)}>
            {copy('查看原任务','View original request')}</button>}
          {isActive(task) && task.state !== 'cancelling' && task.state !== 'unknown' &&
            !(task.state === 'waiting_input' && (task.blocked_tool || task.workspace_choices?.length)) &&
            <CancelAction task={task} control={control}/>}
          <button className="btn ghost sm" onClick={() => jumpToMessage(task)}>{copy('查看对话', 'View in chat')}</button>
        </div>
        {descendants.get(task.task_id)?.map(child => <button key={child.task_id} className="bot-entry bot-row"
          onClick={() => setDetail(child.task_id)}>
          <strong className="bot-cut">{nameFor(child.target,data.bots)}</strong><TaskState task={child} bots={data.bots}/><ChevronRight size={13}/>
        </button>)}
        <TaskDetails key={task.task_id} task={task} page={client.page}
          messages={messages.filter(m => m.task_id === task.task_id)} bots={data.bots}/>
      </div> : <>
        {mode === 'activity' && <>
          <Section data={data} control={control} prompts={prompts} title={copy('需要你处理', 'Needs attention')} tasks={attention} select={setDetail} />
          <Section data={data} control={control} prompts={prompts} title={copy('正在进行', 'In progress')} tasks={running} select={setDetail} />
          <Section data={data} control={control} prompts={prompts} title={copy('近期结束', 'Recently finished')} tasks={latest} select={setDetail} />
          {!center && <Routines sdk={sdk} conversation={conversation} tasks={tasks} data={data}
            inspect={item => setDetail(item.task_id)} refresh={client.refresh} />}
          {!active.length && !attention.length && !latest.length && <div className="bot-empty">
            {copy('工作进展和待处理事项会出现在这里。', 'Work in progress and requests for your attention will appear here.')}
          </div>}
        </>}
        {mode === 'tasks' && <>
          <label className="bot-row bot-search">
            <Search size={15} /><input placeholder={copy('搜索任务或执行者', 'Search tasks or assignees')} type="search"
              value={search} onChange={e => setSearch(e.target.value)} />
          </label>
          <h2 className="bot-row bot-task-count">{copy('全部任务','All tasks')} · {roots.size}</h2>
          {groups.filter(g => roots.has(g.root.task_id)).map(({root:item}) =>
            <TaskNode key={item.task_id} task={item} descendants={descendants} data={data} select={setDetail} />)}
          {!roots.size && <div className="bot-empty">{search ? copy('没有匹配的任务', 'No matching tasks')
            : copy('开始对话后，可在这里跟踪进度。', 'Start a conversation to track progress here.')}</div>}
          <TaskArchive live={tasks} search={query} jump={jumpToMessage} key={conversation} sdk={sdk} conversation={conversation} bots={data.bots} />
        </>}
        {mode === 'library' && <Library sdk={sdk} conversation={conversation} data={data} tasks={tasks}
          inspect={item => setDetail(item.task_id)} />}
      </>}
    </div>
  </>;
}
