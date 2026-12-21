import { usePluginScope, type PluginUiSdk } from '@agistack/plugin-ui-sdk';
import React, { useState } from 'react';
import { CheckCircle2, GitBranch, ShieldCheck } from 'lucide-react';

import type { TeamTaskDto } from '@agistack/plugin-contracts/generated/TeamTaskDto';

export interface TeamBoardPanelProps {
  tasks: TeamTaskDto[];
}

type DagFilter = 'all' | 'scoped' | 'blocked';

const COLUMNS: { key: string; label: string; dot: string }[] = [
  { key: 'pending', label: 'Pending', dot: '' },
  { key: 'in_progress', label: 'In Progress', dot: 'warn' },
  { key: 'blocked', label: 'Blocked', dot: 'err' },
  { key: 'completed', label: 'Completed', dot: 'ok' },
];

export function TeamBoardPanel({ tasks }: TeamBoardPanelProps): React.JSX.Element {
  const [filter, setFilter] = useState<DagFilter>('all');

  if (tasks.length === 0) {
    return (
      <div className="panel-stack">
        <div className="empty-state">
          No Team DAG tasks in this session yet. Spawn subagents or call team task tools to
          coordinate parallel work.
        </div>
      </div>
    );
  }

  const visibleTasks = tasks.filter((t) => {
    if (filter === 'blocked') return t.status === 'blocked' || t.blocked_by.length > 0;
    if (filter === 'scoped') return t.write_scopes.length > 0;
    return true;
  });

  const activeCount = tasks.filter((t) => t.status === 'in_progress').length;
  const blockedCount = tasks.filter((t) => t.status === 'blocked').length;
  const completed = new Set(tasks.filter((t) => t.status === 'completed').map((t) => t.id));
  const readyCount = tasks.filter((t) =>
    t.status === 'pending' && t.blocked_by.every((id) => completed.has(id)),
  ).length;

  return (
    <div className="panel-stack">
      <div className="dag-toolbar">
        <div className="dag-summary">
          <span>{tasks.length} tasks</span>
          <span>·</span>
          <span>{readyCount} ready</span>
          <span>·</span>
          <span style={{ color: 'var(--warning-text)' }}>{activeCount} active</span>
          <span>·</span>
          <span style={{ color: 'var(--danger-text)' }}>{blockedCount} blocked</span>
          <span>·</span>
          <span style={{ color: 'var(--success-text)' }}>{completed.size} completed</span>
        </div>
        <div className="dag-filters" role="group" aria-label="Filter DAG tasks">
          <button
            type="button"
            className={`mode-switch-btn ${filter === 'all' ? 'execute-active' : ''}`}
            onClick={() => setFilter('all')}
          >
            All
          </button>
          <button
            type="button"
            className={`mode-switch-btn ${filter === 'scoped' ? 'execute-active' : ''}`}
            onClick={() => setFilter('scoped')}
          >
            Write Scopes
          </button>
          <button
            type="button"
            className={`mode-switch-btn ${filter === 'blocked' ? 'plan-active' : ''}`}
            onClick={() => setFilter('blocked')}
          >
            Blocked
          </button>
        </div>
      </div>

      <div className="dag-board">
        {COLUMNS.map((col) => {
          const items = visibleTasks.filter((t) => t.status === col.key);
          return (
            <section key={col.key} className="dag-column">
              <div className="dag-column-header">
                <span style={{ display: 'inline-flex', alignItems: 'center', gap: 7 }}>
                  <span className={`status-dot ${col.dot}`} />
                  <span>{col.label}</span>
                </span>
                <span className="count-badge">{items.length}</span>
              </div>

              {items.length === 0 ? (
                <div style={{ color: 'var(--text-muted)', fontSize: 12, padding: '4px 2px' }}>
                  None
                </div>
              ) : (
                items.map((task) => (
                  <article
                    key={task.id}
                    className={`dag-task-card ${col.key === 'blocked' ? 'blocked' : ''}`}
                  >
                    <div
                      style={{
                        display: 'flex',
                        justifyContent: 'space-between',
                        alignItems: 'flex-start',
                        gap: 8,
                      }}
                    >
                      <strong style={{ fontSize: 13.5, lineHeight: 1.35 }}>{task.subject}</strong>
                      {col.key === 'completed' && (
                        <span className="pill ok">
                          <CheckCircle2 size={10} />
                          done
                        </span>
                      )}
                      {col.key === 'in_progress' && <span className="status-dot warn" />}
                    </div>

                    {task.description && (
                      <div style={{ color: 'var(--text-secondary)', fontSize: 12 }}>
                        {task.description}
                      </div>
                    )}

                    {task.blocked_by.length > 0 && (
                      <div className="dag-blocked-callout">
                        <GitBranch size={12} style={{ flexShrink: 0 }} />
                        <span>blocked by: {task.blocked_by.join(', ')}</span>
                      </div>
                    )}

                    {task.write_scopes.length > 0 && (
                      <div className="dag-scope-callout">
                        <ShieldCheck size={12} style={{ flexShrink: 0 }} />
                        <span>scopes: {task.write_scopes.join(', ')}</span>
                      </div>
                    )}

                    <div
                      className="mono"
                      style={{
                        color: 'var(--text-muted)',
                        fontSize: 11,
                        display: 'flex',
                        justifyContent: 'space-between',
                        gap: 6,
                        paddingTop: 4,
                        borderTop: '1px solid var(--border-subtle)',
                      }}
                    >
                      <span>
                        #{task.id} · rev {task.revision}
                      </span>
                      {task.owner_name && (
                        <span style={{ color: 'var(--text-secondary)' }}>{task.owner_name}</span>
                      )}
                    </div>
                  </article>
                ))
              )}
            </section>
          );
        })}
      </div>
    </div>
  );
}

export function TeamBoardView({ sdk }: { sdk: PluginUiSdk }) {
  const tasks = usePluginScope(sdk).projections.team_tasks;
  return <TeamBoardPanel tasks={Array.isArray(tasks) ? tasks : []} />;
}
