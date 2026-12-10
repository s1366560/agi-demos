import React, { useState } from 'react';
import { Power, RefreshCw, Save, ShieldCheck, Sliders, Trash2 } from 'lucide-react';

import { SchemaSettingsRenderer } from '@/host/SchemaSettingsRenderer';

import type { InstalledPluginDto } from '@/generated/InstalledPluginDto';

export interface PluginInstalledTabProps {
  plugins: InstalledPluginDto[];
  dependencyEdges: [string, string][];
  onToggle: (pluginId: string, enabled: boolean, cascade?: boolean) => Promise<void>;
  onSaveConfig: (pluginId: string, config: Record<string, unknown>) => Promise<void>;
  onUpdatePermissions: (pluginId: string, grantedPermissions: string[]) => Promise<void>;
  onUpdate: (pluginId: string) => Promise<void>;
  onUninstall: (pluginId: string) => Promise<void>;
}

type KindFilter = 'all' | 'native_module' | 'wasm_js' | 'mcp' | 'declarative';

export function PluginInstalledTab({
  plugins,
  dependencyEdges,
  onToggle,
  onSaveConfig,
  onUpdatePermissions,
  onUpdate,
  onUninstall,
}: PluginInstalledTabProps): React.JSX.Element {
  const [filter, setFilter] = useState<KindFilter>('all');
  const [editingConfigId, setEditingConfigId] = useState<string | null>(null);
  const [draftConfigJson, setDraftConfigJson] = useState<string>('{}');
  const [configError, setConfigError] = useState<string | null>(null);

  const [editingPermsId, setEditingPermsId] = useState<string | null>(null);
  const [draftPerms, setDraftPerms] = useState<string[]>([]);
  const [customPerm, setCustomPerm] = useState<string>('');
  const [busyId, setBusyId] = useState<string | null>(null);

  const visible = plugins.filter((p) => {
    if (filter === 'all') return true;
    return p.kind === filter;
  });

  const openConfigEditor = (plugin: InstalledPluginDto): void => {
    setEditingPermsId(null);
    setEditingConfigId(plugin.id);
    setDraftConfigJson(JSON.stringify(plugin.config ?? {}, null, 2));
    setConfigError(null);
  };

  const openPermissionsEditor = (plugin: InstalledPluginDto): void => {
    setEditingConfigId(null);
    setEditingPermsId(plugin.id);
    setDraftPerms([...plugin.permissions_granted]);
    setCustomPerm('');
  };

  const handleSaveJsonConfig = async (pluginId: string): Promise<void> => {
    try {
      const parsed = JSON.parse(draftConfigJson) as Record<string, unknown>;
      setConfigError(null);
      setBusyId(pluginId);
      await onSaveConfig(pluginId, parsed);
      setEditingConfigId(null);
    } catch (err) {
      setConfigError(String(err));
    } finally {
      setBusyId(null);
    }
  };

  const toggleDraftPerm = (perm: string): void => {
    setDraftPerms((prev) =>
      prev.includes(perm) ? prev.filter((item) => item !== perm) : [...prev, perm],
    );
  };

  const addCustomPerm = (): void => {
    const trimmed = customPerm.trim();
    if (!trimmed) return;
    if (!draftPerms.includes(trimmed)) {
      setDraftPerms((prev) => [...prev, trimmed]);
    }
    setCustomPerm('');
  };

  const handleSavePermissions = async (pluginId: string): Promise<void> => {
    setBusyId(pluginId);
    try {
      await onUpdatePermissions(pluginId, draftPerms);
      setEditingPermsId(null);
    } finally {
      setBusyId(null);
    }
  };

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
        {filterButtons.map((btn) => (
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
          const allKnownPerms = Array.from(
            new Set([
              ...plugin.permissions_required,
              ...plugin.permissions_granted,
              ...(editingPermsId === plugin.id ? draftPerms : []),
            ]),
          );

          return (
            <div key={plugin.id} className="card" data-testid={`installed-plugin-${plugin.id}`}>
              <div className="card-title">
                <span style={{ display: 'inline-flex', alignItems: 'center', gap: 8 }}>
                  <span>{plugin.name}</span>
                  <span className="mono" style={{ fontSize: 11, color: 'var(--text-muted)' }}>
                    {plugin.id} · v{plugin.version}
                  </span>
                </span>
                <div style={{ display: 'flex', gap: 6, alignItems: 'center' }}>
                  <span className="pill">{plugin.kind}</span>
                  <span
                    className={
                      plugin.state === 'active' && plugin.enabled
                        ? 'pill ok'
                        : plugin.state === 'failed'
                          ? 'pill err'
                          : 'pill'
                    }
                  >
                    {plugin.enabled ? plugin.state : 'disabled'}
                  </span>
                </div>
              </div>

              {plugin.description && (
                <div style={{ fontSize: 12, color: 'var(--text-muted)', marginBottom: 8 }}>
                  {plugin.description}
                </div>
              )}

              <div style={{ display: 'flex', flexWrap: 'wrap', gap: 6, marginBottom: 10 }}>
                <span className="pill">source: {plugin.source}</span>
                <span className="pill mono">
                  grants: {plugin.permissions_granted.length}/{plugin.permissions_required.length}
                </span>
                {plugin.routes.length > 0 && (
                  <span className="pill ok mono">{plugin.routes.length} routes</span>
                )}
                {plugin.ui_views.length > 0 && (
                  <span className="pill ok mono">{plugin.ui_views.length} views</span>
                )}
                {plugin.provides.map((cap) => (
                  <span key={cap} className="pill ok mono">
                    provides:{cap}
                  </span>
                ))}
                {plugin.dependencies.map((dep) => (
                  <span key={dep} className="pill mono">
                    dep:{dep}
                  </span>
                ))}
                {plugin.dependents.map((dep) => (
                  <span key={dep} className="pill mono">
                    used-by:{dep}
                  </span>
                ))}
                {plugin.tools.map((t) => (
                  <span key={t} className="pill ok mono">
                    tool:{t}
                  </span>
                ))}
                {plugin.ui_slots.map((slot) => (
                  <span key={slot.id} className="pill mono">
                    slot:{slot.slot}
                  </span>
                ))}
              </div>

              {plugin.last_error && (
                <div className="pill err" style={{ marginBottom: 8 }}>
                  {plugin.last_error}
                </div>
              )}

              <div style={{ display: 'flex', gap: 8, flexWrap: 'wrap' }}>
                <button
                  type="button"
                  className="btn sm"
                  data-testid={`toggle-plugin-${plugin.id}`}
                  disabled={busyId === plugin.id}
                  onClick={() => {
                    setBusyId(plugin.id);
                    void onToggle(plugin.id, !plugin.enabled, false).finally(() => setBusyId(null));
                  }}
                >
                  <Power size={12} />
                  {plugin.enabled ? 'Disable' : 'Enable'}
                </button>

                {plugin.enabled && plugin.dependents.length > 0 && (
                  <button
                    type="button"
                    className="btn ghost sm"
                    data-testid={`cascade-disable-${plugin.id}`}
                    disabled={busyId === plugin.id}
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

                <button
                  type="button"
                  className="btn ghost sm"
                  data-testid={`edit-perms-${plugin.id}`}
                  onClick={() =>
                    editingPermsId === plugin.id
                      ? setEditingPermsId(null)
                      : openPermissionsEditor(plugin)
                  }
                >
                  <ShieldCheck size={12} />
                  Permissions
                </button>

                <button
                  type="button"
                  className="btn ghost sm"
                  data-testid={`edit-config-${plugin.id}`}
                  onClick={() =>
                    editingConfigId === plugin.id
                      ? setEditingConfigId(null)
                      : openConfigEditor(plugin)
                  }
                >
                  <Sliders size={12} />
                  Configure
                </button>

                {plugin.source !== 'packaged' && (
                  <button
                    type="button"
                    className="btn ghost sm"
                    disabled={busyId === plugin.id}
                    onClick={() => {
                      setBusyId(plugin.id);
                      void onUpdate(plugin.id).finally(() => setBusyId(null));
                    }}
                  >
                    <RefreshCw size={12} />
                    Update
                  </button>
                )}

                {plugin.can_uninstall && (
                  <button
                    type="button"
                    className="btn ghost sm"
                    disabled={busyId === plugin.id}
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

              {editingPermsId === plugin.id && (
                <div
                  data-testid={`perms-editor-${plugin.id}`}
                  style={{
                    marginTop: 10,
                    padding: 10,
                    borderRadius: 8,
                    background: 'var(--bg-subtle)',
                    display: 'flex',
                    flexDirection: 'column',
                    gap: 8,
                  }}
                >
                  <div style={{ fontSize: 12, fontWeight: 600 }}>
                    Fail-Closed Host Capability Grants
                  </div>
                  <div style={{ display: 'flex', flexWrap: 'wrap', gap: 8 }}>
                    {allKnownPerms.length === 0 ? (
                      <span style={{ fontSize: 12, color: 'var(--text-muted)' }}>
                        No capabilities requested.
                      </span>
                    ) : (
                      allKnownPerms.map((perm) => (
                        <label
                          key={perm}
                          className="mono"
                          style={{
                            display: 'inline-flex',
                            alignItems: 'center',
                            gap: 6,
                            fontSize: 11.5,
                            padding: '4px 8px',
                            borderRadius: 6,
                            border: '1px solid var(--border-subtle)',
                          }}
                        >
                          <input
                            type="checkbox"
                            checked={draftPerms.includes(perm)}
                            onChange={() => toggleDraftPerm(perm)}
                          />
                          {perm}
                        </label>
                      ))
                    )}
                  </div>
                  <div style={{ display: 'flex', gap: 6 }}>
                    <input
                      aria-label={`Add capability grant for ${plugin.id}`}
                      className="text-input mono"
                      style={{ flex: 1, fontSize: 12 }}
                      placeholder="e.g. events.publish:custom.*"
                      value={customPerm}
                      onChange={(e) => setCustomPerm(e.target.value)}
                    />
                    <button type="button" className="btn ghost sm" onClick={addCustomPerm}>
                      Add
                    </button>
                  </div>
                  <div style={{ display: 'flex', gap: 8 }}>
                    <button
                      type="button"
                      className="btn primary sm"
                      disabled={busyId === plugin.id}
                      onClick={() => void handleSavePermissions(plugin.id)}
                    >
                      <Save size={12} />
                      Save Permissions
                    </button>
                    <button
                      type="button"
                      className="btn ghost sm"
                      onClick={() => setEditingPermsId(null)}
                    >
                      Cancel
                    </button>
                  </div>
                </div>
              )}

              {editingConfigId === plugin.id && (
                <div style={{ marginTop: 10, display: 'flex', flexDirection: 'column', gap: 6 }}>
                  {plugin.config_schema ? (
                    <SchemaSettingsRenderer
                      pluginId={plugin.id}
                      pluginName={plugin.name}
                      description={plugin.description}
                      scope={plugin.settings_scope}
                      schema={plugin.config_schema}
                      uiSchema={plugin.ui_schema}
                      secretFields={plugin.secret_fields}
                      value={plugin.config ?? {}}
                      onSave={async (pid, nextCfg) => {
                        setBusyId(pid);
                        try {
                          await onSaveConfig(pid, nextCfg);
                          setEditingConfigId(null);
                        } finally {
                          setBusyId(null);
                        }
                      }}
                    />
                  ) : (
                    <>
                      <textarea
                        aria-label={`JSON config for ${plugin.id}`}
                        className="text-input mono"
                        rows={5}
                        value={draftConfigJson}
                        onChange={(e) => setDraftConfigJson(e.target.value)}
                      />
                      {configError && <div className="pill err">{configError}</div>}
                      <div style={{ display: 'flex', gap: 8 }}>
                        <button
                          type="button"
                          className="btn primary sm"
                          disabled={busyId === plugin.id}
                          onClick={() => void handleSaveJsonConfig(plugin.id)}
                        >
                          <Save size={12} />
                          Save Config
                        </button>
                        <button
                          type="button"
                          className="btn ghost sm"
                          onClick={() => setEditingConfigId(null)}
                        >
                          Cancel
                        </button>
                      </div>
                    </>
                  )}
                </div>
              )}
            </div>
          );
        })}
      </div>

      {dependencyEdges.length > 0 && (
        <div className="card">
          <div className="card-title">
            Live Plugin Dependency Graph ({dependencyEdges.length})
          </div>
          <div style={{ display: 'flex', flexWrap: 'wrap', gap: 6 }}>
            {dependencyEdges.map(([dep, prov]) => (
              <span key={`${dep}->${prov}`} className="pill mono">
                {dep} -&gt; {prov}
              </span>
            ))}
          </div>
        </div>
      )}
    </div>
  );
}
