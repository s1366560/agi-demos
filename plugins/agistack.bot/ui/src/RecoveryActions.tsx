import { useEffect, useState } from 'react';
import { PauseCircle, Play, RotateCcw, Settings } from 'lucide-react';
import { ConfirmDialog } from '@agistack/ui-primitives';

import { useDecision } from './ActionSessions';
import { contextBlocked } from './budget';
import { isActive, nameFor, type BotClient } from './client';
import { useBotI18n } from './i18n';
import { formatWorkspace, StateLabel } from './shared';
import { DeepView, DeepViewActions } from './ui/DeepView';

import type { BotDefinition } from '@agistack/bot-contracts/generated/BotDefinition';
import type { BotReviewObligation } from '@agistack/bot-contracts/generated/BotReviewObligation';
import type { BotRoom } from '@agistack/bot-contracts/generated/BotRoom';
import type { BotTask } from '@agistack/bot-contracts/generated/BotTask';

interface Props {
  task: BotTask;
  compact?: boolean;
  checkpointRevision?: number;
  tasks: BotTask[];
  control: BotClient['control'];
  bots: BotDefinition[];
  settings: (bot: BotDefinition, area?: 'model' | 'permissions') => void;
  inspect?: (task: BotTask) => void;
  reply: (task: BotTask) => void;
}

type PendingConfirmation =
  | { kind: 'retry'; scope: string; review?: BotReviewObligation }
  | { kind: 'cancel_target'; target: BotTask };

export interface RoomPausedCardProps {
  room: BotRoom;
  control: BotClient['control'];
  settled?: boolean;
}

export function RoomPausedCard({ room, control, settled = false }: RoomPausedCardProps) {
  const { bt } = useBotI18n();
  const [working, setWorking] = useState(false);
  const [resumed, setResumed] = useState(false);

  useEffect(() => {
    setResumed(false);
  }, [room.id, room.version]);

  if (!room.idle_paused && !settled && !resumed) return null;

  const isSettled = settled || resumed;

  async function handleResume() {
    if (working || isSettled) return;
    setWorking(true);
    try {
      const ok = await control({ action: 'resume_room', task_id: room.id });
      if (ok) setResumed(true);
    } finally {
      setWorking(false);
    }
  }

  return (
    <DeepView
      title={bt('bot.recovery.roomPausedTitle')}
      detail={room.idle_pause_reason?.trim() || bt('bot.recovery.roomPausedDetail')}
      icon={<PauseCircle size={16} />}
      dotTone="warn"
      settled={isSettled}
      settledLabel={bt('bot.deepView.resumed')}
      actions={
        <DeepViewActions>
          <button
            type="button"
            className="btn primary sm"
            disabled={working}
            onClick={() => void handleResume()}
          >
            <Play size={13} aria-hidden="true" />
            {bt('bot.recovery.resumeRoom')}
          </button>
        </DeepViewActions>
      }
    >
      {working && <small role="status">{bt('bot.action.checkingReceipt')}</small>}
    </DeepView>
  );
}

