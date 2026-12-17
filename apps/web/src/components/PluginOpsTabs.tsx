import React, { useState } from 'react';
import {
  Activity,
  CheckCircle2,
  FileSearch,
  ListChecks,
  Plus,
  ShieldAlert,
  Trash2,
  XCircle,
} from 'lucide-react';

import { PluginInstallReview, type InstallPlugin } from './PluginInstallReview';
import { useI18n } from '@/i18n/localeRuntime';
import type { CompatibilityExemptionDto } from '@/generated/CompatibilityExemptionDto';
import type { MarketIndexConfigDto } from '@/generated/MarketIndexConfigDto';
import type { PendingRestartItemDto } from '@/generated/PendingRestartItemDto';
import type { PluginDiagnosticsDto } from '@/generated/PluginDiagnosticsDto';
import type { PluginInspectDto } from '@/generated/PluginInspectDto';
import type { PluginLogEntryDto } from '@/generated/PluginLogEntryDto';
import type { PluginTaskDto } from '@/generated/PluginTaskDto';

export function PluginCustomInstallTab({
  onInspect,
  onInstall,
  profile,
}: {
  profile?: string;
  onInspect: (spec: string) => Promise<PluginInspectDto | null>;
  onInstall: InstallPlugin;
}): React.JSX.Element {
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
        <div className="card-title">Install Local Package or Custom Spec</div>
        <div style={{ fontSize: 12, color: 'var(--text-muted)' }}>
          Inspect a local <code>.agipkg</code> file, plugin directory or catalog ID before installing.
        </div>
        <div style={{ display: 'flex', gap: 8 }}>
          <input
            aria-label="Custom plugin spec or local path"
            className="text-input mono"
            style={{ flex: 1 }}
            placeholder="/path/to/plugin.agipkg or a catalog ID"
            value={spec}
            disabled={busy}
            onChange={(e) => {
              setPreview(null);
              setSpec(e.target.value);
            }}
          />
          <button type="button" className="btn" disabled={busy} onClick={() => void handlePreview()}>
            <FileSearch size={13} />
            Preflight Inspect
          </button>
        </div>
      </div>

      {preview && (
        <div className="card" data-testid="custom-inspect-preview">
          <div className="card-title">
            <span>
              Preflight Report: {preview.name} v{preview.version}
            </span>
            <span className={preview.entries_valid ? 'pill ok' : 'pill err'}>
              {preview.entries_valid ? 'entries valid' : 'entry error'}
            </span>
          </div>
          <div style={{ fontSize: 12, color: 'var(--text-muted)', marginBottom: 8 }}>
            {preview.description}
          </div>
          {preview.entry_error && <div className="pill err">{preview.entry_error}</div>}
          <div style={{ display: 'flex', flexWrap: 'wrap', gap: 6 }}>
            <span className="pill">{preview.kind}</span>
            <span
              className={
                preview.compatibility.state === 'compatible' ? 'pill ok' : 'pill err'
              }
            >
              compat: {preview.compatibility.state}
            </span>
            {preview.declared_tools.map((t) => (
              <span key={t} className="pill ok mono">
                tool:{t}
              </span>
            ))}
            {preview.has_skills && <span className="pill">skills</span>}
            {preview.has_workflows && <span className="pill">workflows</span>}
            {preview.has_rules && <span className="pill">rules</span>}
            {preview.has_ui_assets && <span className="pill ok">ui assets</span>}
            {preview.declared_routes.map((r) => (
              <span key={`${r.method}:${r.path}`} className="pill mono">
                {r.method} {r.path}
              </span>
            ))}
            {preview.permissions_required.map((perm) => (
              <span key={perm} className="pill mono">
                perm:{perm}
              </span>
            ))}
          </div>
          <PluginInstallReview
            spec={spec.trim()}
            report={preview}
            profile={profile}
            onInstall={onInstall}
          />
        </div>
      )}
    </div>
  );
}

