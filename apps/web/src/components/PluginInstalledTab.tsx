import React, { useState } from 'react';
import { Power, RefreshCw, ShieldCheck, Sliders, Trash2 } from 'lucide-react';
import { ConfirmDialog } from '@agistack/ui-primitives';

import { PluginRollback, type RollbackAction } from './PluginRollback';
import { PluginGrantsEditor } from './PluginGrantsEditor';
import { pluginKindLabel, type PluginTranslate } from './pluginLabels';
import { useI18n } from '@/i18n/localeRuntime';
import { categoryOf, type Access } from '@/host/settings/catalog';
import type { UiAssemblySettingsSectionDto as Section } from '@/generated/UiAssemblySettingsSectionDto';
import type { PluginRuntimeKind } from '@/generated/PluginRuntimeKind';
import type { InstalledPluginDto } from '@/generated/InstalledPluginDto';
import type { PluginUpdateCandidateDto } from '@/generated/PluginUpdateCandidateDto';

export interface PluginEditorOptions {
  access: Access;
  sections?: Section[];
  onConfigure?: (plugin: InstalledPluginDto) => void;
}

export interface PluginInstalledTabProps extends PluginEditorOptions {
  plugins: InstalledPluginDto[];
  updates?: PluginUpdateCandidateDto[];
  checkingUpdates?: boolean;
  batchState?: 'previewing' | 'review' | 'applying';
  patchRevision?: number;
  refreshing?: boolean;
  onToggle: (pluginId: string, enabled: boolean, cascade?: boolean) => Promise<void>;
  onUpdatePermissions: (pluginId: string, grantedPermissions: string[], revision: number) => Promise<void>;
  onUpdate: (pluginId: string, targetVersion?: string) => Promise<void>;
  onRollback?: RollbackAction;
  onCheckUpdates?: () => Promise<void>;
  onUpdateAll?: (updates: PluginUpdateCandidateDto[]) => Promise<void>;
  onUninstall: (pluginId: string) => Promise<void>;
}

type KindFilter = 'all' | PluginRuntimeKind;

function stateLabel(t: PluginTranslate, state: string): string {
  switch (state) {
    case 'pending': return t('plugin.installedTab.pending');
    case 'loading': return t('plugin.installedTab.loading');
    case 'active': return t('plugin.installedTab.active');
    case 'failed': return t('plugin.installedTab.failed');
    case 'unloading': return t('plugin.installedTab.unloading');
    case 'disposed': return t('plugin.installedTab.disposed');
    default: return state;
  }
}

function sourceLabel(t: PluginTranslate, source: string): string {
  if (source === 'packaged') return t('plugin.installedTab.packaged');
  if (source === 'local') return t('plugin.installedTab.local');
  if (source.startsWith('local:')) return t('plugin.installedTab.localPath', { path: source.slice(6) });
  if (source.startsWith('market:')) return t('plugin.installedTab.market', { index: source.slice(7) });
  if (source.startsWith('url:')) return t('plugin.installedTab.url', { url: source.slice(4) });
  return source;
}

