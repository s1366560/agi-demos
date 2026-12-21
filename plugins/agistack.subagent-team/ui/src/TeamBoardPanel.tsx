import React, { useMemo, useState } from 'react';
import { CheckCircle2, Eye, GitBranch, RotateCcw, ShieldCheck, Square, X } from 'lucide-react';
import { useI18n, usePluginScope } from '@agistack/plugin-ui-sdk';
import type { PluginUiSdk } from '@agistack/plugin-ui-sdk';
import type { TeamTaskDto } from '@agistack/plugin-contracts/generated/TeamTaskDto';
import { translateTeam } from './locale';
import type { TeamI18nKey } from './locale';
import { failureMessage, useTeamStatus } from './TeamProvider';

export interface TeamBoardPanelProps {
  tasks: TeamTaskDto[];
  zh?: boolean;
  blocked?: boolean;
  onCancelSubagent?: (task: TeamTaskDto) => void;
  onRetryTask?: (task: TeamTaskDto) => void;
}

type DagFilter = 'all' | 'scoped' | 'blocked';

const COLUMNS: { key: string; labelKey: TeamI18nKey; dot: string }[] = [
  { key: 'pending', labelKey: 'team.col.pending', dot: '' },
  { key: 'in_progress', labelKey: 'team.col.in_progress', dot: 'warn' },
  { key: 'blocked', labelKey: 'team.col.blocked', dot: 'err' },
  { key: 'completed', labelKey: 'team.col.completed', dot: 'ok' },
];

