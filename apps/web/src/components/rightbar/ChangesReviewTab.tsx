import React, { useCallback, useEffect, useMemo, useState } from 'react';
import {
  FileCode2,
  FileDiff,
  PackageCheck,
  RefreshCw,
  RotateCcw,
} from 'lucide-react';
import { useShallow } from 'zustand/react/shallow';

import { getActiveWorkspaceFolders } from '@/components/workspace/workspaceUtils';
import type { HostViewContext, PluginUiSdk } from '@/host/PluginUiSdk';
import { useRightbarStore } from '@/host/rightbar/dockStore';
import { useI18n } from '@/i18n/localeRuntime';
import { useWorkspaceStore } from '@/plugins/dev-workspace/workspaceStore';
import { useSessionStore } from '@/plugins/agent-runtime/sessionStore';
import { resolvePluginRoutes } from '@/plugins/pluginRoutesFallback';
import { PLUGIN_IDS } from '@/services/httpBase';

import type { DeliverableDto } from '@/generated/DeliverableDto';
import type { RevertFileRequest } from '@/generated/RevertFileRequest';
import type { WorkspaceChangeDto } from '@/generated/WorkspaceChangeDto';

export interface ChangesReviewTabProps {
  sdk?: PluginUiSdk;
  host: HostViewContext;
  params?: Record<string, unknown>;
  revision: number;
}

const EMPTY_DELIVERABLES: DeliverableDto[] = [];

function changeKey(change: Pick<WorkspaceChangeDto, 'path' | 'folder_root'>): string {
  return JSON.stringify([change.folder_root, change.path]);
}

function diffLineClass(line: string): string {
  if (line.startsWith('+++') || line.startsWith('---')) return 'diff-line meta';
  if (line.startsWith('+')) return 'diff-line add';
  if (line.startsWith('-')) return 'diff-line del';
  if (line.startsWith('@@')) return 'diff-line hunk';
  return 'diff-line ctx';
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
  const { t } = useI18n();
  const routes = useMemo(() => resolvePluginRoutes(PLUGIN_IDS.DELIVERABLES, sdk), [sdk]);
  const [changes, setChanges] = useState<WorkspaceChangeDto[]>([]);
  const [selectedKey, setSelectedKey] = useState<string | null>(null);
  const [viewMode, setViewMode] = useState<'unified' | 'split'>('unified');
  const [showDeliverables, setShowDeliverables] = useState(false);
  const [busyKey, setBusyKey] = useState<string | null>(null);

  const workspaceInfo = useWorkspaceStore((s) => s.workspaceInfo);
  const { activeSessionId, deliverables, setSessionDeliverables } = useSessionStore(
    useShallow((s) => {
      const sid = s.activeSessionId;
      return {
        activeSessionId: sid,
        deliverables: sid ? (s.deliverablesBySession[sid] ?? EMPTY_DELIVERABLES) : EMPTY_DELIVERABLES,
        setSessionDeliverables: s.setSessionDeliverables,
      };
    }),
  );

  const activeFolders = useMemo(() => getActiveWorkspaceFolders(workspaceInfo), [workspaceInfo]);
  const isMultiFolder = activeFolders.length > 1;
  const folderSignature = activeFolders.map((f) => f.path).join('\0');

  const load = useCallback(async () => {
    try {
      const next = await routes.fetch<WorkspaceChangeDto[]>('/changes');
      setChanges(next);
      setSelectedKey((prev) =>
        prev && next.some((c) => changeKey(c) === prev)
          ? prev
          : next[0]
            ? changeKey(next[0])
            : null,
      );
      if (activeSessionId) {
        const items = await routes.fetch<DeliverableDto[]>(
          `/sessions/${encodeURIComponent(activeSessionId)}/deliverables`,
        );
        setSessionDeliverables(activeSessionId, items);
      }
    } catch {
      // Deliverables plugin optional
    }
  }, [activeSessionId, routes, setSessionDeliverables]);

  useEffect(() => {
    void load();
  }, [load, revision, folderSignature, workspaceInfo?.revision]);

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
      const sessionKey = activeSessionId ?? 'default';
      useRightbarStore.getState().openTab(sessionKey, {
        id: 'tab:files',
        kind: 'files',
        title: change.path.split(/[\\/]/).pop() || change.path,
        closable: false,
        params: { path: change.path, folderRoot: change.folder_root },
      });
      return;
    }
    host.onOpenFile(change.path);
  };

  const handleRevert = async (change: WorkspaceChangeDto): Promise<void> => {
    const key = changeKey(change);
    setBusyKey(key);
    try {
      await routes.fetch<{ path: string; reverted: boolean }>('/revert', {
        method: 'POST',
        body: JSON.stringify({
          path: change.path,
          folder_root: change.folder_root ?? undefined,
          revision: change.revision,
          file_version: change.file_version,
        } satisfies RevertFileRequest),
      });
      host.onNotify(
        change.folder_name ? `Reverted ${change.folder_name}/${change.path}` : `Reverted ${change.path}`,
      );
      await load();
    } catch (err) {
      host.onNotify(`Revert failed: ${String(err)}`);
    } finally {
      setBusyKey(null);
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
            <button
              type="button"
              className={viewMode === 'unified' ? 'active' : ''}
              onClick={() => setViewMode('unified')}
            >
              {t('rightbar.changes.unified')}
            </button>
            <button
              type="button"
              className={viewMode === 'split' ? 'active' : ''}
              onClick={() => setViewMode('split')}
            >
              {t('rightbar.changes.split')}
            </button>
          </div>
          {activeChange && (
            <>
              <button
                type="button"
                className="btn ghost icon-only"
                title={t('timeline.openFile', { path: activeChange.path })}
                onClick={() => handleOpenChangeFile(activeChange)}
              >
                <FileCode2 size={13} />
              </button>
              <button
                type="button"
                className="btn ghost sm"
                disabled={busyKey === changeKey(activeChange)}
                onClick={() => void handleRevert(activeChange)}
              >
                <RotateCcw size={12} />
                {t('rightbar.changes.revert')}
              </button>
            </>
          )}
          <button
            type="button"
            className="btn ghost icon-only"
            aria-label={t('common.refresh')}
            onClick={() => void load()}
          >
            <RefreshCw size={13} />
          </button>
        </div>
      </div>

      {deliverables.length > 0 && (
        <div className="deliverables-strip">
          <button
            type="button"
            className="btn ghost sm"
            onClick={() => setShowDeliverables((v) => !v)}
          >
            <PackageCheck size={12} />
            {t('rightbar.changes.deliverables', { count: deliverables.length })}
          </button>
          {showDeliverables && (
            <div className="deliverables-strip-list">
              {deliverables.map((d) => (
                <button
                  key={d.id}
                  type="button"
                  className="deliverable-chip"
                  onClick={() => {
                    if (d.path) host.onOpenFile(d.path);
                  }}
                >
                  <span className="mono">{d.path ?? d.title}</span>
                  <span className="pill">{d.kind}</span>
                </button>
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
