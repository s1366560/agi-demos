import React, { useLayoutEffect, useMemo, useRef, useState } from 'react';
import {
  ChevronDown,
  ChevronRight,
  Code2,
  FileCode2,
  FileDiff,
  Globe,
  Layers,
  Search,
  Terminal,
  Wrench,
} from 'lucide-react';

import { useI18n } from '@agistack/plugin-ui-sdk';
import { SlotHost } from '@agistack/plugin-ui-sdk';
import { useReviewFocus } from './reviewFocus';
import { TextShimmer } from './MessagePrimitives';
import {
  extractPartialByteSize,
  extractPartialField,
  extractPartialString,
  formatByteSize,
  scanTopLevelPartialStrings,
} from './partialJson';
import { SkillToolRow } from './SkillTimelineViews';
import {
  DiffBlockBody,
  GenericToolBody,
  ReadBlockBody,
  SearchBlockBody,
  TerminalBlockBody,
  ToolCopyButton,
} from './ToolBlockBodies';

import type { TimelineToolItem } from './timelineExtractors';

export interface ToolRowProps {
  tool: TimelineToolItem;
  onOpenFile?: (path: string, line?: number) => void;
  onOpenChanges?: (path?: string) => void;
}

/**
 * Core borderless 24px disclosure row primitive matching deepseek-harness `DisclosureRow`.
 * Shows semantic icon at rest and smoothly crossfades to chevron on hover or open.
 */
export function DisclosureRow({
  icon,
  title,
  summary,
  trailing,
  running = false,
  failed = false,
  awaiting = false,
  expandable = true,
  open = false,
  sticky = false,
  onToggle,
  testId,
  ariaLabel,
  children,
}: {
  icon: React.ReactNode;
  title: React.ReactNode;
  summary?: React.ReactNode;
  trailing?: React.ReactNode;
  running?: boolean;
  failed?: boolean;
  awaiting?: boolean;
  expandable?: boolean;
  open?: boolean;
  sticky?: boolean;
  onToggle?: () => void;
  testId?: string;
  ariaLabel?: string;
  children?: React.ReactNode;
}): React.JSX.Element {
  const rowContent = (
    <>
      <span className={`disclosure-lead ${expandable ? 'swappable' : ''}`} aria-hidden="true">
        <span className="disclosure-icon">{icon}</span>
        {expandable && (
          <span className="disclosure-chevron">
            {open ? <ChevronDown size={14} /> : <ChevronRight size={14} />}
          </span>
        )}
      </span>
      <span className="disclosure-title">
        {running ? <TextShimmer active>{title}</TextShimmer> : title}
      </span>
      {summary && (
        <>
          <span className="disclosure-dot" aria-hidden="true" />
          <span className="disclosure-summary">{summary}</span>
        </>
      )}
      {trailing && <span className="disclosure-trailing">{trailing}</span>}
    </>
  );

  return (
    <div
      className={`disclosure-row ${open ? 'open' : ''} ${failed ? 'failed' : ''} ${awaiting ? 'awaiting' : ''}`.trim()}
      data-testid={testId}
    >
      {expandable && onToggle ? (
        <div
          role="button"
          tabIndex={0}
          className={`disclosure-header ${sticky ? 'sticky' : ''}`}
          aria-expanded={open}
          aria-label={ariaLabel}
          onClick={onToggle}
          onKeyDown={(ev) => {
            if (ev.target !== ev.currentTarget) return;
            if (ev.key === 'Enter' || ev.key === ' ') {
              ev.preventDefault();
              onToggle();
            }
          }}
        >
          {rowContent}
        </div>
      ) : (
        <div className="disclosure-header static">{rowContent}</div>
      )}
      {open && children}
    </div>
  );
}