export function RecoveryActions({
  task,
  tasks,
  control,
  bots,
  settings,
  reply,
  compact,
  checkpointRevision,
  inspect,
}: Props) {
  const { bt } = useBotI18n();
  const { submit, working, acceptedAction } = useDecision(task, control);
  const [confirmation, setConfirmation] = useState<PendingConfirmation | null>(null);
  const isCancelReceipt =
    acceptedAction === 'cancel' || (acceptedAction === 'select_target' && task.pending_control === 'cancel');
  const isResumedReceipt =
    acceptedAction === 'resume_budget' ||
    acceptedAction === 'recheck_policy' ||
    acceptedAction === 'select_workspace';
  const receiptBadge = isCancelReceipt
    ? bt('bot.activity.stopping')
    : isResumedReceipt
      ? bt('bot.deepView.resumed')
      : acceptedAction
        ? bt('bot.deepView.handled')
        : undefined;
  const receiptBadgeNode = receiptBadge ? <span role="status">{receiptBadge}</span> : undefined;
  const checkingReceipt = working && !receiptBadge;
  const checkpoint = task.budget_block;
  const bot = bots.find((item) => item.id === task.bot_id && !item.archived);
  const blocked =
    checkpoint && contextBlocked(checkpoint, bot, task.requirements_revision, checkpointRevision);

  const retry = (review?: BotReviewObligation) => {
    // Only a Host assessment can rule out repeated side effects. Keep
    // confirmation for older snapshots and explicitly external reviews.
    if (task.retry_requires_confirmation !== false || (review && !review.target.startsWith('bot:'))) {
      const scope = review ? nameFor(review.target, bots) + ' · ' + review.objective : task.objective;
      setConfirmation({ kind: 'retry', scope, review });
      return;
    }
    void submit(review ? 'retry_review' : 'retry', review?.review_id);
  };

  if (task.successor_id || !['waiting_input', 'failed'].includes(task.state)) return null;
  const waiting = task.state === 'waiting_input';

  if (waiting && (task.blocked_tool || task.workspace_choices?.length)) {
    const safe = task.failure?.effect === 'none';
    const reason =
      task.failure?.code === 'BOT_POLICY_TIMEOUT'
        ? bt('bot.recovery.policyTimeout')
        : task.failure?.code === 'BOT_POLICY_UNAVAILABLE'
          ? bt('bot.recovery.policyUnavailable')
          : task.failure?.code === 'BOT_GRANT'
            ? bt('bot.recovery.policyGrant')
            : bt('bot.recovery.policyDenied');

    const title = task.blocked_tool ? (
      <>
        {bt('bot.recovery.checkToolPermissions')} · <code>{task.blocked_tool}</code>
      </>
    ) : (
      bt('bot.recovery.chooseWorkspaceForTask')
    );

    return (
      <DeepView
        title={title}
        dotTone="warn"
        badge={receiptBadgeNode}
        actions={
          <DeepViewActions>
            {task.blocked_tool ? (
              <>
                {safe && task.revision != null && (
                  <button
                    type="button"
                    className="btn primary sm"
                    disabled={working}
                    onClick={() => void submit('recheck_policy')}
                  >
                    {bt('bot.recovery.recheckAndContinue')}
                  </button>
                )}
                {bot && (
                  <button
                    type="button"
                    className="btn sm"
                    disabled={working}
                    onClick={() => settings(bot, 'permissions')}
                  >
                    {bt('bot.recovery.reviewPermissions')}
                  </button>
                )}
              </>
            ) : (
              task.workspace_choices?.map((choice) => (
                <button
                  type="button"
                  key={choice.id}
                  className="btn sm"
                  disabled={working || !choice.id || task.revision == null}
                  onClick={() => void submit('select_workspace', choice.id)}
                >
                  {choice.label}
                </button>
              ))
            )}
            <button
              type="button"
              className="btn danger sm"
              disabled={working}
              onClick={() => void submit('cancel')}
            >
              {bt('bot.inspector.cancelTask')}
            </button>
            {inspect && (
              <button type="button" className="btn ghost sm" onClick={() => inspect(task)}>
                {bt('bot.inspector.taskDetails')}
              </button>
            )}
          </DeepViewActions>
        }
      >
        {task.blocked_tool && (
          <>
            {task.workspace && <code className="bot-text">{formatWorkspace(task.workspace, bt)}</code>}
            <span className="bot-text">
              {safe ? reason + bt('bot.recovery.operationDidNotRun') : bt('bot.recovery.checkHistoryFirst')}
            </span>
            {task.failure && (
              <code className="bot-text">
                {task.failure.code} · {task.failure.diagnostic_id}
              </code>
            )}
          </>
        )}
        {checkingReceipt && <small role="status">{bt('bot.action.checkingReceipt')}</small>}
      </DeepView>
    );
  }

  const pending = compact && checkpoint ? [] : task.pending_reviews ?? [];
  if (!waiting && task.once_workspace) return <small className="bot-text">{bt('bot.recovery.onceEnded')}</small>;
  if (!waiting && task.failure?.effect === 'unknown') return null;

  const canRetry = !waiting && !task.parent_task_id && !task.control;
  const kind = task.pending_control;
  const select = waiting && (kind === 'status' || kind === 'cancel' || kind === 'append');
  const candidates = select
    ? tasks.filter(
        (t) =>
          task.related_candidates?.includes(t.task_id) &&
          task.conversation_id === t.conversation_id &&
          t.task_id !== task.task_id &&
          task.bot_id === t.bot_id &&
          isActive(t) &&
          !t.control &&
          !t.pending_control &&
          !t.parent_task_id &&
          !t.memory_receipt &&
          (kind !== 'append' || (!t.once_workspace && t.budget_block?.reason !== 'billed')) &&
          (kind === 'status' || !['unknown', 'cancelling'].includes(t.state)),
      )
    : [];
  const action =
    kind === 'status'
      ? bt('bot.recovery.checkProgress')
      : kind === 'append'
        ? bt('bot.recovery.addRequirements')
        : bt('bot.recovery.requestCancellation');

  function link(t: BotTask) {
    if (kind === 'cancel') {
      setConfirmation({ kind: 'cancel_target', target: t });
      return;
    }
    void submit('select_target', t.task_id);
  }

  function confirmAction() {
    const current = confirmation;
    setConfirmation(null);
    if (!current) return;
    if (current.kind === 'retry') {
      void submit(current.review ? 'retry_review' : 'retry', current.review?.review_id);
    } else {
      void submit('select_target', current.target.task_id);
    }
  }

  if (!select && !pending.length && !checkpoint && !canRetry) return null;

  const cardTitle = select
    ? bt('bot.recovery.chooseTask')
    : waiting && checkpoint
      ? blocked
        ? bt('bot.recovery.contextTooSmall')
        : bt('bot.recovery.readyToResumeTitle')
      : pending.length > 0 && !canRetry
        ? bt('bot.recovery.pendingReview')
        : bt('bot.recovery.retryAvailable');

  const dotTone = canRetry ? 'danger' : 'warn';

  const cardActions = (
    <DeepViewActions>
      {waiting && checkpoint && (
        <>
          {blocked && bot && (
            <button type="button" className="btn sm primary" disabled={working} onClick={() => settings(bot)}>
              <Settings size={14} />
              {bt('bot.recovery.changeContextWindow')}
            </button>
          )}
          {!blocked && bot && !bot.disabled && (
            <button
              type="button"
              className="btn sm primary"
              disabled={working}
              onClick={() => void submit('resume_budget')}
            >
              {bt('bot.recovery.resumeCheckpoint')}
            </button>
          )}
          {blocked && !task.once_workspace && (
            <button type="button" className="btn sm" disabled={working} onClick={() => reply(task)}>
              {bt('bot.recovery.reduceScope')}
            </button>
          )}
        </>
      )}
      {canRetry && (
        <button type="button" className="btn sm" disabled={working} onClick={() => retry()}>
          <RotateCcw size={13} />
          {bt('bot.common.retry')}
        </button>
      )}
      {canRetry && bot && (task.failure?.domain === 'tool' || task.failure?.domain === 'permission') && (
        <>
          <button
            type="button"
            className="btn sm"
            disabled={working}
            onClick={() => settings(bot, 'permissions')}
          >
            {bt('bot.recovery.reviewPermissions')}
          </button>
          {inspect && (
            <button type="button" className="btn ghost sm" onClick={() => inspect(task)}>
              {bt('bot.inspector.taskDetails')}
            </button>
          )}
        </>
      )}
    </DeepViewActions>
  );

  const hasFooterActions = Boolean((waiting && checkpoint) || canRetry);

  return (
    <>
      <DeepView
        title={cardTitle}
        dotTone={dotTone}
        badge={receiptBadgeNode}
        actions={hasFooterActions ? cardActions : undefined}
      >
        {select && (
          <>
            {candidates.map((t) => (
              <button type="button" className="bot-entry" key={t.task_id} disabled={working} onClick={() => link(t)}>
                <span className="bot-row">
                  <strong>{action}</strong>
                  <StateLabel state={t.state} />
                </span>
                <span className="bot-text">{t.objective}</span>
              </button>
            ))}
            {!candidates.length && <span>{bt('bot.recovery.noEligibleTasks')}</span>}
          </>
        )}
        {waiting && checkpoint && (
          <>
            {blocked && <span>{bt('bot.failure.CONTEXT_WINDOW_INSUFFICIENT')}</span>}
            {(!bot || bot.disabled) && <span>{bt('bot.recovery.thisBotUnavailable')}</span>}
          </>
        )}
        {pending.map((item) => (
          <div className="bot-row bot-wrap" key={item.review_id}>
            <span className="bot-text">
              {bt('bot.recovery.pendingReview')} · {nameFor(item.target, bots)} · {item.objective}
            </span>
            {waiting && !select && !checkpoint && (
              <button type="button" className="btn sm" disabled={working} onClick={() => retry(item)}>
                {bt('bot.recovery.requestReviewAgain')}
              </button>
            )}
          </div>
        ))}
        {checkingReceipt && <small role="status">{bt('bot.action.checkingReceipt')}</small>}
      </DeepView>
      <ConfirmDialog
        open={confirmation !== null}
        destructive
        busy={working}
        title={
          confirmation?.kind === 'cancel_target'
            ? bt('bot.recovery.cancelTargetTitle')
            : bt('bot.recovery.retryTitle')
        }
        description={
          confirmation && (
            <div className="bot-stack">
              <strong>
                {confirmation.kind === 'cancel_target' ? confirmation.target.objective : confirmation.scope}
              </strong>
              <span>
                {confirmation.kind === 'cancel_target'
                  ? bt('bot.recovery.cancelTargetWarning')
                  : bt('bot.recovery.retryWarning')}
              </span>
            </div>
          )
        }
        confirmLabel={
          confirmation?.kind === 'cancel_target'
            ? bt('bot.recovery.cancelTargetConfirmLabel')
            : bt('bot.recovery.retryConfirmLabel')
        }
        cancelLabel={bt('bot.common.cancel')}
        onConfirm={confirmAction}
        onCancel={() => setConfirmation(null)}
      />
    </>
  );
}
