import React, { useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react';
import {
  Bot,
  Brain,
  Check,
  CheckCheck,
  ChevronDown,
  ChevronRight,
  Code2,
  FileCode2,
  FileDiff,
  Globe,
  Info,
  Layers,
  MessageCircle,
  Search,
  Terminal,
  Wrench,
  X,
} from 'lucide-react';

import { MarkdownBody } from '@agistack/ui-primitives';
import { useI18n } from '@agistack/plugin-ui-sdk';
import { SlotHost } from '@agistack/plugin-ui-sdk';
import { useTimelinePreferences } from './preferences';
import {
  MessageIconActions,
  UserAttachments,
} from './MessagePrimitives';
import { extractPartialField } from './partialJson';
import { SkillContextRow, summarizeSkillProcessGroup, UserInvokedSkillChips } from './SkillTimelineViews';
import { DisclosureRow, SpecializedToolRow } from './ToolViews';
import { TurnReviewFocus, useReviewFocus, type ReviewTarget } from './reviewFocus';
import { TurnErrorNotice } from './TurnErrorNotice';

import type { LlmNetworkErrorDto } from '@agistack/plugin-contracts/generated/LlmNetworkErrorDto';
import type { AttachmentMetaDto } from '@agistack/plugin-contracts/generated/AttachmentMetaDto';
import type { I18nKey } from '../locale';
import type {
  ProcessCategory,
  TimelineBodyItem,
  TimelineContextItem,
  TimelineProcessGroup,
  TimelineReasoningItem,
  TimelineTurn,
  TimelineTurnTrigger,
} from './timelineAssembler';

export interface TimelineTurnViewProps {
  turn: TimelineTurn;
  toolReview?: React.ReactNode;
  reviewTarget?: ReviewTarget;
  reviewPending?: boolean;
  progress?: React.ReactNode;
  isLatestTurn: boolean;
  attachmentMetaById?: ReadonlyMap<string, AttachmentMetaDto>;
  onOpenFile?: (path: string, line?: number) => void;
  onOpenChanges?: (path?: string) => void;
  onFork?: () => void;
  onRetry?: (prompt: string, attachmentIds?: string[]) => void;
  onOpenModelsSettings?: (error?: LlmNetworkErrorDto) => void;
  onEditPrompt?: (prompt: string) => void;
}

const CATEGORY_KEY: Record<ProcessCategory, I18nKey> = {
  read: 'timeline.process.read',
  search: 'timeline.process.search',
  edit: 'timeline.process.edit',
  write: 'timeline.process.write',
  commands: 'timeline.process.commands',
  code: 'timeline.process.code',
  web: 'timeline.process.web',
  subagents: 'timeline.process.subagents',
  plan: 'timeline.process.plan',
  memory: 'timeline.process.memory',
  tools: 'timeline.process.tools',
};

function pickCategoryIcon(category?: ProcessCategory): React.ReactNode {
  switch (category) {
    case 'read':
      return <FileCode2 size={14} />;
    case 'search':
      return <Search size={14} />;
    case 'edit':
    case 'write':
      return <FileDiff size={14} />;
    case 'commands':
      return <Terminal size={14} />;
    case 'code':
      return <Code2 size={14} />;
    case 'web':
      return <Globe size={14} />;
    case 'subagents':
      return <Bot size={14} />;
    case 'memory':
    case 'plan':
      return <Layers size={14} />;
    default:
      return <Wrench size={14} />;
  }
}

function useDebouncedValue<T>(value: T, delayMs: number): T {
  const [debounced, setDebounced] = useState(value);
  useEffect(() => {
    const timer = setTimeout(() => setDebounced(value), delayMs);
    return () => clearTimeout(timer);
  }, [delayMs, value]);
  return debounced;
}

/**
 * Searchable folding container (`hidden="until-found"` + `beforematch`) that
 * preserves exact chronological position inside a turn while letting browser
 * Ctrl+F automatically expand folded segments.
 */
function FoldableSegment({
  folded,
  onReveal,
  children,
}: {
  folded: boolean;
  onReveal: () => void;
  children: React.ReactNode;
}): React.JSX.Element {
  const ref = useRef<HTMLDivElement | null>(null);

  useEffect(() => {
    const el = ref.current;
    if (!el) return undefined;
    const handleBeforeMatch = (): void => onReveal();
    el.addEventListener('beforematch', handleBeforeMatch);
    return () => el.removeEventListener('beforematch', handleBeforeMatch);
  }, [onReveal]);

  return (
    <div
      ref={ref}
      className="turn-foldable-segment"
      // React 19 forwards `until-found`; cast keeps strict TS happy across DOM lib versions.
      hidden={(folded ? 'until-found' : undefined) as unknown as boolean}
    >
      {children}
    </div>
  );
}

function ReasoningRow({
  item,
  compact,
  onOpenFile,
}: {
  item: TimelineReasoningItem;
  compact: boolean;
  onOpenFile?: (path: string, line?: number) => void;
}): React.JSX.Element {
  const { t, formatDuration } = useI18n();
  const userToggledRef = useRef(false);
  const [open, setOpen] = useState(Boolean(item.streaming));
  const [nowMs, setNowMs] = useState(() => Date.now());

  useEffect(() => {
    if (!userToggledRef.current && item.streaming) {
      setOpen(true);
    }
  }, [item.streaming]);

  useEffect(() => {
    if (!item.streaming || !item.startedAtMs) return undefined;
    setNowMs(Date.now());
    const timer = setInterval(() => setNowMs(Date.now()), 1000);
    return () => clearInterval(timer);
  }, [item.startedAtMs, item.streaming]);

  const lines = useMemo(
    () =>
      item.text
        .split('\n')
        .map((l) => l.replace(/\*\*/g, '').replace(/^#+\s*/, '').trim())
        .filter(Boolean),
    [item.text],
  );
  const preview = item.streaming ? (lines[lines.length - 1] ?? '') : (lines[0] ?? '');

  const liveElapsedMs =
    item.streaming && item.startedAtMs && item.startedAtMs > 0
      ? Math.max(0, nowMs - item.startedAtMs)
      : 0;

  const title = item.streaming
    ? liveElapsedMs >= 1000
      ? t('timeline.runningElapsed', {
          label: t('timeline.runningThinking'),
          elapsed: formatDuration(liveElapsedMs),
        })
      : t('timeline.runningThinking')
    : item.durationMs
      ? t('timeline.thoughtFor', { duration: formatDuration(item.durationMs) })
      : t('timeline.thoughtLabel');

  return (
    <DisclosureRow
      icon={<Brain size={14} />}
      title={title}
      summary={
        !open && !compact && preview ? (
          <span className="reasoning-preview-fade">{preview}</span>
        ) : undefined
      }
      running={item.streaming}
      expandable
      open={open}
      sticky={open}
      onToggle={() => {
        userToggledRef.current = true;
        setOpen((v) => !v);
      }}
      testId={`reasoning-${item.id}`}
    >
      <div className="reasoning-body-indent">
        <div className="reasoning-rail">
          <MarkdownBody text={item.text} variant="compact" onOpenFile={onOpenFile} />
        </div>
      </div>
    </DisclosureRow>
  );
}

function ContextRow({
  item,
  onOpenFile,
}: {
  item: TimelineContextItem;
  onOpenFile?: (path: string, line?: number) => void;
}): React.JSX.Element {
  if (item.producer === 'skill-catalog' || item.producer === 'skill-invocation') {
    return <SkillContextRow item={item} onOpenFile={onOpenFile} />;
  }
  const { t } = useI18n();
  const [open, setOpen] = useState(false);
  const preview = item.text.replace(/\s+/g, ' ').trim().slice(0, 90);

  return (
    <DisclosureRow
      icon={<Info size={14} />}
      title={item.producer ? `${t('timeline.contextInjected')} (${item.producer})` : t('timeline.contextInjected')}
      summary={!open && preview ? preview : undefined}
      open={open}
      onToggle={() => setOpen((v) => !v)}
      testId={`context-${item.id}`}
    >
      <div className="reasoning-body-indent">
        <MarkdownBody text={item.text} variant="compact" onOpenFile={onOpenFile} />
      </div>
    </DisclosureRow>
  );
}

function TurnTriggerRow({
  trigger,
  onOpenFile,
}: {
  trigger: TimelineTurnTrigger;
  onOpenFile?: (path: string, line?: number) => void;
}): React.JSX.Element {
  const { t } = useI18n();
  const [open, setOpen] = useState(false);
  const title =
    trigger.kind === 'subagent_settled'
      ? t(trigger.stopReason === 'awaiting_human' ? 'timeline.triggerSubagentPaused' : 'timeline.triggerSubagent')
      : t('timeline.triggerAgent');

  return (
    <div className="turn-trigger-row" data-testid={`turn-trigger-${trigger.seq}`}>
      <DisclosureRow
        icon={<Bot size={14} />}
        title={title}
        summary={trigger.summary || trigger.senderSessionId}
        open={open}
        onToggle={() => setOpen((v) => !v)}
      >
        <div className="reasoning-body-indent">
          <MarkdownBody text={trigger.text || trigger.summary} variant="compact" onOpenFile={onOpenFile} />
        </div>
      </DisclosureRow>
    </div>
  );
}

function ProcessGroupRow({
  group,
  onOpenFile,
  onOpenChanges,
}: {
  group: TimelineProcessGroup;
  onOpenFile?: (path: string, line?: number) => void;
  onOpenChanges?: (path?: string) => void;
}): React.JSX.Element {
  const { t } = useI18n();
  const { timelineDensity } = useTimelinePreferences();
  const flatUncapped =
    timelineDensity === 'verbose' || (timelineDensity === 'detailed' && group.running);
  const userToggledRef = useRef(false);
  const skippedCount = group.tools.filter(tool => tool.status === 'skipped').length;
  const [open, setOpen] = useState(flatUncapped || group.running || skippedCount > 0);
  const focus = useReviewFocus();
  const token = focus?.selected && group.tools.includes(focus.selected) ? focus.token : undefined;
  useLayoutEffect(() => {
    if (token) setOpen(true);
  }, [token]);
  const scrollBodyRef = useRef<HTMLDivElement | null>(null);
  const [fadeTop, setFadeTop] = useState(false);
  const [fadeBottom, setFadeBottom] = useState(false);

  useEffect(() => {
    if (flatUncapped || ((group.running || skippedCount > 0) && !userToggledRef.current)) {
      setOpen(true);
    }
  }, [flatUncapped, group.running, skippedCount]);

  const updateFades = (): void => {
    const el = scrollBodyRef.current;
    if (!el) return;
    setFadeTop(el.scrollTop > 4);
    setFadeBottom(el.scrollHeight - el.scrollTop - el.clientHeight > 4);
  };

  useEffect(() => {
    if (!open || flatUncapped) return undefined;
    updateFades();
    const el = scrollBodyRef.current;
    if (!el) return undefined;
    el.addEventListener('scroll', updateFades, { passive: true });
    return () => el.removeEventListener('scroll', updateFades);
  }, [flatUncapped, group.entries.length, open]);

  const activeTool = useMemo(
    () =>
      [...group.tools]
        .reverse()
        .find((tool) => tool.status === 'running' || tool.status === 'preparing'),
    [group.tools],
  );

  const skillSummary = useMemo(
    () => (group.categories.length === 0 ? summarizeSkillProcessGroup(group.contexts, t) : null),
    [group.categories.length, group.contexts, t],
  );

  const rawTitle = useMemo(() => {
    if (skippedCount) return t('timeline.toolsWithSkipped', {count: skippedCount});
    if (group.categories.length > 0) {
      const joined = group.categories.map((c) => t(CATEGORY_KEY[c])).join(' · ');
      return group.running ? t('timeline.process.running', { label: joined }) : joined;
    }
    if (skillSummary && !group.running) return skillSummary.title;
    return group.running ? t('timeline.runningThinking') : t('timeline.thoughtLabel');
  }, [group.categories, group.running, skillSummary, skippedCount, t]);

  const rawDetail = useMemo(() => {
    if (group.running && activeTool) {
      const argPreview = extractPartialField(activeTool.rawArguments, undefined, 72);
      return argPreview ? `${activeTool.name}: ${argPreview}` : activeTool.name;
    }
    if (group.tools.length > 0) {
      return t('timeline.stepsCount', { count: group.tools.length });
    }
    return '';
  }, [activeTool, group.running, group.tools.length, t]);

  const stableTitle = useDebouncedValue(rawTitle, group.running ? 150 : 0);
  const stableDetail = useDebouncedValue(rawDetail, group.running ? 150 : 0);
  const leadIcon =
    group.categories.length > 0
      ? pickCategoryIcon(group.categories[0])
      : (skillSummary?.icon ?? <Brain size={14} />);

  const renderEntries = (): React.ReactNode =>
    group.entries.map((entry) => {
      if (entry.kind === 'reasoning') {
        return (
          <ReasoningRow
            key={entry.item.id}
            item={entry.item}
            compact={timelineDensity === 'compact'}
            onOpenFile={onOpenFile}
          />
        );
      }
      if (entry.kind === 'context') {
        return <ContextRow key={entry.item.id} item={entry.item} onOpenFile={onOpenFile} />;
      }
      return (
        <SpecializedToolRow
          key={JSON.stringify([entry.item.callId, entry.item.step, entry.item.resultSeq])}
          tool={entry.item}
          onOpenFile={onOpenFile}
          onOpenChanges={onOpenChanges}
        />
      );
    });

  const skillOnlyGroup =
    Boolean(skillSummary) &&
    group.tools.length === 0 &&
    group.reasoning.length === 0 &&
    group.contexts.every((c) => c.producer === 'skill-catalog' || c.producer === 'skill-invocation');

  if (flatUncapped || skillOnlyGroup) {
    return (
      <div className="process-group-flat" data-testid={`process-group-${group.id}`}>
        {renderEntries()}
      </div>
    );
  }

  return (
    <div className="process-group-borderless" data-testid={`process-group-${group.id}`}>
      <DisclosureRow
        icon={leadIcon}
        title={stableTitle}
        summary={stableDetail || undefined}
        running={group.running}
        expandable
        open={open}
        onToggle={() => {
          userToggledRef.current = true;
          setOpen((v) => !v);
        }}
      >
        <div
          ref={scrollBodyRef}
          className="process-group-scroll"
          data-fade-top={fadeTop ? 'true' : undefined}
          data-fade-bottom={fadeBottom ? 'true' : undefined}
        >
          {renderEntries()}
        </div>
      </DisclosureRow>
    </div>
  );
}

function TimelineTurnViewImpl({
  turn,
  toolReview,
  reviewTarget,
  reviewPending,
  progress,
  isLatestTurn,
  attachmentMetaById,
  onOpenFile,
  onOpenChanges,
  onFork,
  onRetry,
  onOpenModelsSettings,
  onEditPrompt,
}: TimelineTurnViewProps): React.JSX.Element {
  const { t, formatDuration } = useI18n();
  const { timelineDensity, autoCollapseTurns, collapseTiming, foldedReplies } = useTimelinePreferences();

  const hasProcess = turn.items.some((it) => it.kind === 'process_group');
  const terminal = [...turn.items].reverse().find(item => item.kind === 'turn_error' || item.kind === 'turn_max_tokens');
  const hasNotice = Boolean(terminal || turn.uncertainTool);
  const isTurnFoldable =
    hasProcess && !hasNotice &&
    turn.status === 'completed' &&
    !turn.hasHumanInterruption;

  const shouldAutoFold =
    autoCollapseTurns &&
    timelineDensity !== 'verbose' &&
    isTurnFoldable &&
    !(collapseTiming === 'on_next_input' && isLatestTurn);

  const [turnFolded, setTurnFolded] = useState(shouldAutoFold);

  useEffect(() => {
    setTurnFolded(shouldAutoFold);
  }, [shouldAutoFold]);

  const replies = turn.items.filter(
    (it): it is Extract<TimelineBodyItem, { kind: 'assistant_reply' }> =>
      it.kind === 'assistant_reply',
  );
  const lastReply = replies.length > 0 ? replies[replies.length - 1] : undefined;
  const lastReplyText = lastReply?.text ?? '';
  const openingPrompt = turn.userMessages
    .map((u) => u.text)
    .filter(Boolean)
    .join('\n')
    .trim();

  const invokedTurnSkills = turn.userMessages.flatMap((u) => u.invokedSkills ?? []);
  const categorySummary =
    turn.summaryCategories.map((c) => t(CATEGORY_KEY[c])).join(' · ') ||
    invokedTurnSkills.map((name) => `/${name}`).join(' · ');
  const formattedDuration = turn.durationMs !== null ? formatDuration(turn.durationMs) : null;

  const isItemFoldable = (item: TimelineBodyItem): boolean => {
    if (!isTurnFoldable) return false;
    if (item.kind === 'process_group') return true;
    if (item.kind === 'assistant_reply') {
      if (item.streaming) return false;
      return foldedReplies === 'final' && !item.isFinalAnswer;
    }
    return false;
  };

  // Partition turn.items into contiguous visible vs foldable segments while strictly preserving order
  const chronologicalSegments = useMemo(() => {
    const segs: Array<{ foldable: boolean; items: TimelineBodyItem[] }> = [];
    for (const item of turn.items) {
      if (item.kind === 'turn_error' || item.kind === 'turn_max_tokens') continue;
      const foldable = isItemFoldable(item);
      const prev = segs[segs.length - 1];
      if (prev && prev.foldable === foldable) {
        prev.items.push(item);
      } else {
        segs.push({ foldable, items: [item] });
      }
    }
    return segs;
  }, [foldedReplies, isTurnFoldable, turn.items]);

  const notice = () => (
    <TurnErrorNotice
      item={terminal}
      duration={formattedDuration}
      latest={isLatestTurn}
      lastReply={lastReplyText}
      prompt={openingPrompt}
      images={turn.userMessages.flatMap(message => message.images)}
      hasToolCalls={turn.items.some(it => it.kind === 'process_group' && it.tools.length > 0)}
      uncertain={turn.uncertainTool}
      reviewPending={reviewPending}
      toolReview={toolReview}
      progress={progress}
      onRetry={turn.uncertainTool ? undefined : onRetry}
      onOpenModelsSettings={onOpenModelsSettings}
    />
  );

  const builtInBodyItem = (item: TimelineBodyItem): React.ReactNode => {
    switch (item.kind) {
      case 'process_group':
        return (
          <ProcessGroupRow
            key={item.id}
            group={item}
            onOpenFile={onOpenFile}
            onOpenChanges={onOpenChanges}
          />
        );
      case 'assistant_reply':
        return (
          <article
            key={item.id}
            className="assistant-prose"
            data-testid={item.streaming ? 'streaming-message' : `assistant-reply-${item.seq}`}
          >
            <MarkdownBody text={item.text} onOpenFile={onOpenFile} />
            {item.streaming && <span className="streaming-caret" aria-hidden="true" />}
            {item.interrupted && !hasNotice && (
              <div className="assistant-interrupted-row">
                <span className="stopped-inline-pill">{t('timeline.stoppedBadge')}</span>
              </div>
            )}
          </article>
        );
      case 'steering':
        return (
          <div key={item.id} className="user-turn-row steering" data-testid={`steering-${item.seq}`}>
            <UserAttachments imageIds={item.images} attachmentMetaById={attachmentMetaById} />
            {item.text && (
              <article className="message-card user">
                <MarkdownBody text={item.text} onOpenFile={onOpenFile} />
              </article>
            )}
            <MessageIconActions
              variant="user"
              copyText={item.text}
              timestampMs={item.timestampMs}
              alwaysVisible={false}
              onEditPrompt={onEditPrompt && item.text ? () => onEditPrompt(item.text) : undefined}
            />
          </div>
        );
      case 'hitl_resolution': {
        const toolLabel = item.toolName || 'tool';
        const icon =
          item.decision === 'approve_once' ? (
            <Check size={13} />
          ) : item.decision === 'approve_session' ? (
            <CheckCheck size={13} />
          ) : item.decision === 'deny' ? (
            <X size={13} />
          ) : (
            <MessageCircle size={13} />
          );
        const label =
          item.decision === 'approve_once'
            ? t('hitl.decisionApprovedOnce', { tool: toolLabel })
            : item.decision === 'approve_session'
              ? t('hitl.decisionApprovedSession', { tool: toolLabel })
              : item.decision === 'deny'
                ? t('hitl.decisionDenied', { tool: toolLabel })
                : t('hitl.decisionAnswered');
        return (
          <div
            key={item.id}
            className={`hitl-resolution-row ${item.decision} ${item.pending ? 'pending' : ''}`.trim()}
            data-testid={`hitl-resolution-${item.callId ?? item.seq}`}
          >
            <span className="hitl-resolution-icon" aria-hidden="true">
              {icon}
            </span>
            <span className="hitl-resolution-label">{label}</span>
            {item.detail && <span className="hitl-resolution-detail">{item.detail}</span>}
            {item.pending && <span className="hitl-resolution-pending">{t('hitl.resolving')}</span>}
          </div>
        );
      }
      case 'compaction':
        return (
          <div key={item.id} className="compaction-divider" data-testid={`compaction-${item.seq}`}>
            <span>{t('timeline.compactionNotice', { tokens: item.shadowedTokens })}</span>
          </div>
        );
      case 'turn_error':
      case 'turn_max_tokens':
        return notice();
      case 'system':
        return (
          <div key={item.id} className="turn-system-note">
            <MarkdownBody text={item.text} variant="compact" onOpenFile={onOpenFile} />
          </div>
        );
    }
  };

  const renderBodyItem = (item: TimelineBodyItem) => (
    <SlotHost key={item.id} name="chat.message_pipeline" props={{ item }}>
      <SlotHost name="conversation.chat.node" matchKey={item.kind} props={{ item }}>
        {builtInBodyItem(item)}
      </SlotHost>
    </SlotHost>
  );

  const showTurnProcessBar =
    hasProcess &&
    !hasNotice &&
    ((turn.status !== 'running' && turn.status !== 'awaiting_human') || !isLatestTurn);

  const retryReply = !hasNotice && turn.status !== 'failed' && onRetry && openingPrompt
    ? () => onRetry(openingPrompt)
    : undefined;
  const showAssistantActions =
    turn.status !== 'running' &&
    turn.status !== 'awaiting_human' &&
    Boolean(lastReplyText || retryReply);

  return (
    <section
      className="timeline-turn"
      id={`timeline-turn-${turn.turn}`}
      data-turn-anchor={turn.turn}
      data-testid={`timeline-turn-${turn.turn}`}
    >
      {turn.trigger && <TurnTriggerRow trigger={turn.trigger} onOpenFile={onOpenFile} />}

      {turn.userMessages.map((u, idx) => (
        <div
          key={`${u.seq}-${u.pendingId ?? idx}`}
          className={`user-turn-row ${u.pending ? 'pending' : ''}`}
        >
          <UserAttachments imageIds={u.images} attachmentMetaById={attachmentMetaById} />
          {u.text && (
            <article className="message-card user">
              <MarkdownBody text={u.text} onOpenFile={onOpenFile} />
              <UserInvokedSkillChips skills={u.invokedSkills} />
            </article>
          )}
          <MessageIconActions
            variant="user"
            copyText={u.text}
            timestampMs={u.timestampMs}
            alwaysVisible={isLatestTurn && idx === turn.userMessages.length - 1}
            onEditPrompt={onEditPrompt && u.text ? () => onEditPrompt(u.text) : undefined}
          />
        </div>
      ))}

      {showTurnProcessBar &&
        (isTurnFoldable ? (
          <button
            type="button"
            className="turn-fold-bar"
            data-testid={`turn-fold-${turn.turn}`}
            aria-expanded={!turnFolded}
            onClick={() => setTurnFolded((v) => !v)}
          >
            <span className="turn-fold-label">
              {formattedDuration ? (
                <>
                  <span>{t('timeline.completedPrefix')}</span>
                  <span className="turn-fold-duration mono">{formattedDuration}</span>
                </>
              ) : (
                <span>{t('timeline.completedPrefix')}</span>
              )}
              {categorySummary && <span className="turn-fold-cats">· {categorySummary}</span>}
            </span>
            <span className="turn-fold-caret" aria-hidden="true">
              {turnFolded ? <ChevronRight size={13} /> : <ChevronDown size={13} />}
            </span>
          </button>
        ) : (
          <div
            className={`turn-fold-bar static ${turn.status}`}
            data-testid={`turn-fold-${turn.turn}`}
          >
            <span className="turn-fold-label">
              <span>
                {turn.status === 'stopped'
                  ? t('timeline.turnStopped')
                  : turn.status === 'failed'
                    ? t('timeline.turnFailed')
                    : t('timeline.completedPrefix')}
              </span>
              {formattedDuration && (
                <span className="turn-fold-duration mono">{formattedDuration}</span>
              )}
              {categorySummary && <span className="turn-fold-cats">· {categorySummary}</span>}
            </span>
          </div>
        ))}

      <TurnReviewFocus turn={turn} target={reviewTarget}>
        {chronologicalSegments.map((seg, segIdx) =>
          seg.foldable ? (
            <FoldableSegment
              key={`fold-${segIdx}`}
              folded={turnFolded}
              onReveal={() => setTurnFolded(false)}
            >
              {seg.items.map(renderBodyItem)}
            </FoldableSegment>
          ) : (
            <React.Fragment key={`vis-${segIdx}`}>{seg.items.map(renderBodyItem)}</React.Fragment>
          ),
        )}

        {terminal ? renderBodyItem(terminal) : turn.uncertainTool ? notice() : progress}
      </TurnReviewFocus>

      {(turn.modifiedFiles.length > 0 || showAssistantActions) && (
        <div className="turn-tail-bar">
          {turn.modifiedFiles.length > 0 && (
            <div className="turn-tail-deliverables">
              <button
                type="button"
                className="turn-deliverable-chip"
                onClick={() => onOpenChanges?.(turn.modifiedFiles[0]?.path)}
              >
                <FileDiff size={13} style={{ color: 'var(--success-text)' }} />
                <span>{t('timeline.modifiedFiles', { count: turn.modifiedFiles.length })}</span>
                <span style={{ color: 'var(--text-muted)' }}>· {t('timeline.reviewInSidebar')}</span>
              </button>
              <SlotHost name="conversation.chat.turnTail" props={{ turn }} />
            </div>
          )}

          {turn.modifiedFiles.length === 0 && (
            <SlotHost name="conversation.chat.turnTail" props={{ turn }} />
          )}

          {showAssistantActions && (
            <MessageIconActions
              variant="assistant"
              copyText={lastReplyText}
              timestampMs={turn.endedAtMs ?? lastReply?.timestampMs}
              alwaysVisible={isLatestTurn}
              onFork={onFork}
              onRetry={retryReply}
              usage={turn.usage}
            />
          )}
        </div>
      )}
    </section>
  );
}

export const TimelineTurnView = React.memo(TimelineTurnViewImpl);
