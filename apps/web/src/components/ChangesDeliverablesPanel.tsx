import React, { useCallback, useEffect, useMemo, useState } from 'react';
import { Copy, FileCode2, FileDiff, PackageCheck, RefreshCw, RotateCcw } from 'lucide-react';
import { useShallow } from 'zustand/react/shallow';

import { useWorkspaceStore } from '@/plugins/dev-workspace/workspaceStore';
import { useSessionStore } from '@/plugins/agent-runtime/sessionStore';
import { resolvePluginRoutes } from '@/plugins/pluginRoutesFallback';
import { PLUGIN_IDS } from '@/services/httpBase';

import type { DeliverableDto } from '@/generated/DeliverableDto';
import type { RevertFileRequest } from '@/generated/RevertFileRequest';
import type { WorkspaceChangeDto } from '@/generated/WorkspaceChangeDto';
import type { PluginUiSdk } from '@/host/PluginUiSdk';

const EMPTY_DELIVERABLES: DeliverableDto[] = [];

function diffLineClass(line: string): string {
  if (line.startsWith('+++') || line.startsWith('---')) return 'diff-line meta';
  if (line.startsWith('+')) return 'diff-line add';
  if (line.startsWith('-')) return 'diff-line del';
  if (line.startsWith('@@')) return 'diff-line hunk';
  return 'diff-line ctx';
}

function statusPillClass(status: string): string {
  const lower = status.toLowerCase();
  if (lower.includes('add') || lower.includes('new') || lower.includes('untracked')) {
    return 'pill ok';
  }
  if (lower.includes('del') || lower.includes('rem')) {
    return 'pill err';
  }
  return 'pill warn';
}

const fileKey = (file: WorkspaceChangeDto) => JSON.stringify([file.folder_root, file.path]);
const displayName = (file: WorkspaceChangeDto) =>
  file.folder_name ? `${file.folder_name}/${file.path}` : file.path;

