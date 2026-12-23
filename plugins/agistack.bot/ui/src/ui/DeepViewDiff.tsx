import { useEffect, useMemo, useState, type JSX } from 'react';
import { ChevronsUpDown } from 'lucide-react';
import { useBotI18n } from '../i18n';
import { computeLineDiff, summarizeDiff, toSplitRows, type DiffLine } from './diff';
import './tokens.css';
import './DeepView.css';

export type DiffViewMode = 'unified' | 'split';

export interface DeepViewDiffProps {
  path?: string;
  before: string | null;
  content: string;
  mode?: DiffViewMode;
  defaultMode?: DiffViewMode;
  onModeChange?: (mode: DiffViewMode) => void;
  contextLines?: number;
  previewClassName?: string;
  className?: string;
}

function lineSign(kind: DiffLine['kind']): string {
  return kind === 'add' ? '+' : kind === 'del' ? '-' : ' ';
}

function UnifiedLines({
  lines,
  codeClass,
}: {
  lines: readonly DiffLine[];
  codeClass: string;
}): JSX.Element {
  return (
    <>
      {lines.map((line, idx) => (
        <div
          key={`${line.kind}:${line.oldLine ?? ''}:${line.newLine ?? ''}:${idx}`}
          className="bt-diff-row"
          data-kind={line.kind}
        >
          <span className="bt-diff-num">{line.oldLine ?? ''}</span>
          <span className="bt-diff-num">{line.newLine ?? ''}</span>
          <span className="bt-diff-sign" aria-hidden="true">
            {lineSign(line.kind)}
          </span>
          <pre className={codeClass}>{line.text}</pre>
        </div>
      ))}
    </>
  );
}

function SplitLines({
  lines,
  codeClass,
}: {
  lines: readonly DiffLine[];
  codeClass: string;
}): JSX.Element {
  const rows = useMemo(() => toSplitRows(lines), [lines]);
  return (
    <>
      {rows.map((row, idx) => (
        <div key={idx} className="bt-diff-split-row">
          <div
            className="bt-diff-cell"
            data-kind={row.left?.kind}
            data-empty={row.left ? undefined : 'true'}
          >
            <span className="bt-diff-num">{row.left?.oldLine ?? ''}</span>
            <span className="bt-diff-sign" aria-hidden="true">
              {row.left ? lineSign(row.left.kind) : ''}
            </span>
            <pre className={codeClass}>{row.left?.text ?? ''}</pre>
          </div>
          <div
            className="bt-diff-cell"
            data-kind={row.right?.kind}
            data-empty={row.right ? undefined : 'true'}
          >
            <span className="bt-diff-num">{row.right?.newLine ?? ''}</span>
            <span className="bt-diff-sign" aria-hidden="true">
              {row.right ? lineSign(row.right.kind) : ''}
            </span>
            <pre className={codeClass}>{row.right?.text ?? ''}</pre>
          </div>
        </div>
      ))}
    </>
  );
}

export function DeepViewDiff({
  path,
  before,
  content,
  mode,
  defaultMode = 'unified',
  onModeChange,
  contextLines = 3,
  previewClassName,
  className = '',
}: DeepViewDiffProps): JSX.Element {
  const { bt } = useBotI18n();
  const [internalMode, setInternalMode] = useState<DiffViewMode>(defaultMode);
  const [expandedHunks, setExpandedHunks] = useState<ReadonlySet<number>>(() => new Set());
  const activeMode = mode ?? internalMode;

  useEffect(() => {
    setExpandedHunks(new Set());
  }, [path, before, content]);

  const hunks = useMemo(
    () => computeLineDiff(before ?? '', content, contextLines),
    [before, content, contextLines],
  );
  const stats = useMemo(() => summarizeDiff(hunks), [hunks]);
  const isNewFile = before == null;
  const isEmpty = hunks.length === 0;
  const codeClass = previewClassName ? `bt-diff-code ${previewClassName}` : 'bt-diff-code';

  function selectMode(next: DiffViewMode) {
    if (mode === undefined) setInternalMode(next);
    onModeChange?.(next);
  }

  function toggleHunk(index: number) {
    setExpandedHunks((prev) => {
      const next = new Set(prev);
      if (next.has(index)) next.delete(index);
      else next.add(index);
      return next;
    });
  }

  return (
    <div
      className={className ? `bt-diff ${className}` : 'bt-diff'}
      data-mode={activeMode}
      dir="ltr"
    >
      <div className="bt-diff-head">
        <div className="bt-diff-head-left">
          {path ? (
            <code className="bt-diff-path" title={path}>
              {path}
            </code>
          ) : null}
          {isNewFile ? <span className="pill">{bt('bot.files.newFile')}</span> : null}
          <span className="bt-diff-stats">
            <span className="bt-diff-stat-add">+{stats.additions}</span>
            <span className="bt-diff-stat-del">-{stats.deletions}</span>
          </span>
        </div>
        {!stats.truncated && !isEmpty ? (
          <div className="bt-diff-mode" role="group" aria-label={bt('bot.diff.viewMode')}>
            <button
              type="button"
              className="bt-diff-mode-btn"
              aria-pressed={activeMode === 'unified'}
              onClick={() => selectMode('unified')}
            >
              {bt('bot.diff.unified')}
            </button>
            <button
              type="button"
              className="bt-diff-mode-btn"
              aria-pressed={activeMode === 'split'}
              onClick={() => selectMode('split')}
            >
              {bt('bot.diff.split')}
            </button>
          </div>
        ) : null}
      </div>

      {isEmpty ? (
        <div className="bt-diff-summary">
          {content === '' ? bt('bot.files.emptyFile') : bt('bot.diff.noChanges')}
        </div>
      ) : stats.truncated ? (
        <div className="bt-diff-summary">
          {bt('bot.diff.largeSummary', {
            oldCount: hunks[0]?.oldCount ?? 0,
            newCount: hunks[0]?.newCount ?? 0,
          })}
        </div>
      ) : (
        <div className="bt-diff-scroll" tabIndex={0}>
          {hunks.map((hunk, idx) => {
            if (hunk.kind === 'collapsed' && !expandedHunks.has(idx)) {
              const count = hunk.hiddenCount ?? hunk.lines.length;
              return (
                <button
                  key={`collapsed-${idx}`}
                  type="button"
                  className="bt-diff-hunk-toggle"
                  onClick={() => toggleHunk(idx)}
                >
                  <ChevronsUpDown size={12} aria-hidden="true" />
                  <span>{bt('bot.diff.expandUnchanged', { count })}</span>
                </button>
              );
            }
            return (
              <div key={`hunk-${idx}`} className="bt-diff-hunk">
                {hunk.kind === 'collapsed' ? (
                  <button
                    type="button"
                    className="bt-diff-hunk-toggle"
                    onClick={() => toggleHunk(idx)}
                  >
                    <ChevronsUpDown size={12} aria-hidden="true" />
                    <span>{bt('bot.diff.collapseUnchanged')}</span>
                  </button>
                ) : null}
                {activeMode === 'split' ? (
                  <SplitLines lines={hunk.lines} codeClass={codeClass} />
                ) : (
                  <UnifiedLines lines={hunk.lines} codeClass={codeClass} />
                )}
              </div>
            );
          })}
        </div>
      )}
    </div>
  );
}
