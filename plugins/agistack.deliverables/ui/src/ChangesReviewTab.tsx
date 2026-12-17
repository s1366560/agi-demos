import React, { useEffect, useMemo, useState } from 'react';
import {
  FileCode2,
  FileDiff,
  PackageCheck,
  RefreshCw,
  RotateCcw,
} from 'lucide-react';
import { usePluginScope, type HostViewContext, type PluginUiSdk, type PluginSlotProps, type RightbarTabProps } from '@agistack/plugin-ui-sdk';
import { Button } from '@agistack/ui-primitives';
import type { WorkspaceChangeDto } from '@agistack/dev-workspace-contracts/generated/WorkspaceChangeDto';
import { changeKey, diffLineClass, useChanges } from './useChanges';

export interface ChangesReviewTabProps {
  sdk: PluginUiSdk;
  host: Pick<HostViewContext, 'onOpenFile' | 'onNotify'>;
  params?: Record<string, unknown>;
  revision: number;
}

interface SplitRow {
  left: string;
  leftKind: 'ctx' | 'del' | 'meta' | 'empty';
  right: string;
  rightKind: 'ctx' | 'add' | 'meta' | 'empty';
}

function buildSplitRows(diff: string): SplitRow[] {
  const lines = diff.split('\n');
  const rows: SplitRow[] = [];
  let i = 0;
  while (i < lines.length) {
    const line = lines[i];
    if (line.startsWith('@@') || line.startsWith('+++') || line.startsWith('---')) {
      rows.push({ left: line, leftKind: 'meta', right: line, rightKind: 'meta' });
      i += 1;
      continue;
    }
    if (line.startsWith('-')) {
      const dels: string[] = [];
      const adds: string[] = [];
      while (i < lines.length && lines[i].startsWith('-') && !lines[i].startsWith('---')) {
        dels.push(lines[i].slice(1));
        i += 1;
      }
      while (i < lines.length && lines[i].startsWith('+') && !lines[i].startsWith('+++')) {
        adds.push(lines[i].slice(1));
        i += 1;
      }
      const maxLen = Math.max(dels.length, adds.length);
      for (let k = 0; k < maxLen; k += 1) {
        rows.push({
          left: dels[k] ?? '',
          leftKind: k < dels.length ? 'del' : 'empty',
          right: adds[k] ?? '',
          rightKind: k < adds.length ? 'add' : 'empty',
        });
      }
      continue;
    }
    if (line.startsWith('+')) {
      rows.push({ left: '', leftKind: 'empty', right: line.slice(1), rightKind: 'add' });
      i += 1;
      continue;
    }
    const text = line.startsWith(' ') ? line.slice(1) : line;
    rows.push({ left: text, leftKind: 'ctx', right: text, rightKind: 'ctx' });
    i += 1;
  }
  return rows;
}