export function PluginTasksTab({
  tasks,
  pendingRestarts,
  onCancelTask,
}: {
  tasks: PluginTaskDto[];
  pendingRestarts: PendingRestartItemDto[];
  onCancelTask: (taskId: string) => Promise<void>;
}): React.JSX.Element {
  return (
    <div style={{ display: 'flex', flexDirection: 'column', gap: 14 }}>
      {pendingRestarts.length > 0 && (
        <div className="card" data-testid="pending-restarts-banner">
          <div className="card-title">
            <span style={{ display: 'inline-flex', alignItems: 'center', gap: 6 }}>
              <ShieldAlert size={14} />
              Pending UI Reload / Host Notifications ({pendingRestarts.length})
            </span>
          </div>
          {pendingRestarts.map((item) => (
            <div key={item.plugin_id} style={{ fontSize: 12, color: 'var(--text-muted)' }}>
              <strong>{item.plugin_id}</strong>: {item.reason}
            </div>
          ))}
        </div>
      )}

      {tasks.length === 0 ? (
        <div className="card" style={{ color: 'var(--text-muted)', fontSize: 13 }}>
          <ListChecks size={14} /> No plugin install/update/uninstall tasks recorded yet.
        </div>
      ) : (
        tasks.map((task) => (
          <div key={task.id} className="card" data-testid={`plugin-task-${task.id}`}>
            <div className="card-title">
              <span className="mono">
                {task.kind.toUpperCase()} · {task.plugin_id}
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
                  {task.status} ({task.progress}%)
                </span>
                {(task.status === 'pending' || task.status === 'running') && (
                  <button
                    type="button"
                    className="btn ghost sm"
                    onClick={() => void onCancelTask(task.id)}
                  >
                    <XCircle size={12} /> Cancel
                  </button>
                )}
              </div>
            </div>
            <div
              style={{
                height: 6,
                background: 'var(--bg-subtle)',
                borderRadius: 99,
                overflow: 'hidden',
                marginBottom: 8,
              }}
            >
              <div
                style={{
                  width: `${task.progress}%`,
                  height: '100%',
                  background: task.status === 'failed' ? '#ef4444' : 'var(--accent)',
                  transition: 'width 150ms ease',
                }}
              />
            </div>
            <div style={{ fontSize: 11, color: 'var(--text-muted)', marginBottom: 6 }}>
              stage: {task.stage}
              {task.needs_restart ? ' · restart required' : ' · hot-applied (no restart)'}
              {task.needs_reload ? ' · UI slots refreshed' : ''}
            </div>
            {task.error && <div className="pill err">{task.error}</div>}
            {task.lines.length > 0 && (
              <pre
                className="mono"
                style={{
                  fontSize: 11,
                  padding: 8,
                  background: 'var(--bg-subtle)',
                  borderRadius: 6,
                  maxHeight: 140,
                  overflow: 'auto',
                  margin: 0,
                }}
              >
                {task.lines.join('\n')}
              </pre>
            )}
          </div>
        ))
      )}
    </div>
  );
}

