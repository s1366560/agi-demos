import React, { useState } from 'react';
import { Power, RefreshCw, ShieldCheck, Sliders, Trash2 } from 'lucide-react';

import { PluginGrantsEditor } from './PluginGrantsEditor';
import { useI18n } from '@/i18n/localeRuntime';
import { categoryOf, type Access } from '@/host/settings/catalog';
import type { UiAssemblySettingsSectionDto as Section } from '@/generated/UiAssemblySettingsSectionDto';
import type { PluginRuntimeKind } from '@/generated/PluginRuntimeKind';
import type { InstalledPluginDto } from '@/generated/InstalledPluginDto';

export interface PluginEditorOptions {
  access: Access;
  sections?: Section[];
  onConfigure?: (plugin: InstalledPluginDto) => void;
}

export interface PluginInstalledTabProps extends PluginEditorOptions {
  plugins: InstalledPluginDto[];
  patchRevision?: number;
  refreshing?: boolean;
  onToggle: (pluginId: string, enabled: boolean, cascade?: boolean) => Promise<void>;
  onUpdatePermissions: (pluginId: string, grantedPermissions: string[], revision: number) => Promise<void>;
  onUpdate: (pluginId: string) => Promise<void>;
  onUninstall: (pluginId: string) => Promise<void>;
}

type KindFilter = 'all' | PluginRuntimeKind;

export function PluginInstalledTab({
  plugins, patchRevision, refreshing,
  access, sections = [], onConfigure,
  onToggle,
  onUpdatePermissions,
  onUpdate,
  onUninstall,
}: PluginInstalledTabProps): React.JSX.Element {
  const [filter, setFilter] = useState<KindFilter>('all');
  const { t } = useI18n();
  const [expanded, setExpanded] = useState<string | null>(null);

  const [editingPermsId, setEditingPermsId] = useState<string | null>(null);
  const [busyId, setBusyId] = useState<string | null>(null);

  const visible = plugins.filter((p) => {
    if (filter === 'all') return true;
    return p.kind === filter;
  });

  const filterButtons: { id: KindFilter; label: string }[] = [
    { id: 'all', label: `All (${plugins.length})` },
    {
      id: 'native_module',
      label: `Native Modules (${plugins.filter((p) => p.kind === 'native_module').length})`,
    },
    {
      id: 'wasm_js',
      label: `WASM / JS (${plugins.filter((p) => p.kind === 'wasm_js').length})`,
    },
    {
      id: 'wasm_module',
      label: `Compiled WASM (${plugins.filter((p) => p.kind === 'wasm_module').length})`,
    },
    {
      id: 'mcp',
      label: `MCP (${plugins.filter((p) => p.kind === 'mcp').length})`,
    },
    {
      id: 'declarative',
      label: `Declarative (${plugins.filter((p) => p.kind === 'declarative').length})`,
    },
  ];

  return (
    <div style={{ display: 'flex', flexDirection: 'column', gap: 14 }}>
      <div style={{ display: 'flex', gap: 6, flexWrap: 'wrap', alignItems: 'center' }}>
        {filterButtons.filter(b => b.id === 'all' || plugins.some(p => p.kind === b.id)).map((btn) => (
          <button
            key={btn.id}
            type="button"
            className={`btn sm ${filter === btn.id ? 'primary' : 'ghost'}`}
            onClick={() => setFilter(btn.id)}
          >
            {btn.label}
          </button>
        ))}
      </div>

      <div style={{ display: 'flex', flexDirection: 'column', gap: 10 }}>
        {visible.map((plugin) => {
          const open = plugin.id === expanded;
          const section = sections.find(s => s.plugin_id === plugin.id);
          const preconfigure = !plugin.enabled && access.can_manage_plugins && plugin.config_schema &&
            plugin.config_revision !== 0;
          const canConfigure = !!onConfigure && (section || preconfigure);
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
                <span className={'pill ' + (!plugin.enabled ? '' : plugin.state === 'active' ? 'ok' : 'err')}>
                  {plugin.enabled ? plugin.state : t('common.disabled')}
                </span>
                {access.can_manage_plugins && <button
                  type="button"
                  className="btn sm"
                  data-testid={`toggle-plugin-${plugin.id}`}
                  disabled={refreshing || busyId != null || patchRevision == null}
                  onClick={() => {
                    setBusyId(plugin.id);
                    void onToggle(plugin.id, !plugin.enabled, false).finally(() => setBusyId(null));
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
                {!!preconfigure && <small>{t('settings.inactive')}</small>}
                {!plugin.enabled && plugin.has_settings_view && !preconfigure && <small>{t('plugin.needsActive')}</small>}
                {plugin.last_error && <div role="alert">{plugin.last_error}</div>}
                <div className="plugin-summary">
                  <strong>{t('settings.privileges')}</strong>
                  <span>{plugin.permissions_granted.length}/{plugin.permissions_required.length}</span>
                  {plugin.dependencies.map(dep => <span key={dep} className="pill mono">← {dep}</span>)}
                  {plugin.dependents.map(dep => <span key={dep} className="pill mono">→ {dep}</span>)}
                {access.can_manage_plugins && plugin.enabled && plugin.dependents.length > 0 && (
                  <button
                    type="button"
                    className="btn ghost sm"
                    data-testid={`cascade-disable-${plugin.id}`}
                    disabled={refreshing || busyId != null || patchRevision == null}
                    title={`Disable this plugin and ${plugin.dependents.length} dependent(s)`}
                    onClick={() => {
                      setBusyId(plugin.id);
                      void onToggle(plugin.id, false, true).finally(() => setBusyId(null));
                    }}
                  >
                    <Power size={12} />
                    Cascade Disable ({plugin.dependents.length})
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
                    <div>{plugin.id} · {plugin.source} · {plugin.kind}</div>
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
                    disabled={busyId != null}
                    onClick={() => {
                      setBusyId(plugin.id);
                      void onUpdate(plugin.id).finally(() => setBusyId(null));
                    }}
                  >
                    <RefreshCw size={12} />
                    Update
                  </button>
                )}

                {access.can_manage_plugins && plugin.can_uninstall && (
                  <button
                    type="button"
                    className="btn ghost sm"
                    disabled={busyId != null}
                    onClick={() => {
                      setBusyId(plugin.id);
                      void onUninstall(plugin.id).finally(() => setBusyId(null));
                    }}
                  >
                    <Trash2 size={12} />
                    Uninstall
                  </button>
                )}
              </div>

                </details>
              </div>}
            </div>
          );
        })}
      </div>
    </div>
  );
}