export function TeamBoardPanel({
  tasks,
  zh,
  blocked = false,
  onCancelSubagent,
  onRetryTask,
}: TeamBoardPanelProps): React.JSX.Element {
  const { t, locale: i18nLocale } = useI18n();
  const isZh = zh ?? i18nLocale.startsWith('zh');
  const activeLocale = isZh ? 'zh-CN' : i18nLocale;
  const tr = (key: TeamI18nKey, params?: Record<string, string | number>) =>
    translateTeam(key, activeLocale, t, params);

  const [filter, setFilter] = useState<DagFilter>(blocked ? 'blocked' : 'all');
  const [selectedTaskId, setSelectedTaskId] = useState<string | null>(null);
  const [actionNotice, setActionNotice] = useState<string | null>(null);

  const selectedTask = useMemo(
    () => (selectedTaskId ? (tasks.find((item) => item.id === selectedTaskId) ?? null) : null),
    [selectedTaskId, tasks],
  );

  const downstreamDependents = useMemo(
    () => (selectedTask ? tasks.filter((item) => item.blocked_by.includes(selectedTask.id)) : []),
    [selectedTask, tasks],
  );

  if (tasks.length === 0) {
    return (
      <div className="panel-stack">
        <div className="empty-state">{tr('team.empty')}</div>
      </div>
    );
  }

  const visibleTasks = tasks.filter((item) => {
    if (filter === 'blocked') return item.status === 'blocked' || item.blocked_by.length > 0;
    if (filter === 'scoped') return item.write_scopes.length > 0;
    return true;
  });

  const activeCount = tasks.filter((item) => item.status === 'in_progress').length;
  const blockedCount = tasks.filter((item) => item.status === 'blocked').length;
  const completed = new Set(tasks.filter((item) => item.status === 'completed').map((item) => item.id));
  const readyCount = tasks.filter(
    (item) => item.status === 'pending' && item.blocked_by.every((id) => completed.has(id)),
  ).length;

  const triggerCancel = (task: TeamTaskDto): void => {
    onCancelSubagent?.(task);
    setActionNotice(tr('team.actionNotice', { action: tr('team.cancelTask'), id: task.id }));
  };

  const triggerRetry = (task: TeamTaskDto): void => {
    onRetryTask?.(task);
    setActionNotice(tr('team.actionNotice', { action: tr('team.retryTask'), id: task.id }));
  };

  return (
    <div className="panel-stack">
      {actionNotice && (
        <div role="status">
          <span className="pill">{actionNotice}</span>
        </div>
      )}

      <div className="dag-toolbar">
        <div className="dag-summary">
          <span>{tr('team.tasksCount', { count: tasks.length })}</span>
          <span>·</span>
          <span>
            {readyCount} {isZh ? '项就绪' : 'ready'}
          </span>
          <span>·</span>
          <span style={{ color: 'var(--warning-text)' }}>
            {tr('team.activeCount', { count: activeCount })}
          </span>
          <span>·</span>
          <span style={{ color: 'var(--danger-text)' }}>
            {tr('team.blockedCount', { count: blockedCount })}
          </span>
          <span>·</span>
          <span style={{ color: 'var(--success-text)' }}>
            {tr('team.completedCount', { count: completed.size })}
          </span>
        </div>
        <div className="dag-filters" role="group" aria-label={tr('team.filterAria')}>
          <button
            type="button"
            className={`mode-switch-btn ${filter === 'all' ? 'execute-active' : ''}`}
            aria-pressed={filter === 'all'}
            onClick={() => setFilter('all')}
          >
            {tr('team.filter.all')}
          </button>
          <button
            type="button"
            className={`mode-switch-btn ${filter === 'scoped' ? 'execute-active' : ''}`}
            aria-pressed={filter === 'scoped'}
            onClick={() => setFilter('scoped')}
          >
            {tr('team.filter.scoped')}
          </button>
          <button
            type="button"
            className={`mode-switch-btn ${filter === 'blocked' ? 'plan-active' : ''}`}
            aria-pressed={filter === 'blocked'}
            onClick={() => setFilter('blocked')}
          >
            {isZh ? '受阻' : tr('team.filter.blocked')}
          </button>
        </div>
      </div>

      {selectedTask && (
        <section className="card" data-testid={`team-task-detail-${selectedTask.id}`}>
          <div className="card-title">
            <span className="card-title-left">
              <Eye size={14} />
              {tr('team.detailTitle')} · #{selectedTask.id}
            </span>
            <button
              type="button"
              className="btn sm ghost"
              onClick={() => setSelectedTaskId(null)}
            >
              <X size={12} />
              {tr('team.closeDetail')}
            </button>
          </div>
          <div style={{ display: 'flex', flexDirection: 'column', gap: 8 }}>
            <strong>{selectedTask.subject}</strong>
            {selectedTask.description && (
              <p style={{ margin: 0, color: 'var(--text-secondary)', fontSize: 12.5 }}>
                {selectedTask.description}
              </p>
            )}
            <div
              className="mono"
              style={{ display: 'flex', flexWrap: 'wrap', gap: 12, fontSize: 12 }}
            >
              <span>
                {tr('team.status')}: {selectedTask.status}
              </span>
              <span>
                {tr('team.revision')}: {selectedTask.revision}
              </span>
              <span>
                {tr('team.owner')}:{' '}
                {selectedTask.owner_name ?? selectedTask.owner_id ?? tr('team.unassigned')}
              </span>
            </div>
            <div style={{ display: 'flex', flexDirection: 'column', gap: 4, fontSize: 12 }}>
              <strong>{tr('team.lineage')}</strong>
              <span style={{ color: 'var(--text-secondary)' }}>
                {tr('team.upstream')}:{' '}
                {selectedTask.blocked_by.length > 0
                  ? selectedTask.blocked_by.join(', ')
                  : tr('team.noDependencies')}
              </span>
              <span style={{ color: 'var(--text-secondary)' }}>
                {tr('team.downstream')}:{' '}
                {downstreamDependents.length > 0
                  ? downstreamDependents.map((d) => `#${d.id} ${d.subject}`).join(', ')
                  : tr('team.noDependencies')}
              </span>
            </div>
            <div style={{ display: 'flex', gap: 8, flexWrap: 'wrap' }}>
              {selectedTask.status === 'in_progress' && (
                <button
                  type="button"
                  className="btn sm danger"
                  onClick={() => triggerCancel(selectedTask)}
                >
                  <Square size={12} />
                  {tr('team.cancelTask')}
                </button>
              )}
              {(selectedTask.status === 'blocked' || selectedTask.status === 'pending') && (
                <button
                  type="button"
                  className="btn sm"
                  onClick={() => triggerRetry(selectedTask)}
                >
                  <RotateCcw size={12} />
                  {tr('team.retryTask')}
                </button>
              )}
            </div>
          </div>
        </section>
      )}

      <div className="dag-board">
        {COLUMNS.map((col) => {
          const items = visibleTasks.filter((item) => item.status === col.key);
          return (
            <section key={col.key} className="dag-column">
              <div className="dag-column-header">
                <span style={{ display: 'inline-flex', alignItems: 'center', gap: 7 }}>
                  <span className={`status-dot ${col.dot}`} />
                  <span>{tr(col.labelKey)}</span>
                </span>
                <span className="count-badge">{items.length}</span>
              </div>

              {items.length === 0 ? (
                <div style={{ color: 'var(--text-muted)', fontSize: 12, padding: '4px 2px' }}>
                  {tr('team.none')}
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
                          {tr('team.done')}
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
                        <span>{tr('team.blockedBy', { deps: task.blocked_by.join(', ') })}</span>
                      </div>
                    )}

                    {task.write_scopes.length > 0 && (
                      <div className="dag-scope-callout">
                        <ShieldCheck size={12} style={{ flexShrink: 0 }} />
                        <span>{tr('team.scopes', { scopes: task.write_scopes.join(', ') })}</span>
                      </div>
                    )}

                    <div
                      className="mono"
                      style={{
                        color: 'var(--text-muted)',
                        fontSize: 11,
                        display: 'flex',
                        justifyContent: 'space-between',
                        alignItems: 'center',
                        gap: 6,
                        paddingTop: 4,
                        borderTop: '1px solid var(--border-subtle)',
                      }}
                    >
                      <span>
                        #{task.id} · rev {task.revision}
                      </span>
                      <span style={{ display: 'inline-flex', alignItems: 'center', gap: 6 }}>
                        {task.owner_name && (
                          <span style={{ color: 'var(--text-secondary)' }}>{task.owner_name}</span>
                        )}
                        <button
                          type="button"
                          className="btn sm ghost"
                          onClick={() =>
                            setSelectedTaskId((prev) => (prev === task.id ? null : task.id))
                          }
                        >
                          {tr('team.inspect')}
                        </button>
                      </span>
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
  return (
    <div className="panel-stack">
      {state && (state.failures > 0 || state.unavailable) && (
        <div className="dag-toolbar">
          <span role="status">
            {state.unavailable
              ? zh
                ? '暂时无法检查子代理状态。'
                : 'Could not check subagent status.'
              : failureMessage(state.failures, zh)}
          </span>
          <button className="btn sm" type="button" onClick={state.refresh}>
            {zh ? '重新检查' : 'Check again'}
          </button>
        </div>
      )}
      <TeamBoardPanel
        key={JSON.stringify([sessionId, blocked])}
        blocked={blocked}
        zh={zh}
        tasks={Array.isArray(tasks) ? tasks : []}
      />
    </div>
  );
}
