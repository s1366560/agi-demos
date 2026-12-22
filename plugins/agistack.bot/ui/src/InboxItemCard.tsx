import { useEffect, useRef, useState, type JSX } from 'react';
import {
  CircleAlert, MessageCircleQuestion, Pause, RotateCcw, Settings, Sparkles, Square, Target,
} from 'lucide-react';
import { ConfirmDialog } from '@agistack/ui-primitives';

import { ActionCard } from './ActionCard';
import { errorText, type BotClient } from './client';
import { FailureNotice, failureHintKey } from './FailureNotice';
import { useBotI18n, type BotMessageKey } from './i18n';
import { RecoveryActions, RoomPausedCard } from './RecoveryActions';
import { formatShortTime } from './sidebarModel';
import { BotAvatar, RoomAvatar } from './ui/Avatar';
import { DeepView, DeepViewActions } from './ui/DeepView';

import type { BotControl } from '@agistack/bot-contracts/generated/BotControl';
import type { BotDefinition } from '@agistack/bot-contracts/generated/BotDefinition';
import type { BotEnvelope } from '@agistack/bot-contracts/generated/BotEnvelope';
import type { BotInboxItem } from '@agistack/bot-contracts/generated/BotInboxItem';
import type { BotInboxKind } from '@agistack/bot-contracts/generated/BotInboxKind';
import type { BotMemoryAction } from '@agistack/bot-contracts/generated/BotMemoryAction';
import type { BotSnapshot } from '@agistack/bot-contracts/generated/BotSnapshot';
import type { BotTask } from '@agistack/bot-contracts/generated/BotTask';

export interface InboxItemCardProps {
  item: BotInboxItem;
  data: BotSnapshot;
  client: BotClient;
  prompt?: BotEnvelope;
  focused: boolean;
  settledLabel?: string;
  onFocusCard: (id: string) => void;
  onSettled: (item: BotInboxItem, label: string) => void;
  onOpenConversation: (conversationKey: string) => void;
  onJumpToTask: (task: BotTask) => void;
  onOpenSettings: (bot: BotDefinition, area?: 'model' | 'permissions') => void;
  onReplyTask?: (task: BotTask) => void;
}

function kindLabelKey(kind: BotInboxKind): BotMessageKey {
  return `bot.inbox.kind.${kind}`;
}