export function PluginInstalledTab({
  plugins, updates: candidates = [], checkingUpdates = false, batchState, patchRevision, refreshing,
  access, sections = [], onConfigure,
  onToggle,
  onUpdatePermissions,
  onUpdate,
  onRollback,
  onCheckUpdates,
  onUpdateAll,
  onUninstall,
}: PluginInstalledTabProps): React.JSX.Element {
  const [filter, setFilter] = useState<KindFilter>('all');
  const { t } = useI18n();
  const [expanded, setExpanded] = useState<string | null>(null);

  const [editingPermsId, setEditingPermsId] = useState<string | null>(null);
  const [busyId, setBusyId] = useState<string | null>(null);
  const [pendingAction, setPendingAction] = useState<{
    pluginId: string;
    title: string;
    description: string;
    confirmLabel: string;
    run: () => Promise<void>;
  } | null>(null);

  const visible = plugins.filter(p => filter === 'all' || p.kind === filter);
  const versions = new Map(visible.map(p => [p.id, p.version]));
  // The host can verify a signed predecessor even when it cannot be loaded.
  // Show those candidates explicitly and revalidate them in the batch preview.
  const updates = candidates.filter(u => versions.get(u.plugin_id) === u.current_version
    || (filter === 'all' && !versions.has(u.plugin_id)));
  const actionableUpdates = updates.filter(u => !u.requires_client_upgrade);
  const unloaded = actionableUpdates.filter(u => !versions.has(u.plugin_id));
  const updatesById = new Map(updates.map((u) => [u.plugin_id, u]));
  const updatesBusy = !!batchState || checkingUpdates || refreshing || busyId !== null;
  const desktopUpdater = typeof window !== 'undefined' ? window.agistackDesktop?.updater : undefined;

  const reviewUpdate = (id: string) => {
    const pending = updatesById.get(id);
    if (pending?.requires_client_upgrade) return;
    setBusyId(id);
    void onUpdate(id, pending?.latest_version).finally(() => setBusyId(null));
  };

  const filters: { id: KindFilter; label: string }[] = [
    { id: 'all', label: t('plugin.installedTab.all') },
    { id: 'native_module', label: t('plugin.installedTab.native') },
    { id: 'wasm_js', label: 'WASM / JS' },
    { id: 'wasm_module', label: t('plugin.compiledWasm') },
    { id: 'mcp', label: 'MCP' },
    { id: 'declarative', label: t('plugin.marketDeclarative') },
  ];
  const filterButtons = filters.map(({ id, label }) => ({
    id,
    label,
    count: id === 'all' ? plugins.length : plugins.filter((p) => p.kind === id).length,
  }));

  const runConfirmed = () => {
    if (!pendingAction) return;
    const action = pendingAction;
    setPendingAction(null);
    setBusyId(action.pluginId);
    void action.run().finally(() => setBusyId(null));
  };

  return (
    <div style={{ display: 'flex', flexDirection: 'column', gap: 14 }}>
      <div style={{ display: 'flex', justifyContent: 'space-between', gap: 8, flexWrap: 'wrap', alignItems: 'center' }}>
        <div style={{ display: 'flex', gap: 6, flexWrap: 'wrap', alignItems: 'center' }}>
          {filterButtons.filter(b => b.id === 'all' || b.count > 0).map((btn) => (
            <button
              key={btn.id}
              type="button"
              className={`btn sm ${filter === btn.id ? 'primary' : 'ghost'}`}
              disabled={!!batchState}
              onClick={() => setFilter(btn.id)}
            >
              {t('plugin.installedTab.filter', { kind: btn.label, count: btn.count })}
            </button>
          ))}
        </div>
        {access.can_manage_plugins && (onCheckUpdates || (onUpdateAll && actionableUpdates.length > 0)) && (
          <div style={{ display: 'flex', gap: 6, alignItems: 'center' }}>
            {onCheckUpdates && (
              <button
                type="button"
                className="btn sm"
                disabled={updatesBusy}
                onClick={() => void onCheckUpdates()}
              >
                <RefreshCw size={12} />
                {checkingUpdates ? t('plugin.installedTab.checking') : t('plugin.installedTab.checkUpdates')}
              </button>
            )}
            {onUpdateAll && actionableUpdates.length > 0 && (
              <button
                type="button"
                className="btn primary sm"
                data-testid="plugin-update-all"
                disabled={updatesBusy}
                onClick={() => void onUpdateAll(actionableUpdates)}
              >
                {t('plugin.installedTab.updateAll', { count: actionableUpdates.length })}
              </button>
            )}
          </div>
        )}
      </div>

      <div style={{ display: 'flex', flexDirection: 'column', gap: 10 }} inert={!!batchState}>
        {access.can_manage_plugins && onUpdateAll && unloaded.map(update => (
          <div className="card installed-plugin" key={update.plugin_id}
            data-testid={'unloaded-update-' + update.plugin_id}>
            <div className="plugin-summary">
              <div className="plugin-name">
                <strong>{update.name}</strong><span>{update.plugin_id}</span>
              </div>
              <button type="button" className="btn primary sm" disabled={updatesBusy}
                onClick={() => void onUpdateAll([update])}>
                <RefreshCw size={12} />
                {t('plugin.installedTab.updateVersion', {
                  current: update.current_version, latest: update.latest_version,
                })}
              </button>
              <span className="pill warn">{t('plugin.installedTab.unloaded')}</span>
            </div>
          </div>
        ))}
        {visible.map((plugin) => {
          const open = plugin.id === expanded;
          const permissions = new Set([
            ...plugin.permissions_required, ...(plugin.permissions_optional ?? []), ...plugin.permissions_granted,
          ]);
          const release = plugin.release;
          const section = sections.find(s => s.plugin_id === plugin.id);
          const preconfigure = !plugin.enabled && access.can_manage_plugins && plugin.config_schema &&
            plugin.config_revision !== 0;
          const canConfigure = !!onConfigure && (section || preconfigure);
          const pendingUpdate = updatesById.get(plugin.id);
          return (
            <div key={plugin.id} className="card installed-plugin" data-testid={`installed-plugin-${plugin.id}`}>
              <div className="plugin-summary">
                <button type="button" className="plugin-name" aria-expanded={open}
                  data-testid={'details-' + plugin.id} onClick={() => {
                    setExpanded(open ? null : plugin.id);
                    setEditingPermsId(null);
                  }}>
                  <strong>{plugin.name}</strong>
                  <span>{plugin.description}</span>
                </button>
                {pendingUpdate && access.can_manage_plugins && (pendingUpdate.requires_client_upgrade ? (
                  <div style={{ display: 'inline-flex', alignItems: 'center', gap: 6, flexWrap: 'wrap' }}>
                    <button
                      type="button"
                      className="btn sm"
                      data-testid={`update-upgrade-required-${plugin.id}`}
                      disabled
                    >
                      {pendingUpdate.min_client_version ?? pendingUpdate.min_host_version
                        ? t('plugin.installedTab.updateRequiresUpgrade', {
                            version: pendingUpdate.upgrade_version ?? pendingUpdate.latest_version,
                            minVersion: pendingUpdate.min_client_version ?? pendingUpdate.min_host_version ?? '',
                          })
                        : t('plugin.installedTab.updateRequiresUpgradeGeneric', {
                            version: pendingUpdate.upgrade_version ?? pendingUpdate.latest_version,
                          })}
                    </button>
                    {desktopUpdater ? (
                      <button
                        type="button"
                        className="btn ghost sm"
                        data-testid={`installed-client-upgrade-${plugin.id}`}
                        onClick={() => void desktopUpdater.checkForUpdates()}
                      >
                        {t('plugin.marketUpgradeClientCta')}
                      </button>
                    ) : (
                      <span
                        style={{ fontSize: 11, color: 'var(--text-muted)' }}
                        data-testid={`installed-upgrade-guidance-${plugin.id}`}
                      >
                        {pendingUpdate.min_client_version ?? pendingUpdate.min_host_version
                          ? t('plugin.webUpgradeGuidance', {
                              minVersion: pendingUpdate.min_client_version ?? pendingUpdate.min_host_version ?? '',
                            })
                          : t('plugin.webUpgradeGuidanceGeneric')}
                      </span>
                    )}
                  </div>
                ) : (
                  <button
                    type="button"
                    className="btn primary sm"
                    data-testid={`update-available-${plugin.id}`}
                    disabled={updatesBusy}
                    onClick={() => reviewUpdate(plugin.id)}
                  >
                    <RefreshCw size={12} />
                    {t('plugin.installedTab.updateVersion', {
                      current: pendingUpdate.current_version, latest: pendingUpdate.latest_version,
                    })}
                  </button>
                ))}
                <span className={'pill ' + (!plugin.enabled ? '' : plugin.state === 'active' ? 'ok' : 'err')}>
                  {plugin.enabled ? stateLabel(t, plugin.state) : t('common.disabled')}
                </span>
                {access.can_manage_plugins && <button
                  type="button"
                  className="btn sm"
                  data-testid={`toggle-plugin-${plugin.id}`}
                  disabled={refreshing || busyId != null || patchRevision == null}
                  onClick={() => {
                    if (!plugin.enabled) {
                      setBusyId(plugin.id);
                      void onToggle(plugin.id, true, false).finally(() => setBusyId(null));
                      return;
                    }
                    setPendingAction({
                      pluginId: plugin.id,
                      title: t('plugin.confirm.disableTitle', { name: plugin.name }),
                      description: t('plugin.confirm.disableDesc', { id: plugin.id }),
                      confirmLabel: t('plugin.disable'),
                      run: () => onToggle(plugin.id, false, false),
                    });
                  }}
                >
                  <Power size={12} />
                  {plugin.enabled ? t('plugin.disable') : t('plugin.enable')}
                </button>}
              </div>
              {open && <div className="plugin-details">
                <div className="plugin-summary">
                  <strong>{t('settings.overview')}</strong>
                  <span className="mono">v{plugin.version}</span>
                  {canConfigure && <button type="button" className="btn sm"
                    data-testid={'edit-config-' + plugin.id} onClick={() => onConfigure(plugin)}>
                    <Sliders size={12} />
                    {section && categoryOf(section) !== 'plugin' ? t('settings.title') : t('settings.configure')}
                  </button>}
                </div>
                {release && <div className="plugin-summary">
                  <strong>{t('plugin.activeRelease')}</strong>
                  <span style={{ fontSize: 12, color: 'var(--text-muted)' }}>
                    {t('plugin.artifactDigest')}{' '}
                    <code title={release.artifact}>
                      {release.artifact.length > 12 ? `${release.artifact.slice(0, 12)}…` : release.artifact}
                    </code>
                  </span>
                  {access.can_manage_plugins && access.can_inspect_plugins && onRollback && release.previous_artifact && (
                    <PluginRollback
                      pluginId={plugin.id} version={plugin.version} release={release}
                      canManageGrants={!!access.can_manage_grants} disabled={!!updatesBusy}
                      patchRevision={patchRevision}
                      onRollback={(id, ...args) => {
                        setBusyId(id);
                        return onRollback(id, ...args).finally(() => setBusyId(null));
                      }}
                    />
                  )}
                  {release.unavailable_optional.length > 0 && <small>
                    {t('plugin.optionalMissing', { names: release.unavailable_optional.join(', ') })}
                  </small>}
                </div>}
                {!!preconfigure && <small>{t('settings.inactive')}</small>}
                {!plugin.enabled && plugin.has_settings_view && !preconfigure && <small>{t('plugin.needsActive')}</small>}
                {plugin.last_error && <div role="alert" className="host-issue">{t('notice.pluginIssue')}</div>}
                <div className="plugin-summary">
                  <strong>{t('settings.privileges')}</strong>
                  <span>{plugin.permissions_granted.length}/{permissions.size}</span>
                  {plugin.dependencies.map(dep => <span key={dep} className="pill mono">← {dep}</span>)}
                  {plugin.dependents.map(dep => <span key={dep} className="pill mono">→ {dep}</span>)}
                {access.can_manage_plugins && plugin.enabled && plugin.dependents.length > 0 && (
                  <button
                    type="button"
                    className="btn ghost sm"
                    data-testid={`cascade-disable-${plugin.id}`}
                    disabled={refreshing || busyId != null || patchRevision == null}
                    title={t('plugin.installedTab.cascadeHint', { count: plugin.dependents.length })}
                    onClick={() => {
                      setPendingAction({
                        pluginId: plugin.id,
                        title: t('plugin.confirm.cascadeTitle', { name: plugin.name }),
                        description: t('plugin.confirm.cascadeDesc', {
                          id: plugin.id,
                          count: plugin.dependents.length,
                          deps: plugin.dependents.join(', '),
                        }),
                        confirmLabel: t('plugin.installedTab.cascadeDisable', { count: plugin.dependents.length }),
                        run: () => onToggle(plugin.id, false, true),
                      });
                    }}
                  >
                    <Power size={12} />
                    {t('plugin.installedTab.cascadeDisable', { count: plugin.dependents.length })}
                  </button>
                )}

                {access.can_manage_grants && <button
                  type="button"
                  className="btn ghost sm"
                  disabled={refreshing || patchRevision == null}
                  data-testid={`edit-perms-${plugin.id}`}
                  onClick={() =>
                    editingPermsId === plugin.id
                      ? setEditingPermsId(null)
                      : setEditingPermsId(plugin.id)
                  }
                >
                  <ShieldCheck size={12} />
                  {t('settings.permissions')}
                </button>}
                </div>
                <small className="mono">{plugin.permissions_granted.join(' · ')}</small>

                {access.can_manage_grants && editingPermsId === plugin.id && patchRevision != null &&
                  <PluginGrantsEditor plugin={plugin} revision={patchRevision}
                    onSave={onUpdatePermissions} close={() => setEditingPermsId(current => current === plugin.id ? null : current)} />}
                <details>
                  <summary>{t('settings.advanced')}</summary>
                  <div className="plugin-technical mono">
                    <div>{plugin.id} · {sourceLabel(t, plugin.source)} · {pluginKindLabel(t, plugin.kind)}</div>
                    {[...plugin.provides, ...plugin.tools, ...plugin.ui_slots.map(slot => slot.slot)]
                      .map((v, i) => <span key={i} className="pill">{v}</span>)}
                    {plugin.routes.map(r => <div key={r.method + r.path}>{r.method} {r.path}</div>)}
                    {plugin.ui_commands.map(cmd => cmd.event_topic && <div key={cmd.id}>{cmd.event_topic}</div>)}
                  </div>
                  <div className="plugin-summary">
                {access.can_manage_plugins && plugin.source !== 'packaged' && (
                  <button
                    type="button"
                    className="btn ghost sm"
                    data-testid={`advanced-update-${plugin.id}`}
                    disabled={updatesBusy || Boolean(pendingUpdate?.requires_client_upgrade)}
                    onClick={() => reviewUpdate(plugin.id)}
                  >
                    <RefreshCw size={12} />
                    {pendingUpdate?.requires_client_upgrade
                      ? (pendingUpdate.min_client_version ?? pendingUpdate.min_host_version
                          ? t('plugin.installedTab.updateRequiresUpgrade', {
                              version: pendingUpdate.upgrade_version ?? pendingUpdate.latest_version,
                              minVersion: pendingUpdate.min_client_version ?? pendingUpdate.min_host_version ?? '',
                            })
                          : t('plugin.installedTab.updateRequiresUpgradeGeneric', {
                              version: pendingUpdate.upgrade_version ?? pendingUpdate.latest_version,
                            }))
                      : t('plugin.installedTab.update')}
                  </button>
                )}

                {access.can_manage_plugins && plugin.can_uninstall && (
                  <button
                    type="button"
                    className="btn ghost sm"
                    disabled={busyId != null}
                    onClick={() => {
                      setPendingAction({
                        pluginId: plugin.id,
                        title: t('plugin.confirm.uninstallTitle', { name: plugin.name }),
                        description: t('plugin.confirm.uninstallDesc', { id: plugin.id }),
                        confirmLabel: t('plugin.installedTab.uninstall'),
                        run: () => onUninstall(plugin.id),
                      });
                    }}
                  >
                    <Trash2 size={12} />
                    {t('plugin.installedTab.uninstall')}
                  </button>
                )}
              </div>

                </details>
              </div>}
            </div>
          );
        })}
      </div>
      <ConfirmDialog
        open={pendingAction !== null}
        tone="danger"
        title={pendingAction?.title ?? ''}
        description={pendingAction?.description}
        confirmLabel={pendingAction?.confirmLabel ?? t('common.confirm')}
        cancelLabel={t('common.cancel')}
        busy={busyId !== null}
        onCancel={() => setPendingAction(null)}
        onConfirm={runConfirmed}
      />
    </div>
  );
}