function ProgramCallBranchBody({
  tool,
  onOpenFile,
  onOpenChanges,
}: ToolRowProps): React.JSX.Element {
  const { t } = useI18n();
  const [sourceOpen, setSourceOpen] = useState(false);
  const [subLimit, setSubLimit] = useState(20);
  const sourceCode = useMemo(
    () => extractPartialString(tool.rawArguments, 'code') ?? extractPartialString(tool.rawArguments, 'script'),
    [tool.rawArguments],
  );

  return (
    <div className="program-call-branch" data-testid={`program-branch-${tool.callId}`}>
      {sourceCode && (
        <DisclosureRow
          icon={<Code2 size={14} />}
          title={t('timeline.tool.sourceCode')}
          open={sourceOpen}
          onToggle={() => setSourceOpen((v) => !v)}
        >
          <div className="tool-block">
            <div className="tool-block-toolbar">
              <span className="mono tool-block-meta">js</span>
              <ToolCopyButton text={sourceCode} />
            </div>
            <pre className="tool-io-scroll mono">{sourceCode}</pre>
          </div>
        </DisclosureRow>
      )}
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
          className="tool-fold-more-btn mono"
          onClick={() => setSubLimit((n) => n + 20)}
        >
          {t('workspace.showMore', { count: tool.subCalls.length - subLimit })}
        </button>
      )}
      {tool.outputPreview && (
        <div className="tool-block">
          <div className="tool-io-section">
            <div className="tool-io-label mono">{t('timeline.tool.outputLabel')}</div>
            <pre className="tool-io-scroll mono">{tool.outputPreview}</pre>
          </div>
        </div>
      )}
    </div>
  );
}

function pickToolIcon(tool: TimelineToolItem): React.ReactNode {
  const view = tool.card?.view;
  if (view?.card === 'diff' || tool.category === 'edit' || tool.category === 'write') {
    return <FileDiff size={14} />;
  }
  if (view?.card === 'terminal' || tool.category === 'commands') {
    return <Terminal size={14} />;
  }
  if (view?.card === 'search' || tool.category === 'search') {
    return <Search size={14} />;
  }
  if (tool.category === 'code') {
    return <Code2 size={14} />;
  }
  if (tool.category === 'web') {
    return <Globe size={14} />;
  }
  if (view?.card === 'mcp_app') {
    return <Layers size={14} />;
  }
  if (tool.category === 'read') {
    return <FileCode2 size={14} />;
  }
  return <Wrench size={14} />;
}

/**
 * Quiet Studio borderless tool call row aligned 1:1 with deepseek-harness `ui-tool`.
 * Supports `preparing` (non-expandable streaming argument preview + byte size),
 * `running` (TextShimmer), quiet `succeeded` (zero green checkmarks), `stopped`, and `failed`.
 */
