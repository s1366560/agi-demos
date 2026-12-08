import React from 'react';
import { GitBranch, ShieldCheck } from 'lucide-react';

import type { TeamTaskDto } from '@/generated/TeamTaskDto';

export interface TeamBoardPanelProps {
  tasks: TeamTaskDto[];
}

const COLUMNS: { key: string; label: string }[] = [
  { key: 'pending', label: 'Pending' },
  { key: 'in_progress', label: 'In Progress' },
  { key: 'blocked', label: 'Blocked' },
  { key: 'completed', label: 'Completed' },
];

export function TeamBoardPanel({ tasks }: TeamBoardPanelProps): React.JSX.Element {
  if (tasks.length === 0) {
    return (
      <div className="empty-state">
        No Team DAG tasks in this session yet. Spawn subagents or call team task tools to coordinate parallel work.
      </div>
    );
  }

  return (
    <div className="panel-grid">
      {COLUMNS.map((col) => {
        const items = tasks.filter((t) => t.status === col.key);
        return (
          <div key={col.key} className="card">
            <div className="card-title">
              <span>{col.label}</span>
              <span className="pill">{items.length}</span>
            </div>
            {items.length === 0 ? (
              <div style={{ color: 'var(--text-muted)', fontSize: 12 }}>None</div>
            ) : (
              items.map((task) => (
                <div
                  key={task.id}
                  style={{
                    padding: 10,
                    borderRadius: 8,
                    background: 'var(--bg-elevated)',
                    border: '1px solid var(--border-subtle)',
                    display: 'flex',
                    flexDirection: 'column',
                    gap: 4,
                  }}
                >
                  <div style={{ fontWeight: 600 }}>{task.subject}</div>
                  {task.description && (
                    <div style={{ color: 'var(--text-secondary)', fontSize: 12 }}>
                      {task.description}
                    </div>
                  )}
                  <div className="mono" style={{ color: 'var(--text-muted)', fontSize: 11 }}>
                    #{task.id} · rev {task.revision}
                    {task.owner_name ? ` · owner: ${task.owner_name}` : ''}
                  </div>
                  {task.blocked_by.length > 0 && (
                    <div
                      className="mono"
                      style={{
                        display: 'inline-flex',
                        alignItems: 'center',
                        gap: 4,
                        color: '#fcd34d',
                        fontSize: 11,
                      }}
                    >
                      <GitBranch size={12} />
                      blocked by: {task.blocked_by.join(', ')}
                    </div>
                  )}
                  {task.write_scopes.length > 0 && (
                    <div
                      className="mono"
                      style={{
                        display: 'inline-flex',
                        alignItems: 'center',
                        gap: 4,
                        color: '#a5b4fc',
                        fontSize: 11,
                      }}
                    >
                      <ShieldCheck size={12} />
                      scopes: {task.write_scopes.join(', ')}
                    </div>
                  )}
                </div>
              ))
            )}
          </div>
        );
      })}
    </div>
  );
}
