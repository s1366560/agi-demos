import { CheckCheck, ChevronRight, CircleAlert, Clock3, Reply, RotateCcw, Square, X } from 'lucide-react';

import { MarkdownBody } from '@agistack/ui-primitives';
import { inChat, isActive, nameFor } from './client';
import { FailureNotice } from './FailureNotice';
import { eventKey, useBotI18n, type BotTranslate } from './i18n';
import { StateLabel } from './shared';
import { BotAvatar, RoomAvatar, resolveBotInk, type BotInkKey } from './ui/Avatar';
import './ui/DeepView.css';

import type { OpenExchange } from './Exchange';
import type { useTimeline } from './timeline';
import type { Outbox } from './useOutbox';

import type { BotDefinition } from '@agistack/bot-contracts/generated/BotDefinition';
import type { BotEnvelope } from '@agistack/bot-contracts/generated/BotEnvelope';
import type { BotRoom } from '@agistack/bot-contracts/generated/BotRoom';
import type { BotTask } from '@agistack/bot-contracts/generated/BotTask';

export interface MentionPill {
  key: string;
  label: string;
  ink: BotInkKey;
}

const FENCED_CODE_RE = /```[\s\S]*?```/g;
const INLINE_CODE_RE = /`[^`\n]*`/g;
const ALL_MENTION_RE = /(?:^|[\s，。!?！？、,(（[【])@(all|everyone|所有人|全体)(?=$|[\s，。!?！？、,:：.)）\]】])/iu;

export function extractMentionPills(text: string, bots: readonly BotDefinition[]): MentionPill[] {
  if (!text || !text.includes('@')) return [];
  const plain = text.replace(FENCED_CODE_RE, ' ').replace(INLINE_CODE_RE, ' ');
  if (!plain.includes('@')) return [];

  const pills: MentionPill[] = [];
  const seen = new Set<string>();

  const allMatch = ALL_MENTION_RE.exec(plain);
  if (allMatch) {
    seen.add('__all__');
    pills.push({ key: '__all__', label: allMatch[1], ink: 'blue' });
  }

  const ordered = [...bots].filter((b) => b.name.trim()).sort((a, b) => b.name.length - a.name.length);
  for (const bot of ordered) {
    if (seen.has(bot.id)) continue;
    const escaped = bot.name.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
    const re = new RegExp(`(?:^|[\\s，。!?！？、,(（[【])@${escaped}(?=$|[\\s，。!?！？、,:：.)）\\]】])`, 'u');
    if (re.test(plain)) {
      seen.add(bot.id);
      pills.push({ key: bot.id, label: bot.name, ink: resolveBotInk(bot) });
    }
  }
  return pills;
}

export function formatLiveActivity(
  primary: BotTask,
  allTasks: readonly BotTask[],
  bots: readonly BotDefinition[],
  bt: BotTranslate,
): string {
  if (primary.state === 'cancelling') {
    return bt('bot.activity.stopping');
  }
  if (primary.activity === 'tool') {
    const explicitTool = primary.blocked_tool || primary.approval?.tool;
    if (explicitTool) return bt('bot.sidebar.runningTool', { tool: explicitTool });
    const progress = primary.progress?.trim();
    if (progress) {
      return !/\s/.test(progress) ? bt('bot.sidebar.runningTool', { tool: progress }) : progress;
    }
    return bt('bot.activity.runningToolGeneric');
  }

  if (primary.activity === 'peer' || primary.state === 'waiting_children') {
    const child = allTasks.find((t) => t.parent_task_id === primary.task_id && isActive(t));
    const peerTarget = child?.target ?? primary.target;
    const peerName = nameFor(peerTarget, bots as BotDefinition[]);
    return bt('bot.sidebar.waitingOnPeer', { who: peerName });
  }

  return bt('bot.sidebar.thinking');
}

export function LiveActivityRow({
  tasks,
  runningTasks,
  bots,
  room,
  stopping,
  onStop,
}: {
  tasks: BotTask[];
  runningTasks: BotTask[];
  bots: BotDefinition[];
  room?: BotRoom;
  stopping: boolean;
  onStop: () => void;
}) {
  const { bt } = useBotI18n();
  if (runningTasks.length === 0) return null;

  const primary = runningTasks.find((t) => t.state !== 'cancelling') ?? runningTasks[0];
  const orderedTasks = [primary, ...runningTasks.filter((t) => t !== primary)];
  const activeBots: BotDefinition[] = [];
  const seen = new Set<string>();
  for (const item of orderedTasks) {
    const actor =
      bots.find((b) => b.id === item.bot_id) ?? bots.find((b) => 'bot:' + b.id === item.target);
    if (actor && !seen.has(actor.id)) {
      seen.add(actor.id);
      activeBots.push(actor);
    }
  }

  const primaryActor =
    bots.find((b) => b.id === primary.bot_id) ?? bots.find((b) => 'bot:' + b.id === primary.target);
  const actorName = primaryActor?.name ?? nameFor(primary.target, bots);
  const statusText = formatLiveActivity(primary, tasks, bots, bt);
  const stopLabel = stopping ? bt('bot.activity.stopping') : bt('bot.island.stop');

  return (
    <div className="bt-live-activity" role="status">
      <div className="bt-live-activity-main">
        {room && activeBots.length > 1 ? (
          <RoomAvatar members={activeBots} size={22} max={3} />
        ) : (
          <BotAvatar bot={primaryActor ?? { id: primary.bot_id, name: actorName }} size={22} state="working" showBadge={false} />
        )}
        <span className="bt-live-activity-name">{actorName}</span>
        <span className="bt-live-activity-text">{statusText}</span>
      </div>
      <button
        type="button"
        className="btn ghost sm bt-activity-stop"
        disabled={stopping}
        aria-label={bt('bot.island.stop')}
        onClick={onStop}
      >
        <Square size={11} aria-hidden="true" />
        <span>{stopLabel}</span>
      </button>
    </div>
  );
}

export function Older({ timeline }: { timeline: ReturnType<typeof useTimeline> }) {
  const { bt } = useBotI18n();
  if (timeline.error) {
    return (
      <div className="bot-row bot-history-error" role="alert">
        <span>{timeline.error}</span>
        <button className="btn sm" onClick={timeline.fetchOlder}>
          {bt('bot.common.retry')}
        </button>
      </div>
    );
  }
  if (!timeline.more) return null;
  return (
    <div className="bot-older">
      <button className="btn ghost sm" onClick={timeline.fetchOlder} disabled={timeline.loading}>
        {timeline.loading ? bt('bot.common.loading') : bt('bot.thread.showEarlier')}
      </button>
    </div>
  );
}

export function Outgoing({ outbox }: { outbox: Outbox }) {
  const { bt } = useBotI18n();
  return outbox.items.map((item) => {
    const reselect = item.reselect && item.status === 'absent';
    const failed = item.status === 'unsaved' || item.status === 'unknown' || item.status === 'absent';
    const status =
      item.status === 'unsaved'
        ? bt('bot.thread.unsaved')
        : item.status === 'unknown'
          ? bt('bot.thread.deliveryUnknown')
          : reselect && item.reselect === 'acp'
            ? bt('bot.thread.noAckAcp')
            : reselect
              ? bt('bot.thread.noAckFolder')
              : item.status === 'absent'
                ? bt('bot.thread.noAckResend')
                : item.status === 'checking'
                  ? bt('bot.thread.checkingDelivery')
                  : bt('bot.thread.sending');
    const sent = item.status === 'delivered';
    const Icon = failed ? CircleAlert : Clock3;
    return (
      <article className="bot-user-line" key={item.message.message_id}>
        <div className="bot-outgoing">
          <div className="bot-bubble">{item.message.text}</div>
          {!sent && item.message.workspace_once && (
            <small className="bot-text">
              {bt('bot.conversation.readOnlyForRequest')} · {item.message.workspace_once}
            </small>
          )}
          {!sent && (
            <div className={'bot-row bot-sent' + (failed ? ' failed' : '')} role={failed ? 'alert' : 'status'}>
              <Icon size={12} />
              <span>{status}</span>
              {failed && (
                <>
                  <button
                    className="btn sm"
                    disabled={reselect && !!(outbox.draft.text || outbox.draft.reply)}
                    onClick={() => outbox.retry(item)}
                  >
                    <RotateCcw size={12} />
                    {reselect
                      ? bt('bot.thread.restoreText')
                      : item.status === 'unknown'
                        ? bt('bot.thread.checkDelivery')
                        : bt('bot.common.retry')}
                  </button>
                  <button
                    className="btn ghost sm icon-only"
                    aria-label={bt('bot.thread.discardMessage')}
                    onClick={() => outbox.discard(item.message.message_id)}
                  >
                    <X size={13} />
                  </button>
                </>
              )}
            </div>
          )}
        </div>
      </article>
    );
  });
}

interface Props {
  event: BotEnvelope;
  task?: BotTask;
  bots: BotDefinition[];
  room?: BotRoom;
  reply: (task: BotTask) => void;
  exchange: OpenExchange;
  controls?: React.ReactNode;
}

export function ThreadRow({ event, task, bots, room, reply, exchange, controls }: Props) {
  const { bt, locale } = useBotI18n();
  const answer = bt('bot.thread.replyToTask');
  const who = event.from === 'user' ? bt('bot.common.you') : nameFor(event.from, bots);
  const when = new Date(event.created_at).toLocaleTimeString(locale, { hour: '2-digit', minute: '2-digit' });
  if (!inChat(event)) {
    if (!task || event.type !== 'task.result') return null;
    const label = bt('bot.thread.resultFrom', { who });
    return (
      <button
        className="bot-receipt bot-row bot-wrap"
        onClick={(e) =>
          exchange({
            taskId: task.task_id,
            messageId: event.message_id,
            opener: e.currentTarget,
          })
        }
      >
        <CheckCheck size={14} />
        <span className="bot-cut">{label}</span>
        <time>{when}</time>
        <ChevronRight size={13} />
      </button>
    );
  }
  const eventLabel = bt(eventKey(event.type));
  const raw = event.payload.text || event.payload.objective;
  const text =
    event.type === 'task.progress' && event.payload.progress_code === 'acp_steer_unsupported'
      ? bt('bot.thread.acpSteerUnsupported')
      : event.type === 'task.cancelled' && raw === 'Stopped'
        ? bt('bot.goal.status.stopped')
        : raw;
  const replyButton = task &&
    task.state !== 'unknown' &&
    task.state !== 'cancelling' &&
    !task.blocked_tool &&
    !task.workspace_choices?.length && (
      <button
        className="btn ghost icon-only sm bot-reply-action"
        onClick={() => reply(task)}
        title={answer}
        aria-label={answer}
      >
        <Reply size={14} />
      </button>
    );
  if (event.from === 'system' && event.type === 'message.send' && text === 'Started a new context part') {
    return (
      <div className="bt-part-divider" role="separator">
        <span>{bt('bot.part.divider')}</span>
      </div>
    );
  }
  if (event.from === 'user' && event.type === 'message.send') {
    return (
      <article className="bot-user-line">
        {replyButton}
        <div className="bot-outgoing">
          <div className="bot-bubble" title={when}>
            {text}
          </div>
        </div>
      </article>
    );
  }
  if (event.type === 'task.delegate' || (event.parent_task_id && event.type === 'message.send')) {
    const to = nameFor(event.to, bots);
    const view = bt('bot.thread.viewExchange');
    const sent = bt('bot.thread.sentTo', { to });
    return (
      <button
        className="bot-transfer bot-row"
        onClick={(e) =>
          exchange({
            taskId: event.task_id,
            messageId: event.message_id,
            opener: e.currentTarget,
          })
        }
        aria-label={view + ' · ' + sent}
      >
        <strong className="bot-cut">{sent}</strong>
        <time>{when}</time>
        {task && (task.state === 'cancelled' || task.state === 'failed') && (
          <span className="bot-row">
            {bt('bot.common.now')} <StateLabel state={task.state} />
          </span>
        )}
        <span className="bot-transfer-link">{view}</span>
        <ChevronRight size={14} />
      </button>
    );
  }

  const cancelling = event.type === 'task.cancel';
  const suppressedInput =
    event.type === 'task.input_required' &&
    Boolean(task?.budget_block || task?.pending_control || task?.blocked_tool || task?.workspace_choices?.length);
  const senderBot = event.from.startsWith('bot:')
    ? bots.find((b) => 'bot:' + b.id === event.from)
    : undefined;
  const isAdmin = Boolean(room && senderBot && room.host_id === senderBot.id);
  const mentionPills =
    !cancelling && !suppressedInput && event.type !== 'task.failed'
      ? extractMentionPills(text, bots)
      : [];

  return (
    <article className="bot-response">
      <div className="bot-row bt-msg-head">
        <BotAvatar bot={senderBot ?? { id: event.from, name: who }} size={22} showBadge={false} />
        <strong className="bot-cut">{who}</strong>
        {isAdmin && <span className="bt-admin-tag">{bt('bot.thread.adminTag')}</span>}
        <time>{when}</time>
        {replyButton}
      </div>
      {mentionPills.length > 0 && (
        <div className="bt-mention-pills" aria-hidden="true">
          {mentionPills.map((pill) => (
            <span key={pill.key} className="bt-mention-pill" data-ink={pill.ink}>
              @{pill.label}
            </span>
          ))}
        </div>
      )}
      {cancelling ? (
        <span>{bt('bot.thread.cancelRequested')}</span>
      ) : suppressedInput ? null : event.type === 'task.failed' ? (
        <FailureNotice compact failure={task?.failure} />
      ) : (
        <MarkdownBody text={text || eventLabel} allowImages={false} />
      )}
      {controls}
    </article>
  );
}