export function PluginDiagnosticsTab({
  indexes,
  publishers = [],
  exemptions,
  logs,
  diagnostics,
  onSaveIndexes,
  onRefreshIndexes,
  onAddPublisher,
  onRemovePublisher,
  onRevokeExemption,
  onClearLogs,
}: {
  indexes: MarketIndexConfigDto[];
  publishers?: import('@/generated/TrustedPublisherDto').TrustedPublisherDto[];
  exemptions: CompatibilityExemptionDto[];
  logs: PluginLogEntryDto[];
  diagnostics: PluginDiagnosticsDto | null;
  onSaveIndexes: (next: MarketIndexConfigDto[]) => Promise<void>;
  onRefreshIndexes?: (indexId?: string) => Promise<void>;
  onAddPublisher?: (publicKeyEd25519: string, label?: string) => Promise<void>;
  onRemovePublisher?: (keyId: string) => Promise<void>;
  onRevokeExemption: (pluginId: string) => Promise<void>;
  onClearLogs: () => Promise<void>;
}): React.JSX.Element {
  const { t } = useI18n();
  const [newName, setNewName] = useState('');
  const [newUrl, setNewUrl] = useState('');
  const [newKind, setNewKind] = useState<'dsh_v1' | 'dsh_hub_api'>('dsh_v1');
  const [newPublicKey, setNewPublicKey] = useState('');
  const [pubKeyInput, setPubKeyInput] = useState('');
  const [pubLabelInput, setPubLabelInput] = useState('');
  const [busyRefresh, setBusyRefresh] = useState(false);

  const healthById = new Map((diagnostics?.index_checks ?? []).map((c) => [c.id, c]));

  const handleAddIndex = async (): Promise<void> => {
    if (!newName.trim() || !newUrl.trim()) return;
    const id = newName
      .trim()
      .toLowerCase()
      .replace(/[^a-z0-9-]+/g, '-');
    await onSaveIndexes([
      ...indexes,
      {
        id,
        name: newName.trim(),
        url: newUrl.trim(),
        kind: newKind,
        enabled: true,
        priority: indexes.length + 1,
        ...(newPublicKey.trim() ? { public_key: newPublicKey.trim() } : {}),
      },
    ]);
    setNewName('');
    setNewUrl('');
    setNewPublicKey('');
  };

  const handleAddPublisher = async (): Promise<void> => {
    if (!onAddPublisher || !pubKeyInput.trim()) return;
    await onAddPublisher(pubKeyInput.trim(), pubLabelInput.trim() || undefined);
    setPubKeyInput('');
    setPubLabelInput('');
  };

  return (
    <div style={{ display: 'flex', flexDirection: 'column', gap: 14 }}>
      {diagnostics && (
        <div className="card" data-testid="plugin-diagnostics-card">
          <div className="card-title">
            <span style={{ display: 'inline-flex', alignItems: 'center', gap: 6 }}>
              <Activity size={15} />
              Plugin Runtime Diagnostics
            </span>
            <span className="pill ok">API v{diagnostics.host_api_version}</span>
          </div>
          <div style={{ display: 'flex', flexWrap: 'wrap', gap: 8, marginBottom: 8 }}>
            <span className="pill">profile: {diagnostics.profile}</span>
            <span className="pill">platform: {diagnostics.platform}</span>
            <span className={diagnostics.profile_dir_writable ? 'pill ok' : 'pill err'}>
              storage writable: {diagnostics.profile_dir_writable ? 'yes' : 'no'}
            </span>
            <span className={diagnostics.wasm_ptc_ready ? 'pill ok' : 'pill err'}>
              QuickJS-NG WASM: {diagnostics.wasm_ptc_ready ? 'ready' : 'unavailable'}
            </span>
            <span className="pill">fibers: {diagnostics.active_fibers_count}</span>
            <span className="pill">capabilities: {diagnostics.active_capabilities_count}</span>
            <span className="pill">installed: {diagnostics.installed_packages_count}</span>
          </div>
          <div className="mono" style={{ fontSize: 11, color: 'var(--text-muted)' }}>
            profile_dir: {diagnostics.profile_dir}
          </div>
        </div>
      )}

      <div className="card" style={{ display: 'flex', flexDirection: 'column', gap: 8 }}>
        <div className="card-title">
          <span>{t('plugin.marketIndexes')}</span>
          {onRefreshIndexes && (
            <button
              type="button"
              className="btn ghost sm"
              disabled={busyRefresh}
              onClick={() => {
                setBusyRefresh(true);
                void onRefreshIndexes().finally(() => setBusyRefresh(false));
              }}
            >
              {busyRefresh ? 'Refreshing...' : 'Refresh All'}
            </button>
          )}
        </div>
        {indexes.map((idx) => {
          const check = healthById.get(idx.id);
          const local = idx.kind === 'local_dir';
          return (
            <div
              key={idx.id}
              style={{
                display: 'flex',
                justifyContent: 'space-between',
                alignItems: 'center',
                gap: 8,
                fontSize: 12,
                flexWrap: 'wrap',
              }}
            >
              <span style={{ display: 'inline-flex', alignItems: 'center', gap: 6, flexWrap: 'wrap' }}>
                <CheckCircle2 size={12} />
                {local ? (
                  <>
                    <strong>{t('plugin.localMarket')}</strong>
                    <span className="pill">{t('plugin.hostManaged')}</span>
                  </>
                ) : (
                  <>
                    <strong>{idx.name}</strong> ({idx.kind}, p={idx.priority}) —{' '}
                    <span className="mono">{idx.url}</span>
                  </>
                )}
                {idx.public_key && <span className="pill ok">signed</span>}
                {check && (
                  <span className={check.ok ? 'pill ok' : 'pill err'} title={check.message}>
                    {check.ok ? 'healthy' : check.message}
                  </span>
                )}
              </span>
              {!local && <div style={{ display: 'flex', gap: 6, alignItems: 'center' }}>
                <label style={{ display: 'inline-flex', alignItems: 'center', gap: 4 }}>
                  <input
                    type="checkbox"
                    checked={idx.enabled}
                    onChange={(e) =>
                      void onSaveIndexes(
                        indexes.map((x) => (x.id === idx.id ? { ...x, enabled: e.target.checked } : x)),
                      )
                    }
                  />
                  enabled
                </label>
                {idx.kind !== 'builtin' && (
                  <button
                    type="button"
                    className="btn ghost sm"
                    aria-label={`Remove index ${idx.name}`}
                    onClick={() => void onSaveIndexes(indexes.filter((x) => x.id !== idx.id))}
                  >
                    <Trash2 size={12} />
                  </button>
                )}
              </div>}
            </div>
          );
        })}
        <div style={{ display: 'flex', gap: 6, flexWrap: 'wrap', marginTop: 6 }}>
          <input
            className="text-input"
            style={{ width: 150 }}
            placeholder="Index name"
            value={newName}
            onChange={(e) => setNewName(e.target.value)}
          />
          <input
            className="text-input mono"
            style={{ flex: '1 1 200px' }}
            placeholder="https://example.com/index.json"
            value={newUrl}
            onChange={(e) => setNewUrl(e.target.value)}
          />
          <input
            className="text-input mono"
            style={{ flex: '1 1 180px' }}
            placeholder="Ed25519 public key (optional)"
            value={newPublicKey}
            onChange={(e) => setNewPublicKey(e.target.value)}
          />
          <select
            className="text-input"
            style={{ width: 135 }}
            value={newKind}
            onChange={(e) => setNewKind(e.target.value as 'dsh_v1' | 'dsh_hub_api')}
          >
            <option value="dsh_v1">DSH Format 1</option>
            <option value="dsh_hub_api">DSH Hub API</option>
          </select>
          <button type="button" className="btn sm" onClick={() => void handleAddIndex()}>
            <Plus size={12} /> Add Index
          </button>
        </div>
      </div>

      {onAddPublisher && onRemovePublisher && (
        <div
          className="card"
          style={{ display: 'flex', flexDirection: 'column', gap: 8 }}
          data-testid="trusted-publishers-card"
        >
          <div className="card-title">Trusted Publishers ({publishers.length})</div>
          {publishers.length === 0 ? (
            <div style={{ fontSize: 12, color: 'var(--text-muted)' }}>
              No custom trusted publisher keys configured in this profile.
            </div>
          ) : (
            publishers.map((pub) => (
              <div
                key={pub.key_id}
                style={{
                  display: 'flex',
                  justifyContent: 'space-between',
                  alignItems: 'center',
                  gap: 8,
                  fontSize: 12,
                }}
              >
                <span>
                  <strong className="mono">{pub.key_id}</strong>
                  {pub.label ? ` — ${pub.label}` : ''}
                </span>
                <button
                  type="button"
                  className="btn ghost sm"
                  aria-label={`Remove publisher ${pub.key_id}`}
                  onClick={() => void onRemovePublisher(pub.key_id)}
                >
                  <Trash2 size={12} />
                </button>
              </div>
            ))
          )}
          <div style={{ display: 'flex', gap: 6, flexWrap: 'wrap', marginTop: 4 }}>
            <input
              aria-label="Publisher label"
              className="text-input"
              style={{ width: 160 }}
              placeholder="Label (optional)"
              value={pubLabelInput}
              onChange={(e) => setPubLabelInput(e.target.value)}
            />
            <input
              aria-label="Publisher Ed25519 public key"
              className="text-input mono"
              style={{ flex: '1 1 240px' }}
              placeholder="Base64 Ed25519 public key"
              value={pubKeyInput}
              onChange={(e) => setPubKeyInput(e.target.value)}
            />
            <button type="button" className="btn sm" onClick={() => void handleAddPublisher()}>
              <Plus size={12} /> Trust Publisher
            </button>
          </div>
        </div>
      )}

      {exemptions.length > 0 && (
        <div className="card">
          <div className="card-title">Compatibility Exemptions ({exemptions.length})</div>
          {exemptions.map((ex) => (
            <div
              key={ex.plugin_id}
              style={{
                display: 'flex',
                justifyContent: 'space-between',
                alignItems: 'center',
                fontSize: 12,
                padding: '4px 0',
              }}
            >
              <span>
                <strong className="mono">{ex.plugin_id}</strong> v{ex.allowed_version} — {ex.reason}
              </span>
              <button
                type="button"
                className="btn ghost sm"
                onClick={() => void onRevokeExemption(ex.plugin_id)}
              >
                Revoke
              </button>
            </div>
          ))}
        </div>
      )}

      <div className="card">
        <div className="card-title">
          <span>Operation Audit Logs ({logs.length})</span>
          <button type="button" className="btn ghost sm" onClick={() => void onClearLogs()}>
            Clear
          </button>
        </div>
        {logs.length === 0 ? (
          <div style={{ fontSize: 12, color: 'var(--text-muted)' }}>No plugin logs recorded.</div>
        ) : (
          <div style={{ display: 'flex', flexDirection: 'column', gap: 4, maxHeight: 240, overflow: 'auto' }}>
            {logs.map((entry, i) => (
              <div key={`${entry.timestamp_ms}-${i}`} className="mono" style={{ fontSize: 11 }}>
                [{entry.level.toUpperCase()}][{entry.category}]
                {entry.plugin_id ? ` [${entry.plugin_id}]` : ''} {entry.message}
              </div>
            ))}
          </div>
        )}
      </div>
    </div>
  );
}
