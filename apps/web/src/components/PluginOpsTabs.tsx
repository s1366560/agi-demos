import { usePanelRecords, type PanelIssues } from '@/host/notifications/panels';
import { marketIssueText } from './marketIssues';
import { displayText } from '@/host/notifications/displayText';
import React, { useState } from 'react';
import { FileSearch, ListChecks, ShieldAlert, XCircle } from 'lucide-react';

import { PluginInstallReview, type InstallPlugin } from './PluginInstallReview';
import { compatibilityLabel, pluginKindLabel } from './pluginLabels';
import type { PendingRestartItemDto } from '@/generated/PendingRestartItemDto';
import type { PluginInspectDto } from '@/generated/PluginInspectDto';
import type { PluginTaskDto } from '@/generated/PluginTaskDto';
import { useI18n } from '@/i18n/localeRuntime';

export function PluginCustomInstallTab({
  onInspect,
  onInstall,
  profile,
  canManageGrants,
}: {
  profile?: string;
  canManageGrants?: boolean;
  onInspect: (spec: string) => Promise<PluginInspectDto | null>;
  onInstall: InstallPlugin;
}): React.JSX.Element {
  const { t } = useI18n();
  const [spec, setSpec] = useState('');
  const [preview, setPreview] = useState<PluginInspectDto | null>(null);
  const [busy, setBusy] = useState(false);

  const handlePreview = async (): Promise<void> => {
    if (!spec.trim()) return;
    setPreview(null);
    setBusy(true);
    try {
      const res = await onInspect(spec.trim());
      setPreview(res);
    } finally {
      setBusy(false);
    }
  };

  return (
    <div style={{ display: 'flex', flexDirection: 'column', gap: 14 }}>
      <div className="card" style={{ display: 'flex', flexDirection: 'column', gap: 10 }}>
        <div className="card-title">{t('plugin.ops.installTitle')}</div>
        <div style={{ fontSize: 12, color: 'var(--text-muted)' }}>
          {t('plugin.ops.installHint')}
        </div>
        <div style={{ display: 'flex', gap: 8, flexWrap: 'wrap' }}>
          <input
            aria-label={t('plugin.ops.spec')}
            className="text-input mono"
            style={{ flex: '1 1 280px', minWidth: 0 }}
            placeholder={t('plugin.ops.specPlaceholder')}
            value={spec}
            disabled={busy}
            onChange={(e) => {
              setPreview(null);
              setSpec(e.target.value);
            }}
          />
          <button type="button" className="btn" disabled={busy} onClick={() => void handlePreview()}>
            <FileSearch size={13} />
            {t('plugin.ops.inspect')}
          </button>
        </div>
      </div>

      {preview && (
        <div className="card" data-testid="custom-inspect-preview">
          <div className="card-title">
            <span>
              {t('plugin.ops.report', { name: preview.name, version: preview.version })}
            </span>
            <span className={preview.entries_valid ? 'pill ok' : 'pill err'}>
              {t(preview.entries_valid ? 'plugin.ops.entriesValid' : 'plugin.ops.entryError')}
            </span>
          </div>
          <div style={{ fontSize: 12, color: 'var(--text-muted)', marginBottom: 8 }}>
            {preview.description}
          </div>
          {preview.entry_error && <div className="host-issue" role="alert">{t('notice.reviewAction')}</div>}
          <div style={{ display: 'flex', flexWrap: 'wrap', gap: 6 }}>
            <span className="pill">{pluginKindLabel(t, preview.kind)}</span>
            <span
              className={
                preview.compatibility.state === 'compatible' ? 'pill ok' : 'pill err'
              }
            >
              {t('plugin.ops.compatibility', { state: compatibilityLabel(t, preview.compatibility.state) })}
            </span>
            {preview.declared_tools.map((name) => (
              <span key={name} className="pill ok mono">
                {t('plugin.ops.tool', { name })}
              </span>
            ))}
            {preview.has_skills && <span className="pill">{t('plugin.ops.skills')}</span>}
            {preview.has_workflows && <span className="pill">{t('plugin.ops.workflows')}</span>}
            {preview.has_rules && <span className="pill">{t('plugin.ops.rules')}</span>}
            {preview.has_ui_assets && <span className="pill ok">{t('plugin.ops.uiAssets')}</span>}
            {preview.declared_routes.map((r) => (
              <span key={`${r.method}:${r.path}`} className="pill mono">
                {r.method} {r.path}
              </span>
            ))}
            {preview.permissions_required.map((perm) => (
              <span key={perm} className="pill mono">
                {t('plugin.ops.permission', { name: perm })}
              </span>
            ))}
          </div>
          <PluginInstallReview
            spec={spec.trim()}
            report={preview}
            profile={profile}
            canManageGrants={canManageGrants}
            onInstall={onInstall}
          />
        </div>
      )}
    </div>
  );
}

