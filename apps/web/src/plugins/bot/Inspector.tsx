import { useMemo, useState } from 'react';
import {
  ArrowLeft, CalendarClock, ChevronRight, MessageSquarePlus, MessagesSquare,
  RotateCcw, Search, Settings, X,
} from 'lucide-react';

import { MarkdownBody } from '@/components/MarkdownBody';
import { useI18n } from '@/i18n/localeRuntime';
import { isActive, nameFor, type BotClient } from './client';
import { FailureNotice } from './FailureNotice';
import { ActionCard } from './ActionCard';
import { FileChanges } from './FileChanges';
import { Routines } from './Routines';
import { Library } from './Library';
import { Older } from './ThreadRows';
import { useTimeline } from './timeline';
import { Avatar, StateLabel, eventNames, useCopy } from './shared';

import type { BotDefinition } from '@/generated/BotDefinition';
import type { BotEnvelope } from '@/generated/BotEnvelope';
import type { PluginUiSdk } from '@/host/PluginUiSdk';
import type { BotRoom } from '@/generated/BotRoom';
import type { BotSnapshot } from '@/generated/BotSnapshot';
import type { BotTask } from '@/generated/BotTask';

export type InspectorMode = 'activity' | 'tasks' | 'library';

interface Props {
  sdk: PluginUiSdk;
  conversation: string;
  client: BotClient;
  exchange: (id: string) => void;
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

function TaskNode({ task, descendants, bots, select }: {
  task: BotTask; descendants: Map<string, BotTask[]>; bots: BotDefinition[]; select: (id: string) => void;
}) {
  return <div className="bot-tree">
    <button className="bot-entry" onClick={() => select(task.task_id)}>
      <span className="bot-row">
        <strong className="bot-cut">{nameFor(task.target, bots)}</strong>
        <StateLabel state={task.state} />
      </span>
      <span className="bot-cut">{task.objective}</span>
    </button>
    {descendants.get(task.task_id)?.map(child =>
      <TaskNode key={child.task_id} task={child} descendants={descendants} bots={bots} select={select} />)}
  </div>;
}

function Activity({ messages, bots, task, page }: {
  messages: BotEnvelope[]; bots: BotDefinition[]; task: BotTask; page: BotClient['page'];
}) {
  const copy = useCopy();
  const { locale } = useI18n();
  const query = '/history?conversation_id=' + encodeURIComponent(task.conversation_id) + '&task_id=' + encodeURIComponent(task.task_id);
  const timeline = useTimeline(messages, page, query);
  return <>
    {timeline.messages.slice().reverse().map(event => {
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
  </>;
}

function Section({ title, tasks, bots, select }: {
  title: string; tasks: BotTask[]; bots: BotDefinition[]; select: (id: string) => void;
}) {
  const copy = useCopy();
  const [limit, setLimit] = useState(5);
  if (!tasks.length) return null;
  return <section className="bot-section">
    <h2 className="bot-row">{title}<span>{tasks.length}</span></h2>
    {tasks.slice(0, limit).map(task => <button className="bot-entry" key={task.task_id} onClick={() => select(task.task_id)}>
      <span className="bot-row">
        {task.routine_id && <CalendarClock size={14} />}
        <strong className="bot-cut">{task.objective}</strong>
        <ChevronRight size={13} />
      </span>
      <span className="bot-row">
        <StateLabel state={task.state} />
        <span className="bot-cut">{nameFor(task.target, bots)}</span>
      </span>
      {!!(task.progress || task.result) && <span className="bot-cut">{task.result || task.progress}</span>}
    </button>)}
    {tasks.length > limit && <button className="btn ghost sm" onClick={() => setLimit(n => n + 10)}>
      {copy('显示更多', 'Show more')}</button>}
  </section>;
}

export function Inspector({ sdk, conversation, client, exchange, data, bot, room, members, tasks, messages, control, mode, change, edit, close,
  detail, setDetail, reply }: Props) {
  const copy = useCopy();
  const { t } = useI18n();
  const task = tasks.find(item => item.task_id === detail);
  const labels = { activity: copy('动态', 'Activity'), tasks: copy('任务', 'Tasks'), library: copy('资料库', 'Library') };
  const [search, setSearch] = useState('');
  const work = tasks.filter(item => !item.control);
  const active = work.filter(isActive);
  const attention = work.filter(t => !t.tracking_stopped && !t.successor_id && ['waiting_approval', 'waiting_input', 'unknown', 'failed'].includes(t.state));
  const running = active.filter(t => !attention.includes(t));
  const latest = work.filter(t => t.state === 'completed' && !t.parent_task_id)
    .sort((a, b) => b.updated_at - a.updated_at).slice(0, 5);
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
  function jumpToMessage(item: BotTask) {
    const row = Array.from(document.querySelectorAll<HTMLElement>('.bot-thread [data-bot-task]'))
      .find(el => el.dataset.botTask === item.task_id);
    if (!row) {
      exchange(item.task_id);
      return;
    }
    row.scrollIntoView({ block: 'center' });
    if (window.innerWidth < 900) close();
  }
  return <>
    <div className="bot-row bot-inspector-head">
      <Avatar bot={bot} group={!!room} />
      <div className="bot-identity">
        <strong className="bot-cut">{room?.name ?? bot?.name}</strong>
        <span className="bot-cut">{room ? copy('主持', 'Led by') + ' · ' + bot?.name :
          bot?.role || bot?.description || bot?.model || copy('个人 Bot', 'Personal Bot')}</span>
      </div>
      <button className="btn ghost sm" onClick={edit}><Settings size={14} />{copy('管理', 'Manage')}</button>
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
          <StateLabel state={task.state} />
        </div>
        <strong className="bot-text">{task.objective}</strong>
        <small>{nameFor(task.target, data.bots)} · {task.tokens} tokens</small>
        <ActionCard key={task.approval_id} task={task} control={control} bots={data.bots} />
        <FileChanges files={task.changes} />
        {task.progress && isActive(task) && <p className="bot-text">{task.progress}</p>}
        {task.failure && task.state === 'failed' ? <FailureNotice failure={task.failure} fallback={task.result} />
          : task.result && task.state !== 'unknown' && <MarkdownBody text={task.result} variant="compact" allowImages={false} />}
        <div className="bot-row bot-wrap">
          {task.state !== 'cancelling' && task.state !== 'unknown' && <button className="btn sm" onClick={() => reply(task)}>
            <MessageSquarePlus size={13} />{copy('补充要求', 'Follow up')}</button>}
          {task.parent_task_id && <button className="btn sm" onClick={() => exchange(task.task_id)}>
            <MessagesSquare size={13} />{copy('查看交流', 'View exchange')}</button>}
          {task.successor_id && <button className="btn sm" onClick={() => setDetail(task.successor_id!)}>
            {copy('查看重试任务','View retry')}</button>}
          {task.state === 'failed' && !task.parent_task_id && !task.successor_id && <button className="btn sm"
            onClick={() => {
              if (!window.confirm(copy('重新执行可能产生模型费用或再次修改文件。请确认已经核对之前的操作。','Retrying may incur model charges or repeat changes. Confirm that you checked previous effects.'))) return;
              void control({task_id: task.task_id, expected_revision:task.revision, action: 'retry'}).then(ok => { if (ok) change('tasks'); });
            }}>
            <RotateCcw size={13} />{copy('重试', 'Retry')}</button>}
          {isActive(task) && task.state !== 'cancelling' && task.state !== 'unknown' && <button className="btn danger sm"
            onClick={() => void control({ task_id: task.task_id, expected_revision:task.revision, action: 'cancel' })}>{copy('取消任务', 'Cancel task')}</button>}
          <button className="btn ghost sm" onClick={() => jumpToMessage(task)}>{copy('查看对话', 'View in chat')}</button>
        </div>
        <details><summary>{copy('任务详情', 'Task details')}</summary>
          <code className="bot-text">{task.request_id}<br />{task.task_id}</code>
        </details>
        <Activity key={task.task_id} task={task} page={client.page} messages={messages.filter(m => m.task_id === task.task_id)} bots={data.bots} />
      </div> : <>
        {mode === 'activity' && <>
          <Section title={copy('需要你处理', 'Needs attention')} tasks={attention} bots={data.bots} select={setDetail} />
          <Section title={copy('正在进行', 'In progress')} tasks={running} bots={data.bots} select={setDetail} />
          <Routines sdk={sdk} conversation={conversation} tasks={tasks} data={data}
            inspect={item => setDetail(item.task_id)} refresh={client.refresh} />
          <Section title={copy('近期交付', 'Recent results')} tasks={latest} bots={data.bots} select={setDetail} />
          {!active.length && !attention.length && !latest.length && <div className="bot-empty">
            {copy('工作进展和待处理事项会出现在这里。', 'Work in progress and requests for your attention will appear here.')}
          </div>}
        </>}
        {mode === 'tasks' && <>
          <label className="bot-row bot-search">
            <Search size={15} /><input placeholder={copy('搜索任务或执行者', 'Search tasks or assignees')} type="search"
              value={search} onChange={e => setSearch(e.target.value)} />
          </label>
          {work.filter(x => !x.parent_task_id && roots.has(x.task_id)).map(item =>
            <TaskNode key={item.task_id} task={item} descendants={descendants} bots={data.bots} select={setDetail} />)}
          {!roots.size && <div className="bot-empty">{search ? copy('没有匹配的任务', 'No matching tasks')
            : copy('开始对话后，可在这里跟踪进度。', 'Start a conversation to track progress here.')}</div>}
        </>}
        {mode === 'library' && <Library sdk={sdk} conversation={conversation} data={data} tasks={tasks}
          inspect={item => setDetail(item.task_id)} />}
      </>}
    </div>
  </>;
}
