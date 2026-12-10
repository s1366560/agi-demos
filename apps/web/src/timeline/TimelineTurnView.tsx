import React, { useEffect, useRef, useState } from 'react';
import {
  Bot,
  Brain,
  Check,
  CheckCircle2,
  ChevronDown,
  ChevronRight,
  Copy,
  ExternalLink,
  FileCode2,
  FileDiff,
  GitFork,
  Layers,
  Loader2,
  Search,
  Terminal,
  Wrench,
  XCircle,
} from 'lucide-react';

import { MarkdownBody } from '@/components/MarkdownBody';
import { ToolCard } from '@/components/ToolCard';
import { useI18n } from '@/i18n/localeRuntime';
import { SlotHost } from '@/slots/SlotRegistry';
import { useTheme } from '@/theme/themeRuntime';

import type { I18nKey } from '@/i18n/dictionaries/en';
import type {
  ProcessCategory,
  TimelineProcessGroup,
  TimelineReasoningItem,
  TimelineToolItem,
  TimelineTurn,
} from '@/timeline/timelineAssembler';

export interface TimelineTurnViewProps {
  turn: TimelineTurn;
  isLatestTurn: boolean;
  onOpenFile?: (path: string, line?: number) => void;
  onOpenChanges?: (path?: string) => void;
  onFork?: () => void;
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

function ReasoningRow({
  item,
  compact,
}: {
  item: TimelineReasoningItem;
  compact: boolean;
}): React.JSX.Element {
  const { t, formatDuration } = useI18n();
  const [open, setOpen] = useState(false);

  const lines = item.text
    .split('\n')
    .map((l) => l.replace(/\*\*/g, '').trim())
    .filter(Boolean);
  const preview = item.streaming ? (lines[lines.length - 1] ?? '') : (lines[0] ?? '');

  return (
    <div className="reasoning-disclosure">
      <button
        type="button"
        className="reasoning-header"
        aria-expanded={open}
        onClick={() => setOpen((v) => !v)}
      >
        {open ? <ChevronDown size={13} /> : <ChevronRight size={13} />}
        <Brain size={13} />
        <span style={{ flexShrink: 0, fontWeight: 500 }}>
          {item.streaming
            ? t('timeline.thinking')
            : item.durationMs
              ? t('timeline.thoughtFor', { duration: formatDuration(item.durationMs) })
              : t('timeline.thinking').replace('...', '')}
        </span>
        {!open && !compact && preview && <span className="reasoning-preview">— {preview}</span>}
      </button>
      {open && <div className="thinking-box">{item.text}</div>}
    </div>
  );
}

function SpecializedToolRow({
  tool,
  onOpenFile,
  onOpenChanges,
}: {
  tool: TimelineToolItem;
  onOpenFile?: (path: string, line?: number) => void;
  onOpenChanges?: (path?: string) => void;
}): React.JSX.Element {
  const { t } = useI18n();
  const [expanded, setExpanded] = useState(false);
  const [subLimit, setSubLimit] = useState(20);
  const view = tool.card?.view;

  // Allow plugin-registered keyed `tool.call.toolview` override when present
  const defaultRow = (() => {
    const statusIcon =
      tool.status === 'failed' || tool.isError ? (
        <XCircle size={13} style={{ color: 'var(--danger-text)', flexShrink: 0 }} />
      ) : tool.status === 'succeeded' ? (
        <CheckCircle2 size={13} style={{ color: 'var(--success-text)', flexShrink: 0 }} />
      ) : (
        <Loader2 size={13} style={{ color: 'var(--warning-text)', flexShrink: 0 }} />
      );

    let filePath: string | null = null;
    if (view?.card === 'diff') {
      filePath = view.path;
    } else if (tool.rawArguments) {
      try {
        const parsed = JSON.parse(tool.rawArguments) as Record<string, unknown>;
        const p = parsed.path ?? parsed.file_path ?? parsed.target;
        if (typeof p === 'string' && p.trim()) filePath = p.trim();
      } catch {
        // Streaming partial JSON
      }
    }

    return (
      <div
        className={`tool-row-compact ${tool.isError || tool.status === 'failed' ? 'failed' : ''}`}
        data-testid={`timeline-tool-${tool.callId}`}
      >
        <div className="tool-row-line">
          <div className="tool-row-main">
            {view?.card === 'diff' ? (
              <FileDiff size={14} style={{ color: 'var(--success-text)', flexShrink: 0 }} />
            ) : view?.card === 'terminal' || tool.category === 'commands' ? (
              <Terminal size={14} style={{ color: 'var(--text-secondary)', flexShrink: 0 }} />
            ) : view?.card === 'search' || tool.category === 'search' ? (
              <Search size={14} style={{ color: 'var(--text-secondary)', flexShrink: 0 }} />
            ) : view?.card === 'mcp_app' ? (
              <Layers size={14} style={{ color: 'var(--violet)', flexShrink: 0 }} />
            ) : filePath ? (
              <FileCode2 size={14} style={{ color: 'var(--text-secondary)', flexShrink: 0 }} />
            ) : (
              <Wrench size={14} style={{ color: 'var(--text-secondary)', flexShrink: 0 }} />
            )}

            {view?.card === 'diff' ? (
              <>
                <button
                  type="button"
                  className="tool-row-link"
                  onClick={() => (onOpenChanges ? onOpenChanges(view.path) : onOpenFile?.(view.path))}
                  title={t('timeline.openFile', { path: view.path })}
                >
                  {view.path}
                </button>
                <span className="diff-stats">
                  <span className="diff-add">+{view.added_lines}</span>
                  <span className="diff-del">-{view.removed_lines}</span>
                </span>
              </>
            ) : view?.card === 'terminal' ? (
              <span className="mono" style={{ overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>
                $ {view.command}
                {view.exit_code !== null && ` (exit ${view.exit_code})`}
              </span>
            ) : view?.card === 'search' ? (
              <span className="mono" style={{ color: 'var(--text-secondary)' }}>
                {view.query} ({view.hit_count})
              </span>
            ) : filePath ? (
              <button
                type="button"
                className="tool-row-link"
                onClick={() => onOpenFile?.(filePath)}
                title={t('timeline.openFile', { path: filePath })}
              >
                {tool.name}: {filePath}
              </button>
            ) : (
              <span style={{ overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>
                {view?.title ?? tool.name}
              </span>
            )}
          </div>

          <div style={{ display: 'inline-flex', alignItems: 'center', gap: 5, flexShrink: 0 }}>
            {filePath && (onOpenFile || onOpenChanges) && (
              <button
                type="button"
                className="session-action-btn"
                title={t('timeline.reviewInSidebar')}
                aria-label={t('timeline.openFile', { path: filePath })}
                onClick={() =>
                  view?.card === 'diff' && onOpenChanges
                    ? onOpenChanges(filePath)
                    : onOpenFile?.(filePath)
                }
              >
                <ExternalLink size={12} />
              </button>
            )}
            {statusIcon}
            <button
              type="button"
              className="session-action-btn"
              aria-label={`${t('timeline.inspectRaw')} ${tool.name}`}
              aria-expanded={expanded}
              onClick={() => setExpanded((v) => !v)}
            >
              {expanded ? <ChevronDown size={13} /> : <ChevronRight size={13} />}
            </button>
          </div>
        </div>

        {expanded && (
          <div style={{ display: 'flex', flexDirection: 'column', gap: 6, paddingLeft: 20 }}>
            {tool.card && <ToolCard card={tool.card} />}
            {!tool.card && (tool.rawArguments || tool.outputPreview) && (
              <pre className="code-well" style={{ maxHeight: 180, overflowY: 'auto' }}>
                {tool.rawArguments ? `IN: ${tool.rawArguments}\n` : ''}
                {tool.outputPreview ? `OUT: ${tool.outputPreview}` : ''}
              </pre>
            )}
            {tool.subCalls.length > 0 && (
              <div style={{ display: 'flex', flexDirection: 'column', gap: 4 }}>
                {tool.subCalls.slice(0, subLimit).map((sub) => (
                  <SpecializedToolRow
                    key={sub.callId}
                    tool={sub}
                    onOpenFile={onOpenFile}
                    onOpenChanges={onOpenChanges}
                  />
                ))}
                {tool.subCalls.length > subLimit && (
                  <button
                    type="button"
                    className="btn ghost sm"
                    onClick={() => setSubLimit((n) => n * 2)}
                  >
                    {t('workspace.showMore', { count: tool.subCalls.length - subLimit })}
                  </button>
                )}
              </div>
            )}
          </div>
        )}
      </div>
    );
  })();

  return (
    <SlotHost
      name="tool.call.toolview"
      matchKey={tool.name}
      props={{ tool, onOpenFile, onOpenChanges }}
      fallback={defaultRow}
    />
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
  const { timelineDensity } = useTheme();
  const flatUncapped =
    timelineDensity === 'verbose' || (timelineDensity === 'detailed' && group.running);
  const [open, setOpen] = useState(flatUncapped || group.running);

  useEffect(() => {
    if (flatUncapped) setOpen(true);
  }, [flatUncapped]);

  const summary =
    group.categories.length > 0
      ? group.categories.map((c) => t(CATEGORY_KEY[c])).join(' · ')
      : t('timeline.thinking');

  const body = (
    <div className={`process-group-body ${flatUncapped ? 'uncapped' : ''}`}>
      {group.reasoning.map((r) => (
        <ReasoningRow key={r.id} item={r} compact={timelineDensity === 'compact'} />
      ))}
      {group.tools.map((tool) => (
        <SpecializedToolRow
          key={tool.callId}
          tool={tool}
          onOpenFile={onOpenFile}
          onOpenChanges={onOpenChanges}
        />
      ))}
    </div>
  );

  if (flatUncapped) {
    return <div data-testid={`process-group-${group.id}`}>{body}</div>;
  }

  return (
    <div className="process-group-box" data-testid={`process-group-${group.id}`}>
      <button
        type="button"
        className="process-group-header"
        aria-expanded={open}
        onClick={() => setOpen((v) => !v)}
      >
        <span style={{ display: 'inline-flex', alignItems: 'center', gap: 8, minWidth: 0 }}>
          {open ? <ChevronDown size={14} /> : <ChevronRight size={14} />}
          {group.running && <span className="status-dot warn" />}
          <span style={{ overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>
            {group.running ? t('timeline.process.running', { label: summary }) : summary}
          </span>
        </span>
        {group.tools.length > 0 && (
          <span className="mono" style={{ fontSize: 11.5, color: 'var(--text-muted)', flexShrink: 0 }}>
            {t('timeline.stepsCount', { count: group.tools.length })}
          </span>
        )}
      </button>
      {open && body}
    </div>
  );
}

export function TimelineTurnView({
  turn,
  isLatestTurn,
  onOpenFile,
  onOpenChanges,
  onFork,
}: TimelineTurnViewProps): React.JSX.Element {
  const { t, formatDuration } = useI18n();
  const { timelineDensity, autoCollapseTurns, collapseTiming } = useTheme();
  const [copied, setCopied] = useState(false);

  const hasProcess = turn.items.some((it) => it.kind === 'process_group');
  const canFoldTurn =
    autoCollapseTurns &&
    timelineDensity !== 'verbose' &&
    hasProcess &&
    turn.status === 'completed' &&
    !turn.hasHumanInterruption &&
    !(collapseTiming === 'on_next_input' && isLatestTurn);

  const [turnFolded, setTurnFolded] = useState(canFoldTurn);
  const hiddenContainerRef = useRef<HTMLDivElement | null>(null);

  useEffect(() => {
    setTurnFolded(canFoldTurn);
  }, [canFoldTurn]);

  // Support Ctrl+F searchable folding via `beforematch`
  useEffect(() => {
    const el = hiddenContainerRef.current;
    if (!el) return;
    const onBeforeMatch = (): void => setTurnFolded(false);
    el.addEventListener('beforematch', onBeforeMatch);
    return () => el.removeEventListener('beforematch', onBeforeMatch);
  }, []);

  const replies = turn.items.filter((it) => it.kind === 'assistant_reply');
  const lastReplyText =
    replies.length > 0 && replies[replies.length - 1].kind === 'assistant_reply'
      ? (replies[replies.length - 1] as { text: string }).text
      : '';

  const categorySummary = turn.summaryCategories.map((c) => t(CATEGORY_KEY[c])).join(' · ');
  const durationLabel =
    turn.durationMs !== null
      ? t('timeline.turnCompleted', { duration: formatDuration(turn.durationMs) })
      : turn.status === 'stopped'
        ? t('timeline.turnStopped')
        : turn.status === 'failed'
          ? t('timeline.turnFailed')
          : t('timeline.turnRunning');

  const handleCopyReply = (): void => {
    if (lastReplyText && typeof navigator !== 'undefined' && navigator.clipboard?.writeText) {
      void navigator.clipboard.writeText(lastReplyText).catch(() => {});
    }
    setCopied(true);
    setTimeout(() => setCopied(false), 1400);
  };

  const processItems = turn.items.filter((it) => it.kind === 'process_group');
  const nonProcessItems = turn.items.filter((it) => it.kind !== 'process_group');

  return (
    <section
      className="timeline-turn"
      id={`timeline-turn-${turn.turn}`}
      data-testid={`timeline-turn-${turn.turn}`}
    >
      {turn.userMessages.map((u) => (
        <article key={u.seq} className="message-card user">
          <MarkdownBody text={u.text} onOpenFile={onOpenFile} />
        </article>
      ))}

      {hasProcess && (turn.status !== 'running' || !isLatestTurn) && (
        <button
          type="button"
          className="turn-fold-bar"
          data-testid={`turn-fold-${turn.turn}`}
          aria-expanded={!turnFolded}
          onClick={() => setTurnFolded((v) => !v)}
        >
          {turnFolded ? <ChevronRight size={13} /> : <ChevronDown size={13} />}
          <span>{durationLabel}</span>
          {categorySummary && (
            <span style={{ color: 'var(--text-muted)' }}>· {categorySummary}</span>
          )}
        </button>
      )}

      {processItems.length > 0 && (
        <div
          ref={hiddenContainerRef}
          // React 19 passes `until-found` cleanly; cast keeps strict TS happy
          hidden={(turnFolded ? 'until-found' : undefined) as unknown as boolean}
          style={{ display: turnFolded ? undefined : 'flex', flexDirection: 'column', gap: 10 }}
        >
          {processItems.map((item) =>
            item.kind === 'process_group' ? (
              <ProcessGroupRow
                key={item.id}
                group={item}
                onOpenFile={onOpenFile}
                onOpenChanges={onOpenChanges}
              />
            ) : null,
          )}
        </div>
      )}

      {nonProcessItems.map((item) => {
        if (item.kind === 'assistant_reply') {
          return (
            <article
              key={item.id}
              className="message-card assistant"
              data-testid={item.streaming ? 'streaming-message' : undefined}
            >
              <span className="assistant-avatar" aria-hidden="true">
                <Bot size={14} />
              </span>
              <div className="assistant-content">
                <div className="message-meta">
                  <span>{item.streaming ? 'assistant · streaming' : 'assistant'}</span>
                  {item.seq !== Number.MAX_SAFE_INTEGER && (
                    <span className="mono">#{item.seq}</span>
                  )}
                </div>
                <MarkdownBody text={item.text} onOpenFile={onOpenFile} />
              </div>
            </article>
          );
        }
        if (item.kind === 'compaction') {
          return (
            <div key={item.id} className="pill neutral" style={{ alignSelf: 'center' }}>
              {t('timeline.compactionNotice', { tokens: item.shadowedTokens })}
            </div>
          );
        }
        if (item.kind === 'steer') {
          return (
            <div key={item.id} className="pill warn" style={{ alignSelf: 'flex-end' }}>
              {t('timeline.steerNotice')}: {item.text}
            </div>
          );
        }
        if (item.kind === 'system') {
          return (
            <div key={item.id} className="card" style={{ padding: '10px 14px', fontSize: 12.5 }}>
              <MarkdownBody text={item.text} onOpenFile={onOpenFile} />
            </div>
          );
        }
        return null;
      })}

      {(turn.modifiedFiles.length > 0 || (turn.status !== 'running' && lastReplyText)) && (
        <div className="turn-tail-bar">
          <div style={{ display: 'inline-flex', alignItems: 'center', gap: 8, flexWrap: 'wrap' }}>
            {turn.modifiedFiles.length > 0 && (
              <button
                type="button"
                className="turn-deliverable-chip"
                onClick={() => onOpenChanges?.(turn.modifiedFiles[0]?.path)}
              >
                <FileDiff size={13} style={{ color: 'var(--success-text)' }} />
                <span>{t('timeline.modifiedFiles', { count: turn.modifiedFiles.length })}</span>
                <span style={{ color: 'var(--text-muted)' }}>· {t('timeline.reviewInSidebar')}</span>
              </button>
            )}
            <SlotHost name="conversation.chat.turnTail" props={{ turn }} />
          </div>

          {turn.status !== 'running' && lastReplyText && (
            <div className="turn-actions">
              <button
                type="button"
                className="session-action-btn"
                title={copied ? t('common.copied') : t('common.copy')}
                aria-label={t('common.copy')}
                onClick={handleCopyReply}
              >
                {copied ? <Check size={13} /> : <Copy size={13} />}
              </button>
              {onFork && (
                <button
                  type="button"
                  className="session-action-btn"
                  title={t('timeline.forkTurn')}
                  aria-label={t('timeline.forkTurn')}
                  onClick={onFork}
                >
                  <GitFork size={13} />
                </button>
              )}
            </div>
          )}
        </div>
      )}
    </section>
  );
}