export function ChangesDeliverablesPanel({
  sdk,
}: {
  sdk?: PluginUiSdk;
} = {}): React.JSX.Element {
  const routes = useMemo(() => resolvePluginRoutes(PLUGIN_IDS.DELIVERABLES, sdk), [sdk]);
  const revision = useWorkspaceStore((s) => s.workspaceInfo?.revision);
  const [changes, setChanges] = useState<WorkspaceChangeDto[]>([]);
  const [selectedPath, setSelectedPath] = useState<string | null>(null);
  const [busyPath, setBusyPath] = useState<string | null>(null);
  const [statusMsg, setStatusMsg] = useState<string | null>(null);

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

  const load = useCallback(async () => {
    try {
      const nextChanges = await routes.fetch<WorkspaceChangeDto[]>('/changes');
      setChanges(nextChanges);
      setSelectedPath((prev) =>
        prev && nextChanges.some((c) => fileKey(c) === prev)
          ? prev
          : (nextChanges[0] ? fileKey(nextChanges[0]) : null),
      );
      if (activeSessionId) {
        const items = await routes.fetch<DeliverableDto[]>(
          `/sessions/${encodeURIComponent(activeSessionId)}/deliverables`,
        );
        setSessionDeliverables(activeSessionId, items);
      }
    } catch (err) {
      setStatusMsg(`Failed to inspect workspace changes: ${String(err)}`);
    }
  }, [activeSessionId, routes, setSessionDeliverables]);

  useEffect(() => {
    void load();
  }, [load, revision]);

  const handleRevert = async (file: WorkspaceChangeDto): Promise<void> => {
    const { path, folder_root, revision, file_version } = file;
    setBusyPath(fileKey(file));
    try {
      const res = await routes.fetch<{ path: string; reverted: boolean }>('/revert', {
        method: 'POST',
        body: JSON.stringify({ path, folder_root, revision, file_version } satisfies RevertFileRequest),
      });
      setStatusMsg(
        res.reverted ? `Reverted "${path}" to HEAD.` : `No revert needed for "${path}".`,
      );
      await load();
    } catch (err) {
      setStatusMsg(`Revert failed: ${String(err)}`);
    } finally {
      setBusyPath(null);
    }
  };

  const handleCopyPath = async (path: string): Promise<void> => {
    try {
      await navigator.clipboard?.writeText(path);
      setStatusMsg(`Copied path "${path}".`);
    } catch {
      setStatusMsg(path);
    }
  };

  const activeChange = changes.find((c) => fileKey(c) === selectedPath) ?? changes[0] ?? null;
  const totalAdded = changes.reduce((acc, c) => acc + c.added_lines, 0);
  const totalRemoved = changes.reduce((acc, c) => acc + c.removed_lines, 0);

  return (
    <div className="panel-stack">
      {statusMsg && (
        <div>
          <span className="pill ok">{statusMsg}</span>
        </div>
      )}

      <section className="card">
        <div className="card-title">
          <span className="card-title-left">
            <FileDiff size={15} />
            Workspace Git Changes
          </span>
          <div style={{ display: 'inline-flex', alignItems: 'center', gap: 8 }}>
            <span className="pill">{changes.length} files</span>
            {changes.length > 0 && (
              <span className="pill">
                <span className="diff-add">+{totalAdded}</span>
                <span>/</span>
                <span className="diff-del">-{totalRemoved}</span>
              </span>
            )}
            <button type="button" className="btn sm" onClick={() => void load()}>
              <RefreshCw size={12} />
              Refresh
            </button>
          </div>
        </div>

        {changes.length === 0 ? (
          <div className="empty-state">
            Working tree is clean. Edits made by the agent will appear here for line-by-line review
            or single-file revert.
          </div>
        ) : (
          <div className="diff-split">
            <div className="diff-file-pane">
              <div className="diff-pane-header">
                <span>Modified Files</span>
                <span className="count-badge">{changes.length}</span>
              </div>
              <div className="diff-file-list">
                {changes.map((item) => {
                  const isSelected = activeChange && fileKey(activeChange) === fileKey(item);
                  return (
                    <div
                      key={fileKey(item)}
                      className={`diff-file-item ${isSelected ? 'selected' : ''}`}
                    >
                      <button
                        type="button"
                        className="diff-file-select"
                        onClick={() => setSelectedPath(fileKey(item))}
                      >
                        <span className="diff-file-path" title={item.folder_root ?? item.path}>
                          {displayName(item)}
                        </span>
                        <span className={statusPillClass(item.status)}>{item.status}</span>
                      </button>
                      <div className="diff-file-meta">
                        <span className="diff-stats">
                          <span className="diff-add">+{item.added_lines}</span>
                          <span className="diff-del">-{item.removed_lines}</span>
                        </span>
                        <button
                          type="button"
                          className="btn sm danger"
                          disabled={busyPath === fileKey(item)}
                          onClick={() => void handleRevert(item)}
                        >
                          <RotateCcw size={11} />
                          Revert
                        </button>
                      </div>
                    </div>
                  );
                })}
              </div>
            </div>

            {activeChange && (
              <div className="diff-code-pane">
                <div className="diff-code-header">
                  <span
                    className="mono"
                    style={{
                      display: 'inline-flex',
                      alignItems: 'center',
                      gap: 7,
                      color: 'var(--text-primary)',
                      minWidth: 0,
                      overflow: 'hidden',
                      textOverflow: 'ellipsis',
                    }}
                  >
                    <FileCode2 size={14} style={{ color: 'var(--text-secondary)', flexShrink: 0 }} />
                    <span>{displayName(activeChange)}</span>
                  </span>
                  <button
                    type="button"
                    className="btn sm"
                    onClick={() => void handleCopyPath(activeChange.folder_root ? `${activeChange.folder_root}/${activeChange.path}` : activeChange.path)}
                  >
                    <Copy size={11} />
                    Copy Path
                  </button>
                </div>
                <div className="diff-code-scroll">
                  {(activeChange.diff || '(no textual diff)').split('\n').map((line, idx) => (
                    <div key={idx} className={diffLineClass(line)}>
                      <span className="diff-line-num">{idx + 1}</span>
                      <span>{line || ' '}</span>
                    </div>
                  ))}
                </div>
              </div>
            )}
          </div>
        )}
      </section>

      <section className="card">
        <div className="card-title">
          <span className="card-title-left">
            <PackageCheck size={15} />
            Session Deliverables
          </span>
          <span className="count-badge">{deliverables.length}</span>
        </div>

        {deliverables.length === 0 ? (
          <div className="empty-state">
            No deliverables published in this session yet. Agents publish reports, code artifacts,
            or file references via `present_deliverable`.
          </div>
        ) : (
          <div className="panel-grid-2">
            {deliverables.map((d) => (
              <article key={d.id} className="sub-card">
                <div
                  style={{
                    display: 'flex',
                    justifyContent: 'space-between',
                    alignItems: 'center',
                    gap: 8,
                  }}
                >
                  <strong>{d.title}</strong>
                  <span className="pill ok">{d.kind}</span>
                </div>
                {d.path && (
                  <div className="mono" style={{ fontSize: 11.5, color: 'var(--text-muted)' }}>
                    {d.path}
                  </div>
                )}
                <pre className="code-well" style={{ maxHeight: 220, overflowY: 'auto' }}>
                  {d.content}
                </pre>
              </article>
            ))}
          </div>
        )}
      </section>
    </div>
  );
}
