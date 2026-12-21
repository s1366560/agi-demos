import { usePluginScope, type PluginUiSdk } from '@agistack/plugin-ui-sdk';
import React, { useState } from 'react';
import { CheckCircle2, GitBranch, ShieldCheck } from 'lucide-react';

import { failureMessage, useTeamStatus } from './TeamProvider';
import type { TeamTaskDto } from '@agistack/plugin-contracts/generated/TeamTaskDto';

export interface TeamBoardPanelProps {
  tasks: TeamTaskDto[];
  zh?: boolean;
  blocked?: boolean;
}

type DagFilter = 'all' | 'scoped' | 'blocked';

const COLUMNS: { key: string; label: string; zh: string; dot: string }[] = [
  { key: 'pending', label: 'Pending', zh: '待处理', dot: '' },
  { key: 'in_progress', label: 'In Progress', zh: '进行中', dot: 'warn' },
  { key: 'blocked', label: 'Blocked', zh: '受阻', dot: 'err' },
  { key: 'completed', label: 'Completed', zh: '已完成', dot: 'ok' },
];

export function TeamBoardPanel({ tasks, zh = false, blocked = false }: TeamBoardPanelProps): React.JSX.Element {
  const [filter, setFilter] = useState<DagFilter>(blocked ? 'blocked' : 'all');

  if (tasks.length === 0) {
    return (
      <div className="panel-stack">
        <div className="empty-state">
          {zh ? '当前会话还没有团队任务。可派发子代理或使用团队任务工具分工。'
            : 'No Team DAG tasks in this session yet. Spawn subagents or call team task tools to coordinate parallel work.'}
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
          <span>{tasks.length} {zh ? '项任务' : 'tasks'}</span>
          <span>·</span>
          <span>{readyCount} {zh ? '项就绪' : 'ready'}</span>
          <span>·</span>
          <span style={{ color: 'var(--warning-text)' }}>{activeCount} {zh ? '项进行中' : 'active'}</span>
          <span>·</span>
          <span style={{ color: 'var(--danger-text)' }}>{blockedCount} {zh ? '项受阻' : 'blocked'}</span>
          <span>·</span>
          <span style={{ color: 'var(--success-text)' }}>{completed.size} {zh ? '项已完成' : 'completed'}</span>
        </div>
        <div className="dag-filters" role="group" aria-label={zh ? '筛选团队任务' : 'Filter DAG tasks'}>
          <button
            type="button"
            className={`mode-switch-btn ${filter === 'all' ? 'execute-active' : ''}`}
            aria-pressed={filter === 'all'}
            onClick={() => setFilter('all')}
          >
            {zh ? '全部' : 'All'}
          </button>
          <button
            type="button"
            className={`mode-switch-btn ${filter === 'scoped' ? 'execute-active' : ''}`}
            aria-pressed={filter === 'scoped'}
            onClick={() => setFilter('scoped')}
          >
            {zh ? '写入范围' : 'Write Scopes'}
          </button>
          <button
            type="button"
            className={`mode-switch-btn ${filter === 'blocked' ? 'plan-active' : ''}`}
            aria-pressed={filter === 'blocked'}
            onClick={() => setFilter('blocked')}
          >
            {zh ? '受阻' : 'Blocked'}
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
                  <span>{zh ? col.zh : col.label}</span>
                </span>
                <span className="count-badge">{items.length}</span>
              </div>

              {items.length === 0 ? (
                <div style={{ color: 'var(--text-muted)', fontSize: 12, padding: '4px 2px' }}>
                  {zh ? '暂无' : 'None'}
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
                          {zh ? '完成' : 'done'}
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
                        <span>{zh ? '依赖' : 'blocked by:'} {task.blocked_by.join(', ')}</span>
                      </div>
                    )}

                    {task.write_scopes.length > 0 && (
                      <div className="dag-scope-callout">
                        <ShieldCheck size={12} style={{ flexShrink: 0 }} />
                        <span>{zh ? '范围' : 'scopes:'} {task.write_scopes.join(', ')}</span>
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
  const { projections, sessionId, locale } = usePluginScope(sdk);
  const tasks = projections.team_tasks;
  const state = useTeamStatus(sessionId);
  const blocked = !!state?.blocked;
  const zh = locale.startsWith('zh');
  return <div className="panel-stack">
    {state && (state.failures > 0 || state.unavailable) && (
      <div className="dag-toolbar">
        <span role="status">{state.unavailable
          ? zh ? '暂时无法检查子代理状态。' : 'Could not check subagent status.'
          : failureMessage(state.failures, zh)}</span>
        <button className="btn sm" type="button" onClick={state.refresh}>{zh ? '重新检查' : 'Check again'}</button>
      </div>
    )}
    <TeamBoardPanel key={JSON.stringify([sessionId, blocked])} blocked={blocked} zh={zh}
      tasks={Array.isArray(tasks) ? tasks : []} />
  </div>;
}
