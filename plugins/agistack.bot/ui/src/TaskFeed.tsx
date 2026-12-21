import { useState } from 'react';
import { useI18n } from '@agistack/plugin-ui-sdk';
import { CalendarClock, ChevronRight, CircleCheck } from 'lucide-react';

import { inChat, nameFor, type BotClient } from './client';
import { contextBlocked } from './budget';
import { StateLabel, useCopy, workspaceLabel } from './shared';
import { writePreview } from './ActionCard';
import { failureSummary } from './FailureNotice';
import type { RequestGroup } from './requests';
import type { BotDefinition } from '@agistack/bot-contracts/generated/BotDefinition';
import type { BotEnvelope } from '@agistack/bot-contracts/generated/BotEnvelope';
import type { BotSnapshot } from '@agistack/bot-contracts/generated/BotSnapshot';
import type { BotTask } from '@agistack/bot-contracts/generated/BotTask';

export function ordinaryQuestion(task: BotTask) {
  return task.state === 'waiting_input' && !task.pending_control && !task.budget_block &&
    !task.blocked_tool && !task.workspace_choices?.length && !task.pending_reviews?.length;
}

export function taskPrompts(messages: BotEnvelope[], conversation: string) {
  const byTask = new Map<string,BotEnvelope>();
  for (const event of messages) {
    if (event.type !== 'task.input_required' || (conversation && event.conversation_id !== conversation)) continue;
    if (event.to !== 'user' || event.audience === 'agent' || !inChat(event)) byTask.delete(event.task_id);
    else byTask.set(event.task_id,event);
  }
  return byTask;
}

export function TaskState({ task, bots, checkpoint }: {task: BotTask; bots: BotDefinition[]; checkpoint?: BotEnvelope}) {
  const copy = useCopy();
  if (task.state === 'waiting_input' && !task.budget_block) {
    if (task.blocked_tool) return <span className="pill warn">{copy('权限待校验','Check permissions')}</span>;
    if (task.workspace_choices?.length) return <span className="pill warn">{copy('待选工作区','Choose workspace')}</span>;
    if (task.pending_control) return <span className="pill warn">{copy('请选择任务','Choose a task')}</span>;
    if (task.pending_reviews?.length) return <span className="pill warn">{copy('还需复核','Review needed')}</span>;
  }
  if (!task.budget_block || task.state !== 'waiting_input') return <StateLabel state={task.state} />;
  const bot = bots.find(item => item.id === task.bot_id);
  const blocked = contextBlocked(task.budget_block,bot,task.requirements_revision,checkpoint?.requirements_revision);
  return <span className="pill warn">{!bot || bot.disabled ? copy('Bot 不可用','Bot unavailable')
    : blocked ? copy('上下文受限','Context limit') : copy('可继续','Ready to resume')}</span>;
}

export function TaskSource({task,data,full}: {task: BotTask; data: BotSnapshot; full?: boolean}) {
  const copy = useCopy();
  const room = data.rooms.find(r => 'room:' + r.id === task.conversation_id);
  const origin = room?.name || nameFor(task.conversation_id,data.bots);
  const actor = nameFor(task.target,data.bots);
  const folder = task.workspace;
  const shortName = folder?.split(/[\\/]/).filter(Boolean).at(-1) || folder;
  const parts = [origin, actor, folder && workspaceLabel(full ? folder : shortName || folder,copy)];
  if (task.routine_id) parts.push(copy('例行任务','Routine'));
  return <small className={full ? 'bot-text' : 'bot-cut'} title={folder}>
    {[...new Set(parts.filter(Boolean))].join(' · ')}
  </small>;
}

function ReadActivity({task,reads,control}: {
  task: BotTask; reads: BotSnapshot['activity_reads']; control: BotClient['control'];
}) {
  const copy = useCopy();
  const [busy,setBusy] = useState(false);
  if (!reads || task.revision == null) return null;
  if (reads[task.task_id] === task.revision) return <small className="bot-row"><CircleCheck size={12}/>{copy('已读','Read')}</small>;
  return <button className="btn ghost sm" disabled={busy} onClick={async () => {
    setBusy(true);
    try {
      await control({action:'read_activity',task_id:task.task_id,expected_revision:task.revision});
    } finally { setBusy(false); }
  }}>{copy('标为已读','Mark as read')}</button>;
}

interface FeedProps {
  prompts: Map<string,BotEnvelope>;
  title: string;
  tasks: RequestGroup[];
  data: BotSnapshot;
  control: BotClient['control'];
  select: (id: string) => void;
}

// An activity row is a button. Keep formatting and interactive links in the detail view.
function resultPreview(result: string) {
  const line = result.trimStart().split(/\r?\n/, 1)[0] ?? '';
  return line.replace(/^#{1,6}\s+/, '').replace(/\*\*([^*]+)\*\*/g, '$1').replace(/`([^`]+)`/g, '$1');
}

export function Section({title,tasks,data,select,prompts,control}: FeedProps) {
  const copy = useCopy();
  const {locale} = useI18n();
  const [limit, setLimit] = useState(5);
  if (!tasks.length) return null;
  return <section className="bot-section">
    <h2 className="bot-row">{title}<span>{tasks.length}</span></h2>
    {tasks.slice(0,limit).map(({root,primary:task,members,attention}) => {
      const prompt = prompts.get(task.task_id);
      const question = ordinaryQuestion(task) ? prompt?.payload.text.trim() : undefined;
      const write = writePreview(task);
      const summary = task.state === 'waiting_input'
        ? task.workspace_choices?.length ? copy('请选择本次任务使用的项目。','Choose the project for this task.')
          : task.blocked_tool && task.failure?.effect === 'none'
            ? copy('本次操作尚未执行。请检查权限。','This operation has not run. Check permissions.') : question
        : write ? copy('写入文件','Write file') + ' · ' + write.path
        : task.state === 'failed' && task.failure ? failureSummary(task.failure, task.result, copy)
        : task.state === 'completed' && task.result ? resultPreview(task.result)
        : task.result || task.progress;
      const time = new Date(task.updated_at);
      return <article className={attention ? 'bot-feed bot-feed-attention' : 'bot-feed'} key={root.task_id}>
        <div className="bot-row bot-feed-meta">
          <time dateTime={time.toISOString()}>{time.toLocaleString(locale,{month:'short',day:'numeric',hour:'2-digit',minute:'2-digit'})}</time>
          <ReadActivity key={task.revision} control={control} reads={data.activity_reads} task={task}/>
        </div>
        <button className="bot-entry" onClick={() => select(task.task_id)}>
          <span className="bot-row">
            {root.routine_id && <CalendarClock size={14} />}
            <strong className={attention ? 'bot-question' : 'bot-cut'}>{root.objective}</strong>
            <ChevronRight size={13} />
          </span>
          <TaskSource task={task} data={data}/>
          <span className="bot-row bot-wrap">
            {!question && <TaskState task={task} bots={data.bots} checkpoint={prompt}/>}
            {members.length > 1 && <small>{members.length-1} {copy('项协作','delegated')}</small>}
            {task.blocked_tool && <code>{task.blocked_tool}</code>}
          </span>
          {summary && summary !== root.objective && <span className={question ? 'bot-question' : 'bot-cut'}>{summary}</span>}
          {attention && <span className="bot-open-task">{task.workspace_choices?.length
            ? copy('选择项目','Choose project') : copy('查看任务','View task')}</span>}
        </button>
      </article>;
    })}
    {tasks.length > limit && <button className="btn ghost sm" onClick={() => setLimit(n => n + 10)}>
      {copy('显示更多', 'Show more')}</button>}
  </section>;
}
