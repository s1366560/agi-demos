import React, { useState } from 'react';
import { Activity, CheckCircle2, Plus, Trash2 } from 'lucide-react';

import { auditLine, exemptionReason } from './pluginAudit';
import { PluginProcessDiagnostics } from './PluginProcessDiagnostics';
import { marketIssueText, safeMarketText } from './marketIssues';
import { healthMessage, marketIndexName, type PluginTranslate } from './pluginLabels';
import { useI18n } from '@/i18n/localeRuntime';
import type { TrustedPublisherDto } from '@/generated/TrustedPublisherDto';
import type { CompatibilityExemptionDto } from '@/generated/CompatibilityExemptionDto';
import type { MarketIndexConfigDto } from '@/generated/MarketIndexConfigDto';
import type { PluginDiagnosticsDto } from '@/generated/PluginDiagnosticsDto';
import type { InstalledPluginDto } from '@/generated/InstalledPluginDto';
import type { PluginLogEntryDto } from '@/generated/PluginLogEntryDto';

function profileLabel(t: PluginTranslate, profile: string) {
  switch (profile) {
    case 'desktop': return t('plugin.diag.desktop');
    case 'cloud': return t('plugin.diag.cloud');
    case 'headless': return t('plugin.diag.headless');
    case 'acp': return 'ACP';
    default: return profile;
  }
}

function indexKind(t: PluginTranslate, kind: string) {
  switch (kind) {
    case 'builtin': return t('plugin.diag.builtin');
    case 'dsh_v1': return t('plugin.diag.dsh');
    case 'dsh_hub_api': return t('plugin.diag.hub');
    default: return kind;
  }
}

