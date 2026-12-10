import React, { useMemo, useState } from 'react';
import { Check, Copy, WrapText } from 'lucide-react';

import { ToolCard } from '@/components/ToolCard';
import { useI18n } from '@/i18n/localeRuntime';
import { scanTopLevelPartialStrings } from '@/timeline/partialJson';

import type { TimelineToolItem } from '@/timeline/timelineExtractors';

function stripAnsi(raw: string): string {
  // eslint-disable-next-line no-control-regex
  return raw.replace(/\x1b\[[0-9;]*[a-zA-Z]/g, '');
}

function parseLineNumberedLines(raw: string, startOffset = 1): Array<{ num: number; text: string }> {
  const rawLines = raw.replace(/\r\n/g, '\n').split('\n');
  return rawLines.map((line, idx) => {
    const numbered = line.match(/^\s*(\d+)[→|\t:](.*)$/);
    if (numbered) {
      return { num: Number(numbered[1]), text: numbered[2] };
    }
    return { num: startOffset + idx, text: line };
  });
}

function computeTruncatedSlice<T>(
  items: readonly T[],
  cap: number,
  showAll: boolean,
): { head: readonly T[]; tail: readonly T[]; hiddenCount: number } {
  if (showAll || items.length <= cap) {
    return { head: items, tail: [], hiddenCount: 0 };
  }
  const headCount = Math.ceil(cap / 2);
  const tailCount = Math.floor(cap / 2);
  return {
    head: items.slice(0, headCount),
    tail: items.slice(items.length - tailCount),
    hiddenCount: items.length - headCount - tailCount,
  };
}

export function ToolCopyButton({ text }: { text: string }): React.JSX.Element {
  const { t } = useI18n();
  const [copied, setCopied] = useState(false);

  const handleCopy = (): void => {
    if (text && typeof navigator !== 'undefined' && navigator.clipboard?.writeText) {
      void navigator.clipboard.writeText(text).catch(() => {});
    }
    setCopied(true);
    setTimeout(() => setCopied(false), 1400);
  };

  return (
    <button type="button" className="tool-mini-btn" onClick={handleCopy}>
      {copied ? <Check size={11} /> : <Copy size={11} />}
      <span>{copied ? t('common.copied') : t('common.copy')}</span>
    </button>
  );
}

export function ReadBlockBody({
  tool,
  filePath,
  startLine,
  onOpenFile,
}: {
  tool: TimelineToolItem;
  filePath: string | null;
  startLine?: number;
  onOpenFile?: (path: string, line?: number) => void;
}): React.JSX.Element {
  const { t } = useI18n();
  const [showAll, setShowAll] = useState(false);
  const [wrapped, setWrapped] = useState(false);

  const content = tool.outputPreview ?? '';
  const lines = useMemo(
    () => (content ? parseLineNumberedLines(content, startLine ?? 1) : []),
    [content, startLine],
  );
  const { head, tail, hiddenCount } = computeTruncatedSlice(lines, 8, showAll);

  return (
    <div className="tool-block read-block" data-testid={`tool-body-read-${tool.callId}`}>
      <div className="tool-block-toolbar">
        <span className="mono tool-block-meta">
          {filePath ? (
            onOpenFile ? (
              <button
                type="button"
                className="tool-inline-link mono"
                onClick={() => onOpenFile(filePath, startLine)}
              >
                {filePath}
                {startLine ? `:${startLine}` : ''}
              </button>
            ) : (
              filePath
            )
          ) : (
            tool.name
          )}
          {lines.length > 0 && ` · ${lines.length}L`}
        </span>
        <div className="tool-block-actions">
          <button
            type="button"
            className={`tool-mini-btn ${wrapped ? 'active' : ''}`}
            onClick={() => setWrapped((v) => !v)}
          >
            <WrapText size={11} />
            <span>{t('timeline.tool.wrap')}</span>
          </button>
          {content && <ToolCopyButton text={content} />}
        </div>
      </div>

      {lines.length === 0 ? (
        <div className="tool-block-empty">{t('timeline.tool.noOutput')}</div>
      ) : (
        <div className={`tool-code-lines ${wrapped ? 'wrap' : ''}`}>
          {head.map((ln, idx) => (
            <div key={`h-${idx}`} className="tool-code-line">
              <span className="tool-line-num mono">{ln.num}</span>
              <span className="tool-line-text mono">{ln.text || ' '}</span>
            </div>
          ))}
          {hiddenCount > 0 && (
            <button
              type="button"
              className="tool-fold-more-btn mono"
              onClick={() => setShowAll(true)}
            >
              {t('timeline.tool.foldedLines', { count: hiddenCount })} ·{' '}
              {t('timeline.tool.showAllLines', { count: lines.length })}
            </button>
          )}
          {tail.map((ln, idx) => (
            <div key={`t-${idx}`} className="tool-code-line">
              <span className="tool-line-num mono">{ln.num}</span>
              <span className="tool-line-text mono">{ln.text || ' '}</span>
            </div>
          ))}
          {showAll && lines.length > 8 && (
            <button
              type="button"
              className="tool-fold-more-btn mono"
              onClick={() => setShowAll(false)}
            >
              {t('timeline.tool.collapseLines')}
            </button>
          )}
        </div>
      )}
    </div>
  );
}

interface DiffLine {
  kind: 'add' | 'del' | 'hunk' | 'ctx';
  text: string;
}

function buildDiffLines(tool: TimelineToolItem): DiffLine[] {
  const fields = tool.rawArguments ? scanTopLevelPartialStrings(tool.rawArguments) : {};
  const lines: DiffLine[] = [];

  const patch = fields.patch ?? fields.diff;
  if (patch) {
    for (const raw of patch.replace(/\r\n/g, '\n').split('\n')) {
      if (raw.startsWith('@@') || raw.startsWith('+++') || raw.startsWith('---')) {
        lines.push({ kind: 'hunk', text: raw });
      } else if (raw.startsWith('+')) {
        lines.push({ kind: 'add', text: raw });
      } else if (raw.startsWith('-')) {
        lines.push({ kind: 'del', text: raw });
      } else {
        lines.push({ kind: 'ctx', text: raw });
      }
    }
    return lines;
  }

  const oldStr = fields.old_string ?? fields.old_str ?? fields.search;
  const newStr = fields.new_string ?? fields.new_str ?? fields.replace ?? fields.content;
  if (oldStr) {
    for (const l of oldStr.replace(/\r\n/g, '\n').split('\n')) {
      lines.push({ kind: 'del', text: `- ${l}` });
    }
  }
  if (newStr) {
    for (const l of newStr.replace(/\r\n/g, '\n').split('\n')) {
      lines.push({ kind: 'add', text: `+ ${l}` });
    }
  }
  if (lines.length === 0 && tool.outputPreview) {
    for (const raw of tool.outputPreview.replace(/\r\n/g, '\n').split('\n')) {
      if (raw.startsWith('+')) lines.push({ kind: 'add', text: raw });
      else if (raw.startsWith('-')) lines.push({ kind: 'del', text: raw });
      else if (raw.startsWith('@@')) lines.push({ kind: 'hunk', text: raw });
      else lines.push({ kind: 'ctx', text: raw });
    }
  }
  return lines;
}

export function DiffBlockBody({
  tool,
  filePath,
  onOpenChanges,
  onOpenFile,
}: {
  tool: TimelineToolItem;
  filePath: string | null;
  onOpenChanges?: (path?: string) => void;
  onOpenFile?: (path: string, line?: number) => void;
}): React.JSX.Element {
  const { t } = useI18n();
  const [showAll, setShowAll] = useState(false);
  const diffLines = useMemo(() => buildDiffLines(tool), [tool]);
  const { head, tail, hiddenCount } = computeTruncatedSlice(diffLines, 9, showAll);

  return (
    <div className="tool-block diff-block" data-testid={`tool-body-diff-${tool.callId}`}>
      <div className="tool-block-toolbar">
        <span className="mono tool-block-meta">{filePath ?? tool.name}</span>
        <div className="tool-block-actions">
          {filePath && (onOpenChanges || onOpenFile) && (
            <button
              type="button"
              className="tool-mini-btn"
              onClick={() => (onOpenChanges ? onOpenChanges(filePath) : onOpenFile?.(filePath))}
            >
              <span>{t('timeline.reviewInSidebar')}</span>
            </button>
          )}
          {diffLines.length > 0 && (
            <ToolCopyButton text={diffLines.map((l) => l.text).join('\n')} />
          )}
        </div>
      </div>

      {diffLines.length === 0 ? (
        <div className="tool-block-empty">{tool.outputPreview || t('timeline.tool.noOutput')}</div>
      ) : (
        <div className="tool-diff-lines">
          {head.map((ln, idx) => (
            <div key={`h-${idx}`} className={`tool-diff-line ${ln.kind} mono`}>
              {ln.text || ' '}
            </div>
          ))}
          {hiddenCount > 0 && (
            <button
              type="button"
              className="tool-fold-more-btn mono"
              onClick={() => setShowAll(true)}
            >
              {t('timeline.tool.foldedLines', { count: hiddenCount })} ·{' '}
              {t('timeline.tool.showAllLines', { count: diffLines.length })}
            </button>
          )}
          {tail.map((ln, idx) => (
            <div key={`t-${idx}`} className={`tool-diff-line ${ln.kind} mono`}>
              {ln.text || ' '}
            </div>
          ))}
          {showAll && diffLines.length > 9 && (
            <button
              type="button"
              className="tool-fold-more-btn mono"
              onClick={() => setShowAll(false)}
            >
              {t('timeline.tool.collapseLines')}
            </button>
          )}
        </div>
      )}
    </div>
  );
}

export function TerminalBlockBody({
  tool,
  command,
}: {
  tool: TimelineToolItem;
  command: string;
}): React.JSX.Element {
  const { t } = useI18n();
  const cleanOut = useMemo(
    () => (tool.outputPreview ? stripAnsi(tool.outputPreview) : ''),
    [tool.outputPreview],
  );

  return (
    <div className="tool-block terminal-block" data-testid={`tool-body-terminal-${tool.callId}`}>
      <div className="tool-terminal-cmd-bar">
        <code className="mono tool-terminal-cmd">$ {command || tool.name}</code>
        <ToolCopyButton text={cleanOut || command} />
      </div>
      <pre className="tool-terminal-output mono">
        {cleanOut || t('timeline.tool.noOutput')}
      </pre>
    </div>
  );
}

export function SearchBlockBody({
  tool,
  onOpenFile,
}: {
  tool: TimelineToolItem;
  onOpenFile?: (path: string, line?: number) => void;
}): React.JSX.Element {
  const { t } = useI18n();
  const [showAll, setShowAll] = useState(false);

  const lines = useMemo(
    () =>
      (tool.outputPreview ?? '')
        .replace(/\r\n/g, '\n')
        .split('\n')
        .filter((l) => l.trim().length > 0),
    [tool.outputPreview],
  );
  const { head, tail, hiddenCount } = computeTruncatedSlice(lines, 8, showAll);

  const renderSearchLine = (line: string, key: string): React.JSX.Element => {
    const hit = line.match(/^([\w./@+-]+):(\d+):(.*)$/);
    if (hit && onOpenFile) {
      return (
        <div key={key} className="tool-search-line mono">
          <button
            type="button"
            className="tool-inline-link mono"
            onClick={() => onOpenFile(hit[1], Number(hit[2]))}
          >
            {hit[1]}:{hit[2]}
          </button>
          <span className="tool-search-snippet">{hit[3]}</span>
        </div>
      );
    }
    return (
      <div key={key} className="tool-search-line mono">
        {line}
      </div>
    );
  };

  return (
    <div className="tool-block search-block" data-testid={`tool-body-search-${tool.callId}`}>
      {lines.length === 0 ? (
        <div className="tool-block-empty">{t('timeline.tool.noOutput')}</div>
      ) : (
        <div className="tool-search-list">
          {head.map((l, idx) => renderSearchLine(l, `h-${idx}`))}
          {hiddenCount > 0 && (
            <button
              type="button"
              className="tool-fold-more-btn mono"
              onClick={() => setShowAll(true)}
            >
              {t('timeline.tool.foldedLines', { count: hiddenCount })} ·{' '}
              {t('timeline.tool.showAllLines', { count: lines.length })}
            </button>
          )}
          {tail.map((l, idx) => renderSearchLine(l, `t-${idx}`))}
          {showAll && lines.length > 8 && (
            <button
              type="button"
              className="tool-fold-more-btn mono"
              onClick={() => setShowAll(false)}
            >
              {t('timeline.tool.collapseLines')}
            </button>
          )}
        </div>
      )}
    </div>
  );
}

export function GenericToolBody({ tool }: { tool: TimelineToolItem }): React.JSX.Element {
  const { t } = useI18n();
  const formattedArgs = useMemo(() => {
    if (!tool.rawArguments) return '';
    try {
      return JSON.stringify(JSON.parse(tool.rawArguments), null, 2);
    } catch {
      return tool.rawArguments;
    }
  }, [tool.rawArguments]);

  if (tool.card?.view?.card === 'mcp_app') {
    return (
      <div className="tool-generic-body">
        <ToolCard card={tool.card} />
      </div>
    );
  }

  return (
    <div className="tool-block generic-block" data-testid={`tool-body-generic-${tool.callId}`}>
      {formattedArgs && (
        <div className="tool-io-section">
          <div className="tool-io-label mono">{t('timeline.tool.inputLabel')}</div>
          <pre className="tool-io-scroll mono">{formattedArgs}</pre>
        </div>
      )}
      {tool.outputPreview && (
        <div className="tool-io-section">
          <div className="tool-io-label mono">{t('timeline.tool.outputLabel')}</div>
          <pre className="tool-io-scroll mono">{tool.outputPreview}</pre>
        </div>
      )}
      {!formattedArgs && !tool.outputPreview && (
        <div className="tool-block-empty">{t('timeline.tool.noOutput')}</div>
      )}
    </div>
  );
}
