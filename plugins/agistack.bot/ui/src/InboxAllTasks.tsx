import { useMemo, useState, type JSX } from 'react';
import { ArrowLeft, ChevronRight, MessageSquarePlus, MessagesSquare } from 'lucide-react';
import { MarkdownBody } from '@agistack/ui-primitives';

import { ActionCard } from './ActionCard';
import { useDecision } from './ActionSessions';
import { legacyCheckpointNotice } from './budget';
import { isActive, nameFor, type BotClient } from './client';
import { ReadEvidence, ReviewProgress } from './Evidence';
import type { OpenExchange } from './Exchange';
import { FailureNotice } from './FailureNotice';
import { FileChanges } from './FileChanges';
import { eventKey, useBotI18n } from './i18n';
import { RecoveryActions } from './RecoveryActions';
import { groupRequests } from './requests';
import { TaskArchive } from './TaskArchive';
import { TaskSource, TaskState, ordinaryQuestion, taskPrompts } from './TaskFeed';
import { Older } from './ThreadRows';
import { useTimeline } from './timeline';
import { SearchInput } from './ui/Controls';

import type { BotDefinition } from '@agistack/bot-contracts/generated/BotDefinition';
import type { BotEnvelope } from '@agistack/bot-contracts/generated/BotEnvelope';
import type { BotSnapshot } from '@agistack/bot-contracts/generated/BotSnapshot';
import type { BotTask } from '@agistack/bot-contracts/generated/BotTask';
import type { PluginUiSdk } from '@agistack/plugin-ui-sdk';

export interface InboxAllTasksProps {
  sdk: PluginUiSdk;
  data: BotSnapshot;
  client: BotClient;
  detailId: string;
  onSelectDetail: (taskId: string) => void;
  onJumpToTask: (task: BotTask) => void;
  onOpenSettings: (bot: BotDefinition, area?: 'model' | 'permissions') => void;
  onReplyTask: (task: BotTask) => void;
  onOpenExchange?: OpenExchange;
}

function CancelTaskButton({ task, control }: { task: BotTask; control: BotClient['control'] }) {
  const { bt } = useBotI18n();
  const { working, pendingAction, acceptedAction, submit } = useDecision(task, control);
  const stopping = task.state === 'cancelling' || pendingAction === 'cancel' || acceptedAction === 'cancel';
  return (
    <button
      type="button"
      className="btn danger sm"
      aria-label={bt('bot.inspector.cancelTask')}
      disabled={working || task.state === 'cancelling'}
      onClick={() => void submit('cancel')}
    >
      {stopping ? bt('bot.activity.stopping') : bt('bot.inspector.cancelTask')}
    </button>
  );
}

function TaskTreeNode({
  task,
  descendants,
  data,
  select,
}: {
  task: BotTask;
  descendants: Map<string, BotTask[]>;
  data: BotSnapshot;
  select: (id: string) => void;
}) {
  return (
    <div className="bot-tree">
      <button type="button" className="bot-entry" onClick={() => select(task.task_id)}>
        <span className="bot-row">
          <strong className="bot-cut">{task.objective}</strong>
          <TaskState task={task} bots={data.bots} />
        </span>
        <TaskSource task={task} data={data} />
      </button>
      {descendants.get(task.task_id)?.map((child) => (
        <TaskTreeNode
          key={child.task_id}
          task={child}
          descendants={descendants}
          data={data}
          select={select}
        />
      ))}
    </div>
  );
}

function projectedEvent(event: BotEnvelope, task: BotTask) {
  return (
    event.task_id === task.task_id &&
    event.conversation_id === task.conversation_id &&
    event.audience !== 'agent' &&
    (event.visible !== false || event.audience === 'activity') &&
    !legacyCheckpointNotice(event)
  );
}

function TaskHistoryActivity({
  messages,
  bots,
  task,
  page,
}: {
  messages: BotEnvelope[];
  bots: BotDefinition[];
  task: BotTask;
  page: BotClient['page'];
}) {
  const { bt, locale } = useBotI18n();
  const query =
    '/history?conversation_id=' +
    encodeURIComponent(task.conversation_id) +
    '&task_id=' +
    encodeURIComponent(task.task_id);
  const timeline = useTimeline(messages, page, query);

  return (
    <>
      <small>{nameFor(task.target, bots)}</small>
      <div className="bot-text">
        <code>
          {task.request_id}
          <br />
          {task.task_id}
        </code>
      </div>
      {timeline.messages.slice().reverse().map((event) => {
        if (!projectedEvent(event, task)) return null;
        const by = event.from === 'user' ? bt('bot.common.you') : nameFor(event.from, bots);
        return (
          <section key={event.seq} className="bot-activity">
            <div className="bot-row">
              <strong>{bt(eventKey(event.type))}</strong>
              <time>{new Date(event.created_at).toLocaleString(locale)}</time>
            </div>
            <span className="bot-text">
              {by}
              {event.type !== 'task.failed' ? (
                <> · {event.payload.text || event.payload.objective || nameFor(event.to, bots)}</>
              ) : null}
            </span>
          </section>
        );
      })}
      <Older timeline={timeline} />
      {timeline.archived ? (
        <button
          type="button"
          className="btn ghost sm"
          onClick={() => void timeline.reloadLatest()}
        >
          {bt('bot.conversation.jumpToLatest')}
        </button>
      ) : null}
    </>
  );
}