export function PluginDiagnosticsTab({
  indexes,
  plugins = [],
  publishers = [],
  exemptions,
  logs,
  diagnostics,
  canEditIndexes = true, onFailure, onSuccess, onSaveIndexes,
  onRefreshIndexes,
  onAddPublisher,
  onRemovePublisher,
  onRevokeExemption,
  onClearLogs,
}: {
  indexes: MarketIndexConfigDto[];
  plugins?: InstalledPluginDto[];
  publishers?: TrustedPublisherDto[];
  exemptions: CompatibilityExemptionDto[];
  logs: PluginLogEntryDto[];
  diagnostics: PluginDiagnosticsDto | null;
  canEditIndexes?: boolean;
  onFailure?: (id: string, label: string) => void;
  onSuccess?: (id: string) => void;
  onSaveIndexes: (next: MarketIndexConfigDto[]) => Promise<void>;
  onRefreshIndexes?: (indexId?: string) => Promise<void>;
  onAddPublisher?: (publicKeyEd25519: string, label?: string) => Promise<void>;
  onRemovePublisher?: (keyId: string) => Promise<void>;
  onRevokeExemption: (pluginId: string) => Promise<void>;
  onClearLogs: () => Promise<void>;
}): React.JSX.Element {
  const { t, locale } = useI18n();
  const [editing, setEditing] = useState(false);
  async function run(id: string, label: string, request: () => Promise<void>) {
    if (editing) return;
    setEditing(true);
    try {
      await request();
      // Trusting a different key cannot verify an earlier request. Keep the
      // warning until checked, without retaining publisher input.
      if (id !== 'trust') onSuccess?.(id);
    } catch {
      onFailure?.(id, label);
    } finally {
      setEditing(false);
    }
  }
  const [original, setOriginal] = useState(false);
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
      .replace(/[^\p{L}\p{N}-]+/gu, '-');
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
    <div style={{ display: 'flex', flexDirection: 'column', gap: 14, overflowWrap: 'anywhere' }}>
      {diagnostics && (
        <div className="card" data-testid="plugin-diagnostics-card">
          <div className="card-title">
            <span style={{ display: 'inline-flex', alignItems: 'center', gap: 6 }}>
              <Activity size={15} />
              {t('plugin.diag.runtime')}
            </span>
            <span className="pill ok">API v{diagnostics.host_api_version}</span>
          </div>
          <div style={{ display: 'flex', flexWrap: 'wrap', gap: 8, marginBottom: 8 }}>
            <span className="pill">{t('plugin.diag.profile', { profile: profileLabel(t, diagnostics.profile) })}</span>
            <span className="pill">{t('plugin.diag.platform', { platform: diagnostics.platform })}</span>
            <span className={diagnostics.profile_dir_writable ? 'pill ok' : 'pill err'}>
              {t(diagnostics.profile_dir_writable ? 'plugin.diag.writable' : 'plugin.diag.readOnly')}
            </span>
            <span className={diagnostics.wasm_ptc_ready ? 'pill ok' : 'pill err'}>
              {t(diagnostics.wasm_ptc_ready ? 'plugin.diag.ready' : 'plugin.diag.unavailable')}
            </span>
            <span className="pill">{t('plugin.diag.fibers', { count: diagnostics.active_fibers_count })}</span>
            <span className="pill">{t('plugin.diag.capabilities', { count: diagnostics.active_capabilities_count })}</span>
            <span className="pill">{t('plugin.diag.installed', { count: diagnostics.installed_packages_count })}</span>
          </div>
          <div className="mono" style={{ fontSize: 11, color: 'var(--text-muted)' }}>
            {t('plugin.diag.directory', { path: diagnostics.profile_dir })}
          </div>
        </div>
      )}

      <PluginProcessDiagnostics plugins={plugins} />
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
              {t(busyRefresh ? 'plugin.hub.refreshing' : 'plugin.diag.refresh')}
            </button>
          )}
        </div>
        {indexes.map((idx) => {
          const check = idx.enabled && healthById.get(idx.id);
          const local = idx.kind === 'local_dir';
          const name = marketIndexName(t, idx);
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
              <span style={{ display: 'inline-flex', flex: '1 1 360px', alignItems: 'center', gap: 6, flexWrap: 'wrap' }}>
                <CheckCircle2 size={12} />
                <strong>{name}</strong>
                {local ? (
                  <span className="pill">{t('plugin.hostManaged')}</span>
                ) : (
                  <>
                    {t('plugin.diag.indexInfo', { kind: indexKind(t, idx.kind), priority: idx.priority })} —{' '}
                    <span className="mono">{safeMarketText(idx.url)}</span>
                  </>
                )}
                {idx.public_key && <span className="pill ok">{t('plugin.diag.signature')}</span>}
                {check && (
                  <span
                    className={check.ok ? 'pill ok' : 'pill err'}
                    title={check.ok ? healthMessage(t, check.message) : marketIssueText(t, check.message) ?? safeMarketText(check.message)}
                    style={{ whiteSpace: 'normal' }}
                  >
                    {check.ok ? t('plugin.diag.healthy') : healthMessage(t, check.message)}
                  </span>
                )}
              </span>
              {!local && <div style={{ display: 'flex', gap: 6, alignItems: 'center', marginLeft: 'auto' }}>
                <label style={{ display: 'inline-flex', alignItems: 'center', gap: 4 }}>
                  <input
                    type="checkbox"
                    disabled={!canEditIndexes || editing}
                    aria-label={t('plugin.diag.enableIndex', { name })}
                    checked={idx.enabled}
                    onChange={(e) =>
                      void run('indexes', t('plugin.marketIndexes'), () => onSaveIndexes(
                        indexes.map((x) => (x.id === idx.id ? { ...x, enabled: e.target.checked } : x)),
                      ))
                    }
                  />
                  {t('plugin.diag.enabled')}
                </label>
                {idx.kind !== 'builtin' && (
                  <button
                    type="button"
                    className="btn ghost sm"
                    disabled={!canEditIndexes || editing}
                    aria-label={t('plugin.diag.removeIndex', { name })}
                    onClick={() => void run('indexes', t('plugin.marketIndexes'), () => onSaveIndexes(indexes.filter((x) => x.id !== idx.id)))}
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
            aria-label={t('plugin.diag.indexName')}
            placeholder={t('plugin.diag.indexName')}
            value={newName}
            onChange={(e) => setNewName(e.target.value)}
          />
          <input
            className="text-input mono"
            style={{ flex: '1 1 200px' }}
            aria-label={t('plugin.diag.indexUrl')}
            placeholder="https://example.com/index.json"
            value={newUrl}
            onChange={(e) => setNewUrl(e.target.value)}
          />
          <input
            className="text-input mono"
            style={{ flex: '1 1 180px' }}
            aria-label={t('plugin.diag.indexKey')}
            placeholder={t('plugin.diag.indexKey')}
            value={newPublicKey}
            onChange={(e) => setNewPublicKey(e.target.value)}
          />
          <select
            className="text-input"
            style={{ width: 135 }}
            aria-label={t('plugin.diag.indexKind')}
            value={newKind}
            onChange={(e) => setNewKind(e.target.value as 'dsh_v1' | 'dsh_hub_api')}
          >
            <option value="dsh_v1">{t('plugin.diag.dsh')}</option>
            <option value="dsh_hub_api">{t('plugin.diag.hub')}</option>
          </select>
          <button type="button" className="btn sm" disabled={!canEditIndexes || editing} onClick={() => {
            if (newName.trim() && newUrl.trim()) void run('indexes', t('plugin.diag.addIndex'), handleAddIndex);
          }}>
            <Plus size={12} /> {t('plugin.diag.addIndex')}
          </button>
        </div>
      </div>

      {onAddPublisher && onRemovePublisher && (
        <div
          className="card"
          style={{ display: 'flex', flexDirection: 'column', gap: 8 }}
          data-testid="trusted-publishers-card"
        >
          <div className="card-title">{t('plugin.diag.publishers', { count: publishers.length })}</div>
          {publishers.length === 0 ? (
            <div style={{ fontSize: 12, color: 'var(--text-muted)' }}>
              {t('plugin.diag.noPublishers')}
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
                  aria-label={t('plugin.diag.removePublisher', { id: pub.key_id })}
                  disabled={editing}
                  onClick={() => void run('remove:' + pub.key_id, t('plugin.publisherKey'), () => onRemovePublisher(pub.key_id))}
                >
                  <Trash2 size={12} />
                </button>
              </div>
            ))
          )}
          <div style={{ display: 'flex', gap: 6, flexWrap: 'wrap', marginTop: 4 }}>
            <input
              aria-label={t('plugin.diag.publisherLabel')}
              className="text-input"
              style={{ width: 160 }}
              placeholder={t('plugin.diag.label')}
              value={pubLabelInput}
              onChange={(e) => setPubLabelInput(e.target.value)}
            />
            <input
              aria-label={t('plugin.diag.publisherKey')}
              className="text-input mono"
              style={{ flex: '1 1 240px', minWidth: 0 }}
              placeholder={t('plugin.diag.keyPlaceholder')}
              value={pubKeyInput}
              onChange={(e) => setPubKeyInput(e.target.value)}
            />
            <button type="button" className="btn sm" disabled={editing} onClick={() => {
              if (pubKeyInput.trim()) void run('trust', t('plugin.diag.trust'), handleAddPublisher);
            }}>
              <Plus size={12} /> {t('plugin.diag.trust')}
            </button>
          </div>
        </div>
      )}

      {exemptions.length > 0 && (
        <div className="card">
          <div className="card-title">{t('plugin.diag.exemptions', { count: exemptions.length })}</div>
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
                <strong className="mono">{ex.plugin_id}</strong> v{ex.allowed_version} — {exemptionReason(t, ex.reason)}
              </span>
              <button
                type="button"
                className="btn ghost sm"
                disabled={editing}
                onClick={() => void run('revoke:' + ex.plugin_id, t('plugin.diag.revoke'), () => onRevokeExemption(ex.plugin_id))}
              >
                {t('plugin.diag.revoke')}
              </button>
            </div>
          ))}
        </div>
      )}

      <div className="card">
        <div className="card-title" style={{ flexWrap: 'wrap' }}>
          <span style={{ marginRight: 'auto' }}>{t('plugin.diag.logs', { count: logs.length })}</span>
          {logs.length > 0 && locale !== 'en' && (
            <button type="button" className="btn ghost sm" onClick={() => setOriginal(!original)}>
              {t(original ? 'plugin.diag.translated' : 'plugin.diag.original')}
            </button>
          )}
          <button type="button" className="btn ghost sm" disabled={editing}
            onClick={() => void run('logs', t('plugin.diag.clear'), onClearLogs)}>
            {t('plugin.diag.clear')}
          </button>
        </div>
        {logs.length === 0 ? (
          <div style={{ fontSize: 12, color: 'var(--text-muted)' }}>{t('plugin.diag.noLogs')}</div>
        ) : (
          <div style={{ display: 'flex', flexDirection: 'column', gap: 4, maxHeight: 240, overflow: 'auto' }}>
            {logs.map((entry, i) => (
              <div key={`${entry.timestamp_ms}-${i}`} className="mono" style={{ fontSize: 11 }}>
                {auditLine(t, entry, original || locale === 'en')}
              </div>
            ))}
          </div>
        )}
      </div>
    </div>
  );
}