export function ChangesReviewTab({
  sdk,
  host,
  params,
  revision,
}: ChangesReviewTabProps): React.JSX.Element {
  const t = sdk.ui.translate;
  usePluginScope(sdk);
  const { changes, selectedKey, setSelectedKey, busyKey, load, revert, deliverables, isMultiFolder } = useChanges(sdk, revision);
  const [viewMode, setViewMode] = useState<'unified' | 'split'>('unified');
  const [showDeliverables, setShowDeliverables] = useState(false);
  useEffect(() => {
    const paramPath = typeof params?.path === 'string' ? params.path : null;
    if (paramPath) {
      const folderRoot = params?.folderRoot;
      const match = changes.find((c) =>
        (!folderRoot || c.folder_root === folderRoot) && (c.path === paramPath || changeKey(c) === paramPath),
      );
      if (match) {
        setSelectedKey(changeKey(match));
      }
    }
  }, [params?.path, params?.folderRoot, revision, changes]);

  const activeChange = changes.find((c) => changeKey(c) === selectedKey) ?? changes[0] ?? null;
  const splitRows = useMemo(
    () => (viewMode === 'split' && activeChange ? buildSplitRows(activeChange.diff) : []),
    [viewMode, activeChange],
  );

  const handleOpenChangeFile = (change: WorkspaceChangeDto): void => {
    if (change.folder_root) {
      void sdk.commands.execute('workspace.openFile', { path: change.path, folderRoot: change.folder_root })
        .catch(err => host.onNotify(String(err)));
      return;
    }
    host.onOpenFile(change.path);
  };

  const handleRevert = async (change: WorkspaceChangeDto): Promise<void> => {
    try {
      await revert(change);
      host.onNotify(
        change.folder_name ? `Reverted ${change.folder_name}/${change.path}` : `Reverted ${change.path}`,
      );
    } catch (err) {
      host.onNotify(`Revert failed: ${String(err)}`);

    }
  };

  return (
    <div className="changes-review-tab" data-testid="rightbar-changes-tab">
      <div className="rightbar-toolbar">
        <div className="rightbar-toolbar-left">
          <FileDiff size={13} />
          <select
            aria-label={t('rightbar.tab.changes')}
            className="select-input compact-select"
            value={activeChange ? changeKey(activeChange) : ''}
            onChange={(e) => setSelectedKey(e.target.value)}
            disabled={changes.length === 0}
          >
            {changes.length === 0 ? (
              <option value="">{t('rightbar.tab.changes')} (0)</option>
            ) : (
              changes.map((c) => {
                const key = changeKey(c);
                const prefix = isMultiFolder && c.folder_name ? `[${c.folder_name}] ` : '';
                return (
                  <option key={key} value={key}>
                    {prefix}
                    {c.path} (+{c.added_lines}/-{c.removed_lines})
                  </option>
                );
              })
            )}
          </select>
          {isMultiFolder && activeChange?.folder_name && (
            <span className="ws-mini-tag" title={activeChange.folder_root ?? undefined}>
              {activeChange.folder_name}
            </span>
          )}
        </div>

        <div className="rightbar-toolbar-actions">
          <div className="segmented-sm" role="group" aria-label="Diff view mode">
            <Button
              type="button"
              className={viewMode === 'unified' ? 'active' : ''}
              onClick={() => setViewMode('unified')}
            >
              {t('rightbar.changes.unified')}
            </Button>
            <Button
              type="button"
              className={viewMode === 'split' ? 'active' : ''}
              onClick={() => setViewMode('split')}
            >
              {t('rightbar.changes.split')}
            </Button>
          </div>
          {activeChange && (
            <>
              <Button
                type="button"
                className="btn ghost icon-only"
                title={t('timeline.openFile', { path: activeChange.path })}
                onClick={() => handleOpenChangeFile(activeChange)}
              >
                <FileCode2 size={13} />
              </Button>
              <Button
                type="button"
                className="btn ghost sm"
                disabled={busyKey === changeKey(activeChange)}
                onClick={() => void handleRevert(activeChange)}
              >
                <RotateCcw size={12} />
                {t('rightbar.changes.revert')}
              </Button>
            </>
          )}
          <Button
            type="button"
            className="btn ghost icon-only"
            aria-label={t('common.refresh')}
            onClick={() => void load()}
          >
            <RefreshCw size={13} />
          </Button>
        </div>
      </div>

      {deliverables.length > 0 && (
        <div className="deliverables-strip">
          <Button
            type="button"
            className="btn ghost sm"
            onClick={() => setShowDeliverables((v) => !v)}
          >
            <PackageCheck size={12} />
            {t('rightbar.changes.deliverables', { count: deliverables.length })}
          </Button>
          {showDeliverables && (
            <div className="deliverables-strip-list">
              {deliverables.map((d) => (
                <Button
                  key={d.id}
                  type="button"
                  className="deliverable-chip"
                  onClick={() => {
                    if (d.path) host.onOpenFile(d.path);
                  }}
                >
                  <span className="mono">{d.path ?? d.title}</span>
                  <span className="pill">{d.kind}</span>
                </Button>
              ))}
            </div>
          )}
        </div>
      )}

      <div className="changes-diff-scroll">
        {!activeChange ? (
          <div className="rightbar-empty">{t('rightbar.changes.clean')}</div>
        ) : viewMode === 'unified' ? (
          <pre className="diff-code">
            {activeChange.diff.split('\n').map((line: string, idx: number) => (
              <div key={idx} className={diffLineClass(line)}>
                {line || ' '}
              </div>
            ))}
          </pre>
        ) : (
          <div className="diff-split-table">
            {splitRows.map((row, idx) => (
              <div key={idx} className="diff-split-row">
                <div className={`diff-split-cell ${row.leftKind}`}>{row.left || ' '}</div>
                <div className={`diff-split-cell ${row.rightKind}`}>{row.right || ' '}</div>
              </div>
            ))}
          </div>
        )}
      </div>
    </div>
  );
}

export function ChangesTabSlot({ sdk, props }: PluginSlotProps<RightbarTabProps>) {
  return <ChangesReviewTab sdk={sdk} params={props.params} revision={props.revision}
    host={{
      onNotify: sdk.ui.notify,
      onOpenFile: (path, line) => void sdk.commands.execute('workspace.openFile', { path, line })
        .catch(error => sdk.ui.notify(String(error))),
    }} />;
}