function TaskHistoryDetails(props: {
  messages: BotEnvelope[];
  bots: BotDefinition[];
  task: BotTask;
  page: BotClient['page'];
}) {
  const { bt, locale } = useBotI18n();
  const [expanded, setExpanded] = useState(false);
  const { messages, bots, task } = props;
  const recent = messages.filter((event) => projectedEvent(event, task)).slice(-4);

  return (
    <>
      {!expanded && recent.length > 0 ? (
        <ol className="bot-milestones" aria-label={bt('bot.inspector.recentActivity')}>
          {recent.map((event) => (
            <li key={event.message_id}>
              <time>
                {new Date(event.created_at).toLocaleTimeString(locale, {
                  hour: '2-digit',
                  minute: '2-digit',
                })}
              </time>
              <span>
                {event.type === 'task.input_required'
                  ? bt('bot.inspector.inputRequested')
                  : bt(eventKey(event.type))}
              </span>
              <small className="bot-cut">
                {event.from === 'user' ? bt('bot.common.you') : nameFor(event.from, bots)}
              </small>
            </li>
          ))}
        </ol>
      ) : null}
      <details onToggle={(event) => setExpanded(event.currentTarget.open)}>
        <summary>{bt('bot.inspector.taskDetails')}</summary>
        {expanded ? <TaskHistoryActivity {...props} /> : null}
      </details>
    </>
  );
}