export function PluginTasksTab({
  tasks,
  profile,
  pendingRestarts,
  onCancelTask, panel,
}: {
  panel?: ReturnType<PanelIssues['for']>;
  profile?: string;
  tasks: PluginTaskDto[];
  pendingRestarts: PendingRestartItemDto[];
  onCancelTask: (taskId: string) => Promise<void>;
}): React.JSX.Element {
  const { t } = useI18n();
  const records = usePanelRecords(panel);
  const message = (text: string) => marketIssueText(t, text) || displayText(text) || t('notice.pluginIssue');
  const taskLabel = (value: string): string => {
    const key = `plugin.ops.task.${value}`;
    const label = t(key);
    return label === key ? value : label;
  };

  return (
    <div style={{ display: 'flex', flexDirection: 'column', gap: 14 }}>
      {pendingRestarts.length > 0 && (
        <div className="card" data-testid="pending-restarts-banner">
          <div className="card-title">
            <span style={{ display: 'inline-flex', alignItems: 'center', gap: 6 }}>
              <ShieldAlert size={14} />
              {t('plugin.ops.pending', { count: pendingRestarts.length })}
            </span>
          </div>
          {pendingRestarts.map((item) => (
            <div key={item.plugin_id} style={{ fontSize: 12, color: 'var(--text-muted)' }}>
              <strong>{item.plugin_id}</strong> · {item.reason === 'package declares a startup profile patch file'
                ? t('plugin.ops.startupPatch')
                : item.reason}
            </div>
          ))}
        </div>
      )}

      {tasks.length === 0 ? (
        <div className="card" style={{ color: 'var(--text-muted)', fontSize: 13 }}>
          <ListChecks size={14} /> {t('plugin.ops.empty')}
        </div>
      ) : (
        tasks.map((task) => (
          <div key={task.id} className="card" data-testid={`plugin-task-${task.id}`}>
            <div className="card-title" style={{ flexWrap: 'wrap' }}>
              <span className="mono" style={{ overflowWrap: 'anywhere' }}>
                {taskLabel(task.kind)} · {task.plugin_id}
              </span>
              <div style={{ display: 'flex', gap: 6, alignItems: 'center' }}>
                <span
                  className={
                    task.status === 'done'
                      ? 'pill ok'
                      : task.status === 'failed'
                        ? 'pill err'
                        : 'pill'
                  }
                >
                  {t('plugin.ops.progress', { status: taskLabel(task.status), progress: task.progress })}
                </span>
                {(task.status === 'pending' || task.status === 'running') && (
                  <button
                    type="button"
                    className="btn ghost sm"
                    onClick={() => void onCancelTask(task.id)}
                  >
                    <XCircle size={12} /> {t('common.cancel')}
                  </button>
                )}
              </div>
            </div>
            <div
              style={{
                height: 6,
                background: 'var(--bg-track)',
                borderRadius: 99,
                overflow: 'hidden',
                marginBottom: 8,
              }}
            >
              <div
                style={{
                  width: `${task.progress}%`,
                  height: '100%',
                  background: task.status === 'failed' ? 'var(--danger)' : 'var(--accent)',
                  transition: 'width 150ms ease',
                }}
              />
            </div>
            <div style={{ fontSize: 11, color: 'var(--text-muted)', marginBottom: 6 }}>
              {t('plugin.ops.stage', { stage: taskLabel(task.stage) })}
              {task.needs_restart && <> · {t('plugin.ops.restart')}</>}
              {task.status === 'done' && task.needs_reload && <> · {t('plugin.ops.refreshRequested')}</>}
            </div>
            {records.has('task:'+task.id) && <button type="button" className="btn sm ghost"
              onClick={()=>panel?.resolve('task:'+task.id)}>{t('notice.checked')}</button>}
            {task.error?.startsWith('plugin_manager/parallel_slots_busy:') ? (
              <div role="status">{t(task.error === 'plugin_manager/parallel_slots_busy: workspace layout'
                ? 'plugin.ops.layoutBusy' : 'plugin.releaseBusy')}</div>
            ) : task.error && <details>
                <summary className="host-issue">{t('notice.pluginFailure')}</summary>
                <p>{message(task.error)}</p>
              </details>}
            {task.kind === 'update' && task.error === 'parallel release requires additional permissions' && (
              <div>{t('plugin.ops.updatePermissions')}</div>
            )}
            {task.status === 'failed' && task.error === 'cannot change session binding contract or stream interface during replacement' && (
              <div>{t(profile === 'desktop' ? 'plugin.ops.updateDesktop' : 'plugin.ops.updateHost')}</div>
            )}
            {task.kind === 'update' && task.error?.startsWith('parallel mount failed (rolled back):') && (
              <div>{t('plugin.ops.updateRolledBack')}</div>
            )}
            {task.lines.length > 0 && (
              <pre
                className="mono"
                style={{
                  fontSize: 11,
                  padding: 8,
                  background: 'var(--bg-subcard)',
                  borderRadius: 6,
                  maxHeight: 140,
                  overflow: 'auto',
                  margin: 0,
                }}
              >
                {task.lines.map(message).join('\n')}
              </pre>
            )}
          </div>
        ))
      )}
    </div>
  );
}