export function SpecializedToolRow({
  tool,
  onOpenFile,
  onOpenChanges,
}: ToolRowProps): React.JSX.Element {
  const { t } = useI18n();
  const [expanded, setExpanded] = useState(false);
  const focus = useReviewFocus();
  const token = focus?.selected === tool ? focus.token : undefined;
  const row = useRef<HTMLDivElement>(null);
  useLayoutEffect(() => {
    if (!token) return;
    setExpanded(true);
    const header = row.current?.querySelector<HTMLElement>('.disclosure-header');
    if (!header) return;
    header.focus({preventScroll:true});
    // Wait for the expanded row, paged-history anchoring and initial session
    // scroll restoration to commit. Do not steal focus after another selection.
    const scroll = () => {
      if (document.activeElement === header) header.scrollIntoView?.({block:'center'});
    };
    if (typeof requestAnimationFrame === 'undefined') return scroll();
    const frame = requestAnimationFrame(scroll);
    return () => cancelAnimationFrame(frame);
  }, [token]);

  const skipped = tool.status === 'skipped';
  const view = skipped ? undefined : tool.card?.view;
  const isPreparing = tool.status === 'preparing';
  const isRunning = tool.status === 'running' || isPreparing;
  const isAwaitingHuman = tool.status === 'awaiting_human';
  const isFailed = !isAwaitingHuman && (tool.status === 'failed' || tool.isError);
  const isStopped = tool.status === 'stopped' || Boolean(tool.isAborted);

  const parsedFields = useMemo(
    () => (tool.rawArguments ? scanTopLevelPartialStrings(tool.rawArguments) : {}),
    [tool.rawArguments],
  );

  const filePath = useMemo(() => {
    if (view?.card === 'diff') return view.path;
    const raw =
      parsedFields.file_path ??
      parsedFields.filepath ??
      parsedFields.path ??
      parsedFields.target ??
      parsedFields.filename ??
      parsedFields.file;
    return raw && raw.trim() ? raw.trim() : null;
  }, [parsedFields, view]);

  const startLine = useMemo(() => {
    const raw = parsedFields.offset ?? parsedFields.line ?? parsedFields.start_line;
    if (!raw) return undefined;
    const num = Number(raw);
    return Number.isFinite(num) && num > 0 ? num : undefined;
  }, [parsedFields]);

  const command = useMemo(() => {
    if (view?.card === 'terminal') return view.command;
    return parsedFields.command ?? parsedFields.cmd ?? '';
  }, [parsedFields, view]);

  const partialByteSize = useMemo(() => {
    if (tool.category !== 'edit' && tool.category !== 'write') return null;
    return extractPartialByteSize(tool.rawArguments);
  }, [tool.category, tool.rawArguments]);

  const summaryNode = useMemo<React.ReactNode>(() => {
    if (view?.card === 'diff' || ((tool.category === 'edit' || tool.category === 'write') && filePath)) {
      const target = view?.card === 'diff' ? view.path : (filePath ?? '');
      return (
        <button
          type="button"
          className="disclosure-file-link mono"
          onClick={(ev) => {
            ev.stopPropagation();
            if (onOpenChanges) onOpenChanges(target);
            else onOpenFile?.(target);
          }}
          title={t('timeline.openFile', { path: target })}
        >
          {target}
        </button>
      );
    }

    if (tool.category === 'read' && filePath) {
      return (
        <button
          type="button"
          className="disclosure-file-link mono"
          onClick={(ev) => {
            ev.stopPropagation();
            onOpenFile?.(filePath, startLine);
          }}
          title={t('timeline.openFile', { path: filePath })}
        >
          {filePath}
          {startLine ? `:${startLine}` : ''}
        </button>
      );
    }

    if (view?.card === 'terminal' || tool.category === 'commands') {
      const desc = parsedFields.description?.trim();
      if (desc) return desc;
      const firstLine = command.split('\n')[0]?.trim() ?? '';
      return firstLine ? <span className="mono">{firstLine}</span> : null;
    }

    if (view?.card === 'search') {
      return (
        <span className="mono">
          {view.query} ({view.hit_count})
        </span>
      );
    }

    if (tool.category === 'web' && parsedFields.url) {
      const url = parsedFields.url.trim();
      return (
        <a
          className="disclosure-file-link"
          href={url}
          target="_blank"
          rel="noreferrer"
          onClick={(ev) => ev.stopPropagation()}
        >
          {url}
        </a>
      );
    }

    if (tool.category === 'code' && tool.subCalls.length > 0) {
      return t('timeline.tool.subCallsCount', { count: tool.subCalls.length });
    }

    const preview = extractPartialField(tool.rawArguments);
    if (preview) return <span className="mono">{preview}</span>;
    if (view?.card === 'generic' && view.summary) return view.summary;
    return null;
  }, [command, filePath, onOpenChanges, onOpenFile, parsedFields, startLine, t, tool, view]);

  const trailingNode = useMemo<React.ReactNode>(() => {
    if (skipped) return <span className="stopped-inline-pill">{t('timeline.tool.skipped')}</span>;
    const items: React.ReactNode[] = [];

    if (isPreparing && partialByteSize) {
      items.push(
        <span key="bytes" className="tool-trailing-muted mono">
          {formatByteSize(partialByteSize)}
        </span>,
      );
    }

    if (view?.card === 'diff') {
      items.push(
        <span key="diff" className="tool-diff-stat mono">
          <span className="stat-add">+{view.added_lines}</span>
          <span className="stat-del">-{view.removed_lines}</span>
        </span>,
      );
    }

    if (view?.card === 'terminal' && view.exit_code !== null && view.exit_code !== 0) {
      items.push(
        <span key="exit" className="exit-code-badge mono">
          <span className="exit-code-dot" aria-hidden="true" />
          {t('timeline.tool.exitCode', { code: view.exit_code })}
        </span>,
      );
    }

    if (isAwaitingHuman) {
      items.push(
        <span key="awaiting" className="tool-awaiting-pill" data-testid="tool-awaiting-pill">
          {tool.name === 'ask_user' ? t('timeline.awaitingAnswer') : t('timeline.awaitingApproval')}
        </span>,
      );
    } else if (tool.hitlDecision) {
      const decisionLabel =
        tool.hitlDecision === 'approve_once'
          ? t('hitl.resolvedApproveOnce')
          : tool.hitlDecision === 'approve_session'
            ? t('hitl.resolvedApproveSession')
            : tool.hitlDecision === 'deny'
              ? t('hitl.resolvedDeny')
              : t('hitl.resolvedAnswer');
      items.push(
        <span
          key="hitl-resolved"
          className={`tool-resolved-pill ${tool.hitlDecision === 'deny' ? 'denied' : 'approved'}`}
        >
          {decisionLabel}
        </span>,
      );
    }

    if (isStopped && tool.hitlDecision !== 'deny') {
      items.push(
        <span key="stopped" className="stopped-inline-pill">
          {t('timeline.stoppedBadge')}
        </span>,
      );
    }

    return items.length > 0 ? <>{items}</> : null;
  }, [skipped, isAwaitingHuman, isPreparing, isStopped, partialByteSize, t, tool.hitlDecision, tool.name, view]);

  const isProgramCall = tool.category === 'code' || tool.subCalls.length > 0;
  const activeSubCall =
    isProgramCall && !expanded && isRunning && tool.subCalls.length > 0
      ? tool.subCalls[tool.subCalls.length - 1]
      : null;

  const renderExpandedBody = (): React.ReactNode => {
    if (skipped) return <pre className="mono">{command ?? tool.rawArguments}</pre>;
    if (isProgramCall) {
      return (
        <ProgramCallBranchBody
          tool={tool}
          onOpenFile={onOpenFile}
          onOpenChanges={onOpenChanges}
        />
      );
    }
    if (view?.card === 'diff' || tool.category === 'edit' || tool.category === 'write') {
      return (
        <DiffBlockBody
          tool={tool}
          filePath={filePath}
          onOpenChanges={onOpenChanges}
          onOpenFile={onOpenFile}
        />
      );
    }
    if (view?.card === 'terminal' || tool.category === 'commands') {
      return <TerminalBlockBody tool={tool} command={command} />;
    }
    if (view?.card === 'search' || tool.category === 'search') {
      return <SearchBlockBody tool={tool} onOpenFile={onOpenFile} />;
    }
    if (tool.category === 'read') {
      return (
        <ReadBlockBody
          tool={tool}
          filePath={filePath}
          startLine={startLine}
          onOpenFile={onOpenFile}
        />
      );
    }
    return <GenericToolBody tool={tool} />;
  };

  const defaultRow =
    tool.name === 'skill' ? (
      <SkillToolRow tool={tool} onOpenFile={onOpenFile} />
    ) : (
      <div className="tool-item-wrap" ref={row} data-review-target={token ? true : undefined}>
        <DisclosureRow
          icon={pickToolIcon(tool)}
          title={view?.title && !filePath ? view.title : tool.name}
          summary={summaryNode}
          trailing={trailingNode}
          running={isRunning}
          failed={isFailed && !tool.unknownOutcome}
          awaiting={isAwaitingHuman}
          expandable={!isPreparing}
          open={!isPreparing && expanded}
          onToggle={() => setExpanded((v) => !v)}
          testId={`timeline-tool-${tool.callId}`}
          ariaLabel={`${t('timeline.inspectRaw')} ${tool.name}`}
        >
          <div className="disclosure-indent-body">{renderExpandedBody()}</div>
        </DisclosureRow>

        {activeSubCall && (
          <div className="current-subcall-row" aria-hidden="true">
            <span className="current-subcall-dot" />
            <TextShimmer active className="mono">
              {activeSubCall.name}
              {extractPartialField(activeSubCall.rawArguments)
                ? ` · ${extractPartialField(activeSubCall.rawArguments)}`
                : ''}
            </TextShimmer>
          </div>
        )}
      </div>
    );

  return (
    <SlotHost
      name="tool.call.toolview"
      matchKey={tool.name}
      props={{ tool, onOpenFile, onOpenChanges }}
      fallback={defaultRow}
    />
  );
}