export function InboxItemCard({
  item,
  data,
  client,
  prompt,
  focused,
  settledLabel,
  onFocusCard,
  onSettled,
  onOpenConversation,
  onJumpToTask,
  onOpenSettings,
  onReplyTask,
}: InboxItemCardProps): JSX.Element {
  const { bt } = useBotI18n();
  const [busy, setBusy] = useState(false);
  const [confirmRetry, setConfirmRetry] = useState(false);
  const mountedRef = useRef(true);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);

  const isSettled = Boolean(settledLabel);
  const room = item.room_id
    ? data.rooms.find((r) => r.id === item.room_id)
    : item.conversation_id.startsWith('room:')
      ? data.rooms.find((r) => 'room:' + r.id === item.conversation_id)
      : undefined;
  const bot = item.bot_id
    ? data.bots.find((b) => b.id === item.bot_id)
    : item.conversation_id.startsWith('bot:')
      ? data.bots.find((b) => 'bot:' + b.id === item.conversation_id)
      : undefined;
  const roomMembers = room
    ? data.bots.filter((b) => !b.archived && !b.disabled && room.members.includes(b.id))
    : [];
  const task = item.task_id
    ? data.tasks.find((t) => t.task_id === item.task_id)
    : item.kind === 'approval'
      ? data.tasks.find((t) => t.approval_id === item.ref_id)
      : data.tasks.find((t) => t.task_id === item.ref_id);

  const actorName = bot?.name ?? room?.name ?? item.conversation_id;
  const sourceName = room
    ? bot && item.kind !== 'room_paused' && item.kind !== 'goal_waiting'
      ? `${room.name} · ${bot.name}`
      : room.name
    : bot?.name ?? item.conversation_id;

  const elapsed = formatShortTime(item.created_at, bt('bot.common.now'));

  const resolveSettledLabel = (req: BotControl): string => {
    if (req.action === 'approve') {
      const isQuestion = task?.approval
        ? task.approval.kind === 'question'
        : task?.approval_text.split('\n')[0].trim() === 'ask_user';
      return isQuestion ? bt('bot.deepView.answered') : bt('bot.deepView.approvedOnce');
    }
    if (req.action === 'deny') return bt('bot.deepView.rejected');
    if (req.action === 'resume_room') return bt('bot.deepView.resumed');
    return bt('bot.deepView.handled');
  };

  const wrappedControl: BotClient['control'] = async (req) => {
    const ok = await client.control(req);
    if (ok && mountedRef.current) {
      onSettled(item, resolveSettledLabel(req));
    }
    return ok;
  };

  const handleReply = (targetTask: BotTask) => {
    if (onReplyTask) onReplyTask(targetTask);
    else onOpenConversation(targetTask.conversation_id);
  };

  async function runGoalAction(action: 'pause' | 'stop') {
    if (!room || busy || isSettled) return;
    setBusy(true);
    try {
      await client.mutateRoomGoal({ room_id: room.id, action });
      if (mountedRef.current) onSettled(item, bt('bot.deepView.handled'));
    } catch (err) {
      client.setError(errorText(err, client.getLocale()));
    } finally {
      if (mountedRef.current) setBusy(false);
    }
  }

  async function runMemoryAction(action: BotMemoryAction) {
    if (busy || isSettled) return;
    const botId = item.bot_id ?? item.conversation_id.replace(/^bot:/, '');
    if (!botId) return;
    const version =
      task?.memory_receipt?.id === item.ref_id ? task.memory_receipt.version : 1;
    setBusy(true);
    try {
      await client.controlMemory({ bot_id: botId, id: item.ref_id, version, action });
      if (mountedRef.current) {
        onSettled(
          item,
          action === 'delete' ? bt('bot.deepView.rejected') : bt('bot.deepView.handled'),
        );
      }
    } catch (err) {
      client.setError(errorText(err, client.getLocale()));
    } finally {
      if (mountedRef.current) setBusy(false);
    }
  }

  async function runSimpleControl(req: BotControl) {
    if (busy || isSettled) return;
    setBusy(true);
    try {
      await wrappedControl(req);
    } finally {
      if (mountedRef.current) setBusy(false);
    }
  }

  function renderCard(): JSX.Element {
    if (item.kind === 'approval' || item.kind === 'unknown') {
      if (task && (task.state === 'waiting_approval' || task.state === 'unknown')) {
        return (
          <ActionCard
            task={task}
            bots={data.bots}
            control={wrappedControl}
            settled={isSettled}
            settledLabel={settledLabel}
          />
        );
      }
      return (
        <DeepView
          title={
            item.kind === 'approval'
              ? bt('bot.action.approvalNeeded')
              : bt('bot.action.verifyOutcome')
          }
          detail={task ? `${bot?.name ?? task.target} · ${task.objective}` : item.summary}
          dotTone="warn"
          settled={isSettled}
          settledLabel={settledLabel}
        />
      );
    }

    if (item.kind === 'room_paused') {
      if (room && (room.idle_paused || isSettled)) {
        return <RoomPausedCard room={room} control={wrappedControl} settled={isSettled} />;
      }
      const roomId = item.room_id ?? item.ref_id;
      return (
        <DeepView
          title={bt('bot.recovery.roomPausedTitle')}
          detail={item.summary || bt('bot.recovery.roomPausedDetail')}
          dotTone="warn"
          settled={isSettled}
          settledLabel={settledLabel}
          actions={
            <DeepViewActions>
              <button
                type="button"
                className="btn primary sm"
                disabled={busy}
                onClick={() => void runSimpleControl({ action: 'resume_room', task_id: roomId })}
              >
                {bt('bot.recovery.resumeRoom')}
              </button>
            </DeepViewActions>
          }
        />
      );
    }

    if (item.kind === 'workspace_choice' || item.kind === 'policy_block') {
      if (
        !isSettled &&
        task &&
        task.state === 'waiting_input' &&
        !task.successor_id &&
        Boolean(task.workspace_choices?.length || task.blocked_tool)
      ) {
        return (
          <RecoveryActions
            checkpointRevision={prompt?.requirements_revision}
            task={task}
            tasks={data.tasks}
            control={wrappedControl}
            bots={data.bots}
            settings={onOpenSettings}
            reply={handleReply}
          />
        );
      }
      const fallbackTitle =
        item.kind === 'workspace_choice'
          ? bt('bot.recovery.chooseWorkspaceForTask')
          : bt('bot.recovery.checkToolPermissions');
      return (
        <DeepView
          title={fallbackTitle}
          detail={task?.objective || item.summary}
          dotTone="warn"
          settled={isSettled}
          settledLabel={settledLabel}
        />
      );
    }

    if (item.kind === 'question') {
      const canDelegateQuestionRecovery =
        !isSettled &&
        task &&
        task.state === 'waiting_input' &&
        !task.successor_id &&
        (['status', 'cancel', 'append'].includes(task.pending_control ?? '') ||
          Boolean(task.budget_block) ||
          Boolean(task.pending_reviews?.length));
      if (canDelegateQuestionRecovery) {
        return (
          <RecoveryActions
            checkpointRevision={prompt?.requirements_revision}
            task={task}
            tasks={data.tasks}
            control={wrappedControl}
            bots={data.bots}
            settings={onOpenSettings}
            reply={handleReply}
          />
        );
      }
      const promptText = prompt?.payload.text?.trim() || item.summary;
      return (
        <DeepView
          title={bt('bot.inbox.title.question', { name: actorName })}
          detail={task?.objective}
          icon={<MessageCircleQuestion size={16} />}
          dotTone="warn"
          settled={isSettled}
          settledLabel={settledLabel}
          actions={
            <DeepViewActions>
              <button
                type="button"
                className="btn primary sm"
                onClick={() => (task ? handleReply(task) : onOpenConversation(item.conversation_id))}
              >
                {bt('bot.inbox.replyInChat')}
              </button>
              {task ? (
                <button
                  type="button"
                  className="btn ghost sm"
                  disabled={busy}
                  onClick={() =>
                    void runSimpleControl({
                      action: 'cancel',
                      task_id: task.task_id,
                      expected_revision: task.revision,
                    })
                  }
                >
                  {bt('bot.inspector.cancelTask')}
                </button>
              ) : null}
            </DeepViewActions>
          }
        >
          {promptText ? <span className="bot-text">{promptText}</span> : null}
        </DeepView>
      );
    }

    if (item.kind === 'goal_waiting') {
      const goal = room?.goal;
      const totalStages = goal?.stages.length ?? 0;
      const stageIdx = totalStages > 0 ? Math.min(totalStages - 1, Math.max(0, goal!.current_stage)) : -1;
      const currentStage = stageIdx >= 0 ? goal?.stages[stageIdx] : undefined;
      return (
        <DeepView
          title={goal?.title || item.title || bt('bot.goal.podLabel')}
          detail={goal?.objective || item.summary}
          icon={<Target size={16} />}
          dotTone="warn"
          badge={
            totalStages > 0 ? (
              <span className="pill warn">
                {bt('bot.goal.stageProgress', { current: stageIdx + 1, total: totalStages })}
              </span>
            ) : (
              <span className="pill warn">{bt('bot.inbox.goalWaitingBadge')}</span>
            )
          }
          settled={isSettled}
          settledLabel={settledLabel}
          actions={
            <DeepViewActions>
              <button
                type="button"
                className="btn primary sm"
                onClick={() => onOpenConversation(item.conversation_id)}
              >
                {bt('bot.inbox.openGroup')}
              </button>
              {room && goal?.status === 'active' ? (
                <button
                  type="button"
                  className="btn sm"
                  disabled={busy}
                  onClick={() => void runGoalAction('pause')}
                >
                  <Pause size={12} aria-hidden="true" />
                  {bt('bot.goal.pause')}
                </button>
              ) : null}
              {room && (goal?.status === 'active' || goal?.status === 'paused' || goal?.status === 'drafting') ? (
                <button
                  type="button"
                  className="btn ghost sm"
                  disabled={busy}
                  onClick={() => void runGoalAction('stop')}
                >
                  <Square size={11} aria-hidden="true" />
                  {bt('bot.goal.stop')}
                </button>
              ) : null}
            </DeepViewActions>
          }
        >
          {currentStage ? (
            <div className="bt-inbox-stage-meta">
              <strong>
                {bt('bot.goal.stageHeading', { index: stageIdx + 1, title: currentStage.title })}
              </strong>
              {currentStage.acceptance ? <span>{currentStage.acceptance}</span> : null}
              {currentStage.rework_note ? (
                <div className="bt-goal-callout" data-tone="warn">
                  {currentStage.rework_note}
                </div>
              ) : null}
            </div>
          ) : null}
        </DeepView>
      );
    }

    if (item.kind === 'missing_model') {
      const failureHint = bt(
        failureHintKey(
          item.summary
            ? {
                code: item.summary,
                domain: 'model',
                severity: 'error',
                effect: 'none',
                actions: [],
                diagnostic_id: '',
              }
            : undefined,
        ),
      );
      const detailText =
        failureHint !== bt('bot.failure.defaultIncomplete')
          ? failureHint
          : bt('bot.inbox.modelBlockedDetail');
      return (
        <DeepView
          title={bt('bot.inbox.title.missingModel', { name: actorName })}
          detail={detailText}
          icon={<Settings size={16} />}
          dotTone="danger"
          badge={item.summary ? <span className="pill">{item.summary}</span> : undefined}
          settled={isSettled}
          settledLabel={settledLabel}
          actions={
            bot ? (
              <DeepViewActions>
                <button
                  type="button"
                  className="btn primary sm"
                  onClick={() => onOpenSettings(bot, 'model')}
                >
                  <Settings size={13} aria-hidden="true" />
                  {bt('bot.inbox.configureModel')}
                </button>
              </DeepViewActions>
            ) : undefined
          }
        />
      );
    }

    if (item.kind === 'memory_proposal') {
      return (
        <DeepView
          title={bt('bot.inbox.title.memoryProposal', { name: actorName })}
          detail={item.summary}
          icon={<Sparkles size={16} />}
          dotTone="accent"
          settled={isSettled}
          settledLabel={settledLabel}
          actions={
            <DeepViewActions>
              <button
                type="button"
                className="btn primary sm"
                disabled={busy}
                onClick={() => void runMemoryAction('confirm')}
              >
                {bt('bot.inbox.memoryConfirm')}
              </button>
              <button
                type="button"
                className="btn ghost sm"
                disabled={busy}
                onClick={() => void runMemoryAction('delete')}
              >
                {bt('bot.inbox.memoryReject')}
              </button>
            </DeepViewActions>
          }
        />
      );
    }

    // Failed task (never leak raw task.result diagnostic payloads)
    const canRetry = Boolean(
      task &&
        !task.successor_id &&
        !task.parent_task_id &&
        !task.control &&
        !task.once_workspace &&
        task.failure?.effect !== 'unknown',
    );
    const handleRetryClick = () => {
      if (!task) return;
      if (task.retry_requires_confirmation !== false) {
        setConfirmRetry(true);
        return;
      }
      void runSimpleControl({
        action: 'retry',
        task_id: task.task_id,
        expected_revision: task.revision,
      });
    };

    return (
      <>
        <DeepView
          title={bt('bot.inbox.title.failed', { name: actorName })}
          detail={task?.objective}
          icon={<CircleAlert size={16} />}
          dotTone="danger"
          settled={isSettled}
          settledLabel={settledLabel}
          actions={
            <DeepViewActions>
              {canRetry ? (
                <button type="button" className="btn sm" disabled={busy} onClick={handleRetryClick}>
                  <RotateCcw size={13} aria-hidden="true" />
                  {bt('bot.common.retry')}
                </button>
              ) : null}
              {bot && (task?.failure?.domain === 'tool' || task?.failure?.domain === 'permission') ? (
                <button
                  type="button"
                  className="btn sm"
                  disabled={busy}
                  onClick={() => onOpenSettings(bot, 'permissions')}
                >
                  {bt('bot.recovery.reviewPermissions')}
                </button>
              ) : null}
              {task && task.revision != null ? (
                <button
                  type="button"
                  className="btn ghost sm"
                  disabled={busy}
                  onClick={() =>
                    void runSimpleControl({
                      action: 'read_activity',
                      task_id: task.task_id,
                      expected_revision: task.revision,
                    })
                  }
                >
                  {bt('bot.taskFeed.markAsRead')}
                </button>
              ) : null}
            </DeepViewActions>
          }
        >
          <FailureNotice compact failure={task?.failure} />
        </DeepView>
        {task ? (
          <ConfirmDialog
            open={confirmRetry}
            destructive
            busy={busy}
            title={bt('bot.recovery.retryTitle')}
            description={
              <div className="bot-stack">
                <strong>{task.objective}</strong>
                <span>{bt('bot.recovery.retryWarning')}</span>
              </div>
            }
            confirmLabel={bt('bot.recovery.retryConfirmLabel')}
            cancelLabel={bt('bot.common.cancel')}
            onConfirm={() => {
              setConfirmRetry(false);
              void runSimpleControl({
                action: 'retry',
                task_id: task.task_id,
                expected_revision: task.revision,
              });
            }}
            onCancel={() => setConfirmRetry(false)}
          />
        ) : null}
      </>
    );
  }

  return (
    <article
      className="bt-inbox-item"
      tabIndex={-1}
      data-inbox-id={item.id}
      data-inbox-focusable="true"
      data-focused={focused ? 'true' : undefined}
      data-settled={isSettled ? 'true' : undefined}
      onFocus={() => onFocusCard(item.id)}
    >
      <div className="bt-inbox-eyebrow">
        {room ? (
          <RoomAvatar members={roomMembers} room={room} size={18} max={2} />
        ) : (
          <BotAvatar bot={bot} size={18} showBadge={false} />
        )}
        <span className="bt-inbox-source">{sourceName}</span>
        <span className="bt-inbox-kind">{bt(kindLabelKey(item.kind))}</span>
        {elapsed ? <time className="bt-inbox-time">{elapsed}</time> : null}
        <button
          type="button"
          className="btn ghost sm bt-inbox-jump"
          onClick={() => (task ? onJumpToTask(task) : onOpenConversation(item.conversation_id))}
        >
          {bt('bot.inspector.viewInChat')}
        </button>
      </div>
      {renderCard()}
    </article>
  );
}