export function InboxAllTasks({
  sdk,
  data,
  client,
  detailId,
  onSelectDetail,
  onJumpToTask,
  onOpenSettings,
  onReplyTask,
  onOpenExchange,
}: InboxAllTasksProps): JSX.Element {
  const { bt } = useBotI18n();
  const [search, setSearch] = useState('');

  const groups = useMemo(() => groupRequests(data.tasks), [data.tasks]);
  const prompts = useMemo(() => taskPrompts(data.messages, ''), [data.messages]);
  const descendants = useMemo(() => {
    const byParent = new Map<string, BotTask[]>();
    for (const child of data.tasks) {
      if (child.control || !child.parent_task_id) continue;
      const items = byParent.get(child.parent_task_id) ?? [];
      items.push(child);
      byParent.set(child.parent_task_id, items);
    }
    return byParent;
  }, [data.tasks]);

  const selectedTask = detailId ? data.tasks.find((item) => item.task_id === detailId) : undefined;
  if (selectedTask) {
    const group = groups.find((g) => g.root.task_id === selectedTask.root_task_id);
    const prompt = prompts.get(selectedTask.task_id);
    return (
      <div className="bot-stack bt-inbox-all">
        <div className="bot-row">
          <button type="button" className="btn ghost sm" onClick={() => onSelectDetail('')}>
            <ArrowLeft size={14} />
            {bt('bot.inbox.tabAllTasks')}
          </button>
          {!selectedTask.budget_block ? <TaskState task={selectedTask} bots={data.bots} /> : null}
        </div>
        {selectedTask.parent_task_id && group ? (
          <button
            type="button"
            className="btn ghost sm bot-origin"
            onClick={() => onSelectDetail(group.root.task_id)}
          >
            <ArrowLeft size={13} />
            <span className="bot-cut">{group.root.objective}</span>
          </button>
        ) : null}
        <strong className="bot-text">{selectedTask.objective}</strong>
        <TaskSource task={selectedTask} data={data} full />
        <ReviewProgress task={selectedTask} members={group?.members} bots={data.bots} />
        <ReadEvidence
          tasks={selectedTask.parent_task_id ? [selectedTask] : group?.members ?? [selectedTask]}
          bots={data.bots}
        />
        <RecoveryActions
          checkpointRevision={prompt?.requirements_revision}
          control={client.control}
          task={selectedTask}
          tasks={data.tasks}
          bots={data.bots}
          settings={onOpenSettings}
          reply={onReplyTask}
        />
        <ActionCard
          key={selectedTask.approval_id}
          task={selectedTask}
          control={client.control}
          bots={data.bots}
        />
        <FileChanges files={selectedTask.changes} />
        {ordinaryQuestion(selectedTask) && prompt?.payload.text ? (
          <p className="bot-text">{prompt.payload.text}</p>
        ) : null}
        {selectedTask.progress && isActive(selectedTask) && selectedTask.state !== 'waiting_input' ? (
          <p className="bot-text">{selectedTask.progress}</p>
        ) : null}
        {selectedTask.state === 'failed' ? (
          <FailureNotice failure={selectedTask.failure} />
        ) : (
          selectedTask.result &&
          selectedTask.state !== 'unknown' &&
          selectedTask.state !== 'waiting_input' && (
            <MarkdownBody text={selectedTask.result} variant="compact" allowImages={false} />
          )
        )}
        <div className="bot-row bot-wrap">
          {selectedTask.state !== 'cancelling' &&
          selectedTask.state !== 'unknown' &&
          !selectedTask.budget_block &&
          !selectedTask.blocked_tool &&
          !selectedTask.workspace_choices?.length ? (
            <button type="button" className="btn sm" onClick={() => onReplyTask(selectedTask)}>
              <MessageSquarePlus size={13} />
              {bt('bot.inspector.followUpAction')}
            </button>
          ) : null}
          {selectedTask.parent_task_id && onOpenExchange ? (
            <button
              type="button"
              className="btn sm"
              onClick={(e) => onOpenExchange({ taskId: selectedTask.task_id, opener: e.currentTarget })}
            >
              <MessagesSquare size={13} />
              {bt('bot.thread.viewExchange')}
            </button>
          ) : null}
          {selectedTask.successor_id ? (
            <button
              type="button"
              className="btn sm"
              onClick={() => onSelectDetail(selectedTask.successor_id!)}
            >
              {bt('bot.inspector.viewRetry')}
            </button>
          ) : null}
          {selectedTask.retry_of ? (
            <button
              type="button"
              className="btn sm"
              onClick={() => onSelectDetail(selectedTask.retry_of!)}
            >
              {bt('bot.inspector.viewOriginal')}
            </button>
          ) : null}
          {isActive(selectedTask) &&
          selectedTask.state !== 'cancelling' &&
          selectedTask.state !== 'unknown' &&
          !(selectedTask.state === 'waiting_input' &&
            (selectedTask.blocked_tool || selectedTask.workspace_choices?.length)) ? (
            <CancelTaskButton task={selectedTask} control={client.control} />
          ) : null}
          <button type="button" className="btn ghost sm" onClick={() => onJumpToTask(selectedTask)}>
            {bt('bot.inspector.viewInChat')}
          </button>
        </div>
        {descendants.get(selectedTask.task_id)?.map((child) => (
          <button
            type="button"
            key={child.task_id}
            className="bot-entry bot-row"
            onClick={() => onSelectDetail(child.task_id)}
          >
            <strong className="bot-cut">{nameFor(child.target, data.bots)}</strong>
            <TaskState task={child} bots={data.bots} />
            <ChevronRight size={13} />
          </button>
        ))}
        <TaskHistoryDetails
          key={selectedTask.task_id}
          task={selectedTask}
          page={client.page}
          messages={data.messages.filter((m) => m.task_id === selectedTask.task_id)}
          bots={data.bots}
        />
      </div>
    );
  }

  const query = search.trim().toLocaleLowerCase();
  const work = data.tasks.filter((item) => !item.control);
  const matchingRoots = new Set(
    work
      .filter((t) =>
        [
          t.objective,
          t.result,
          t.workspace,
          nameFor(t.target, data.bots),
          data.rooms.find((r) => 'room:' + r.id === t.conversation_id)?.name,
        ]
          .join(' ')
          .toLocaleLowerCase()
          .includes(query),
      )
      .map((t) => t.root_task_id),
  );

  return (
    <div className="bt-inbox-all">
      <SearchInput
        value={search}
        onChange={setSearch}
        placeholder={bt('bot.inspector.searchTasks')}
        label={bt('bot.inspector.searchTasks')}
      />
      <h2 className="bot-row bot-task-count">
        {bt('bot.inspector.allTasks')} · {matchingRoots.size}
      </h2>
      {groups
        .filter((g) => matchingRoots.has(g.root.task_id))
        .map(({ root: item }) => (
          <TaskTreeNode
            key={item.task_id}
            task={item}
            descendants={descendants}
            data={data}
            select={onSelectDetail}
          />
        ))}
      {!matchingRoots.size ? (
        <div className="bot-empty">
          {search ? bt('bot.inspector.noMatchingTasks') : bt('bot.inspector.tasksEmpty')}
        </div>
      ) : null}
      <TaskArchive
        live={data.tasks}
        search={query}
        jump={onJumpToTask}
        sdk={sdk}
        conversation=""
        bots={data.bots}
      />
    </div>
  );
}
