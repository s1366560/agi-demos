import { useState } from 'react';
import { Settings, RotateCcw } from 'lucide-react';
import { ConfirmDialog } from '@agistack/ui-primitives';
import { isActive, nameFor, type BotClient } from './client';
import { contextBlocked } from './budget';
import { useDecision } from './ActionSessions';
import { useBotI18n } from './i18n';
import { StateLabel } from './shared';
import type { BotTask } from '@agistack/bot-contracts/generated/BotTask';
import type { BotReviewObligation } from '@agistack/bot-contracts/generated/BotReviewObligation';
import type { BotDefinition } from '@agistack/bot-contracts/generated/BotDefinition';

interface Props {
  task: BotTask;
  compact?: boolean;
  checkpointRevision?: number;
  tasks: BotTask[];
  control: BotClient['control'];
  bots: BotDefinition[];
  settings: (bot: BotDefinition) => void;
  reply: (task: BotTask) => void;
}

type PendingConfirmation =
  | { kind: 'retry'; scope: string; review?: BotReviewObligation }
  | { kind: 'cancel_target'; target: BotTask };

export function RecoveryActions({ task, tasks, control, bots, settings, reply, compact, checkpointRevision }: Props) {
  const { bt } = useBotI18n();
  const { submit, working } = useDecision(task, control);
  const [confirmation, setConfirmation] = useState<PendingConfirmation | null>(null);
  const checkpoint = task.budget_block;
  const bot = bots.find(item => item.id === task.bot_id && !item.archived);
  const blocked = checkpoint && contextBlocked(checkpoint, bot, task.requirements_revision, checkpointRevision);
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
  const pending = compact && checkpoint ? [] : task.pending_reviews ?? [];
  if (!waiting && task.once_workspace) return <small className="bot-text">{bt('bot.recovery.onceEnded')}</small>;
  const canRetry = !waiting && !task.parent_task_id && !task.control;
  const kind = task.pending_control;
  const select = waiting && (kind === 'status' || kind === 'cancel' || kind === 'append');
  const candidates = select ? tasks.filter(t => task.related_candidates?.includes(t.task_id) &&
    task.conversation_id === t.conversation_id && t.task_id !== task.task_id &&
    task.bot_id === t.bot_id && isActive(t) && !t.control && !t.pending_control && !t.parent_task_id &&
    !t.memory_receipt && (kind !== 'append' || (!t.once_workspace && t.budget_block?.reason !== 'billed')) &&
    (kind === 'status' || !['unknown', 'cancelling'].includes(t.state))) : [];
  const action = kind === 'status' ? bt('bot.recovery.checkProgress')
    : kind === 'append' ? bt('bot.recovery.addRequirements') : bt('bot.recovery.requestCancellation');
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
  return <section className="bot-recovery bot-stack">
    {select && <>
      <strong>{bt('bot.recovery.chooseTask')}</strong>
      {candidates.map(t => <button className="bot-entry" key={t.task_id} disabled={working} onClick={() => link(t)}>
        <span className="bot-row"><strong>{action}</strong><StateLabel state={t.state} /></span>
        <span className="bot-text">{t.objective}</span>
      </button>)}
      {!candidates.length && <span>{bt('bot.recovery.noEligibleTasks')}</span>}
    </>}
    {waiting && checkpoint && <>
      {blocked && <strong>{bt('bot.recovery.contextTooSmall')}</strong>}
      {blocked && <span>{bt('bot.failure.CONTEXT_WINDOW_INSUFFICIENT')}</span>}
      {(!bot || bot.disabled) && <span>{bt('bot.recovery.thisBotUnavailable')}</span>}
      <div className="bot-row bot-wrap">
        {blocked && bot && <button className="btn sm primary" disabled={working} onClick={() => settings(bot)}>
          <Settings size={14} />{bt('bot.recovery.changeContextWindow')}</button>}
        {!blocked && bot && !bot.disabled && <button className="btn sm primary" disabled={working} onClick={() => void submit('resume_budget')}>
          {bt('bot.recovery.resumeCheckpoint')}</button>}
        {blocked && !task.once_workspace && <button className="btn sm" disabled={working} onClick={() => reply(task)}>
          {bt('bot.recovery.reduceScope')}</button>}
      </div>
    </>}
    {pending.map(item => <div className="bot-row bot-wrap" key={item.review_id}>
      <span className="bot-text">{bt('bot.recovery.pendingReview')} · {nameFor(item.target, bots)} · {item.objective}</span>
      {waiting && !select && !checkpoint && <button className="btn sm" disabled={working} onClick={() => retry(item)}>
        {bt('bot.recovery.requestReviewAgain')}
      </button>}
    </div>)}
    {canRetry && <button className="btn sm" disabled={working} onClick={() => retry()}>
      <RotateCcw size={13} />{bt('bot.common.retry')}</button>}
    {working && <small role="status">{bt('bot.action.checkingReceipt')}</small>}
    <ConfirmDialog
      open={confirmation !== null}
      destructive
      busy={working}
      title={confirmation?.kind === 'cancel_target'
        ? bt('bot.recovery.cancelTargetTitle')
        : bt('bot.recovery.retryTitle')}
      description={confirmation && <div className="bot-stack">
        <strong>{confirmation.kind === 'cancel_target' ? confirmation.target.objective : confirmation.scope}</strong>
        <span>{confirmation.kind === 'cancel_target'
          ? bt('bot.recovery.cancelTargetWarning')
          : bt('bot.recovery.retryWarning')}</span>
      </div>}
      confirmLabel={confirmation?.kind === 'cancel_target'
        ? bt('bot.recovery.cancelTargetConfirmLabel')
        : bt('bot.recovery.retryConfirmLabel')}
      cancelLabel={bt('bot.common.cancel')}
      onConfirm={confirmAction}
      onCancel={() => setConfirmation(null)}
    />
  </section>;
}
