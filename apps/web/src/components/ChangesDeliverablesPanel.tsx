import React, { useCallback, useEffect, useState } from 'react';
import { FileCode2, FileDiff, PackageCheck, RefreshCw, RotateCcw } from 'lucide-react';
import { useShallow } from 'zustand/react/shallow';

import { apiClient } from '@/services/apiClient';
import { useSessionStore } from '@/stores/sessionStore';

import type { DeliverableDto } from '@/generated/DeliverableDto';
import type { WorkspaceChangeDto } from '@/generated/WorkspaceChangeDto';

const EMPTY_DELIVERABLES: DeliverableDto[] = [];

function diffLineStyle(line: string): React.CSSProperties {
  if (line.startsWith('+++') || line.startsWith('---')) {
    return { color: 'var(--text-muted)', fontWeight: 600 };
  }
  if (line.startsWith('+')) {
    return { background: 'rgba(16, 185, 129, 0.14)', color: '#6ee7b7' };
  }
  if (line.startsWith('-')) {
    return { background: 'rgba(239, 68, 68, 0.14)', color: '#fca5a5' };
  }
  if (line.startsWith('@@')) {
    return { color: '#a5b4fc', fontWeight: 600 };
  }
  return { color: 'var(--text-secondary)' };
}

export function ChangesDeliverablesPanel(): React.JSX.Element {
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
      const nextChanges = await apiClient.listWorkspaceChanges();
      setChanges(nextChanges);
      setSelectedPath((prev) =>
        prev && nextChanges.some((c) => c.path === prev)
          ? prev
          : (nextChanges[0]?.path ?? null),
      );
      if (activeSessionId) {
        const items = await apiClient.listSessionDeliverables(activeSessionId);
        setSessionDeliverables(activeSessionId, items);
      }
    } catch (err) {
      setStatusMsg(`Failed to inspect workspace changes: ${String(err)}`);
    }
  }, [activeSessionId, setSessionDeliverables]);

  useEffect(() => {
    void load();
  }, [load]);

  const handleRevert = async (path: string): Promise<void> => {
    setBusyPath(path);
    try {
      const res = await apiClient.revertWorkspaceFile({ path });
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

  const activeChange = changes.find((c) => c.path === selectedPath) ?? changes[0] ?? null;

  return (
    <div style={{ display: 'flex', flexDirection: 'column', gap: 16 }}>
      {statusMsg && <div className="pill ok">{statusMsg}</div>}

      <div className="card">
        <div className="card-title">
          <span style={{ display: 'inline-flex', alignItems: 'center', gap: 6 }}>
            <FileDiff size={15} />
            Workspace Git Changes
          </span>
          <div style={{ display: 'inline-flex', alignItems: 'center', gap: 8 }}>
            <span className="pill">{changes.length} files</span>
            <button type="button" className="btn" onClick={() => void load()}>
              <RefreshCw size={13} />
              Refresh
            </button>
          </div>
        </div>

        {changes.length === 0 ? (
          <div className="empty-state">
            Working tree is clean. Edits made by the agent will appear here for line-by-line review or single-file revert.
          </div>
        ) : (
          <div
            style={{
              display: 'grid',
              gridTemplateColumns: 'minmax(220px, 280px) 1fr',
              gap: 12,
              alignItems: 'start',
            }}
          >
            <div style={{ display: 'flex', flexDirection: 'column', gap: 6 }}>
              {changes.map((item) => {
                const isSelected = activeChange?.path === item.path;
                return (
                  <div
                    key={item.path}
                    style={{
                      display: 'flex',
                      flexDirection: 'column',
                      gap: 6,
                      padding: 8,
                      borderRadius: 8,
                      border: `1px solid ${isSelected ? 'var(--accent)' : 'var(--border-subtle)'}`,
                      background: isSelected ? 'var(--accent-soft)' : 'var(--bg-elevated)',
                    }}
                  >
                    <button
                      type="button"
                      onClick={() => setSelectedPath(item.path)}
                      style={{
                        background: 'transparent',
                        border: 'none',
                        padding: 0,
                        textAlign: 'left',
                        cursor: 'pointer',
                        display: 'flex',
                        justifyContent: 'space-between',
                        alignItems: 'center',
                        gap: 8,
                      }}
                    >
                      <span
                        className="mono"
                        style={{ fontSize: 12, overflow: 'hidden', textOverflow: 'ellipsis' }}
                      >
                        {item.path}
                      </span>
                      <span className="pill">{item.status}</span>
                    </button>
                    <div
                      style={{
                        display: 'flex',
                        justifyContent: 'space-between',
                        alignItems: 'center',
                        fontSize: 11,
                      }}
                    >
                      <span className="mono">
                        <span style={{ color: '#6ee7b7' }}>+{item.added_lines}</span>{' '}
                        <span style={{ color: '#fca5a5' }}>-{item.removed_lines}</span>
                      </span>
                      <button
                        type="button"
                        className="btn danger"
                        style={{ padding: '3px 7px', fontSize: 11 }}
                        disabled={busyPath === item.path}
                        onClick={() => void handleRevert(item.path)}
                      >
                        <RotateCcw size={11} />
                        Revert
                      </button>
                    </div>
                  </div>
                );
              })}
            </div>

            {activeChange && (
              <div
                style={{
                  background: 'var(--bg-canvas)',
                  border: '1px solid var(--border-subtle)',
                  borderRadius: 8,
                  padding: 10,
                  overflowX: 'auto',
                  maxHeight: 420,
                  overflowY: 'auto',
                }}
              >
                <div
                  className="mono"
                  style={{
                    fontSize: 12,
                    color: 'var(--text-primary)',
                    marginBottom: 8,
                    display: 'flex',
                    alignItems: 'center',
                    gap: 6,
                  }}
                >
                  <FileCode2 size={13} />
                  {activeChange.path}
                </div>
                <pre
                  className="mono"
                  style={{ margin: 0, fontSize: 12, lineHeight: 1.45, whiteSpace: 'pre' }}
                >
                  {(activeChange.diff || '(no textual diff)').split('\n').map((line, idx) => (
                    <div key={idx} style={diffLineStyle(line)}>
                      {line || ' '}
                    </div>
                  ))}
                </pre>
              </div>
            )}
          </div>
        )}
      </div>

      <div className="card">
        <div className="card-title">
          <span style={{ display: 'inline-flex', alignItems: 'center', gap: 6 }}>
            <PackageCheck size={15} />
            Session Deliverables
          </span>
          <span className="pill">{deliverables.length}</span>
        </div>

        {deliverables.length === 0 ? (
          <div style={{ color: 'var(--text-muted)' }}>
            No deliverables published in this session yet. Agents publish reports, code artifacts, or file references via `present_deliverable`.
          </div>
        ) : (
          <div className="panel-grid">
            {deliverables.map((d) => (
              <div
                key={d.id}
                style={{
                  padding: 12,
                  borderRadius: 8,
                  background: 'var(--bg-elevated)',
                  border: '1px solid var(--border-subtle)',
                  display: 'flex',
                  flexDirection: 'column',
                  gap: 8,
                }}
              >
                <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center' }}>
                  <strong>{d.title}</strong>
                  <span className="pill ok">{d.kind}</span>
                </div>
                {d.path && (
                  <div className="mono" style={{ fontSize: 11, color: 'var(--text-muted)' }}>
                    {d.path}
                  </div>
                )}
                <pre
                  className="mono"
                  style={{
                    margin: 0,
                    padding: 8,
                    borderRadius: 6,
                    background: 'var(--bg-canvas)',
                    fontSize: 12,
                    whiteSpace: 'pre-wrap',
                    maxHeight: 220,
                    overflowY: 'auto',
                  }}
                >
                  {d.content}
                </pre>
              </div>
            ))}
          </div>
        )}
      </div>
    </div>
  );
}
