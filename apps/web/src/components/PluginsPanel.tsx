import React, { useCallback, useEffect, useState } from 'react';
import { Boxes, RefreshCw } from 'lucide-react';

import { PluginInstalledTab } from '@/components/PluginInstalledTab';
import { PluginMarketTab } from '@/components/PluginMarketTab';
import {
  PluginCustomInstallTab,
  PluginDiagnosticsTab,
  PluginTasksTab,
} from '@/components/PluginOpsTabs';
import { syncPluginUiSlots } from '@/host/syncPluginUiSlots';
import { useI18n } from '@/i18n/localeRuntime';
import { hostApiClient } from '@/services/hostApiClient';
import { SlotHost, useSlotRegistry } from '@/slots/SlotRegistry';

import type { CompatibilityExemptionDto } from '@/generated/CompatibilityExemptionDto';
import type { MarketIndexConfigDto } from '@/generated/MarketIndexConfigDto';
import type { MarketSearchResponseDto } from '@/generated/MarketSearchResponseDto';
import type { PluginDiagnosticsDto } from '@/generated/PluginDiagnosticsDto';
import type { PluginInspectDto } from '@/generated/PluginInspectDto';
import type { PluginLogEntryDto } from '@/generated/PluginLogEntryDto';
import type { PluginOverviewDto } from '@/generated/PluginOverviewDto';

type PluginSubTab = 'market' | 'installed' | 'custom' | 'tasks' | 'diagnostics';

export function PluginsPanel({
  onOpenPlugins,
  onAssemblyChanged,
}: {
  onOpenPlugins?: (targetView?: string) => void;
  onAssemblyChanged?: () => Promise<void>;
}): React.JSX.Element {
  const { t } = useI18n();
  const registry = useSlotRegistry();
  const [subTab, setSubTab] = useState<PluginSubTab>('market');
  const [overview, setOverview] = useState<PluginOverviewDto | null>(null);
  const [market, setMarket] = useState<MarketSearchResponseDto | null>(null);
  const [indexes, setIndexes] = useState<MarketIndexConfigDto[]>([]);
  const [exemptions, setExemptions] = useState<CompatibilityExemptionDto[]>([]);
  const [logs, setLogs] = useState<PluginLogEntryDto[]>([]);
  const [diagnostics, setDiagnostics] = useState<PluginDiagnosticsDto | null>(null);

  const [query, setQuery] = useState('');
  const [category, setCategory] = useState('all');
  const [sort, setSort] = useState('relevance');
  const [loading, setLoading] = useState(false);
  const [notice, setNotice] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  const loadMarket = useCallback(
    async (q = query, cat = category, s = sort) => {
      const res = await hostApiClient.searchPluginMarket({
        q: q.trim() || undefined,
        category: cat === 'all' ? undefined : cat,
        sort: s,
      });
      setMarket(res);
    },
    [category, query, sort],
  );

  const loadAll = useCallback(async () => {
    setLoading(true);
    try {
      setError(null);
      const [ov, mkt, idxs, ex, lg, diag] = await Promise.all([
        hostApiClient.getPluginsOverview(),
        hostApiClient.searchPluginMarket({
          q: query.trim() || undefined,
          category: category === 'all' ? undefined : category,
          sort,
        }),
        hostApiClient.listMarketIndexes().catch(() => [] as MarketIndexConfigDto[]),
        hostApiClient.listPluginExemptions().catch(() => [] as CompatibilityExemptionDto[]),
        hostApiClient.listPluginLogs({ limit: 80 }).catch(() => [] as PluginLogEntryDto[]),
        hostApiClient.getPluginDiagnostics().catch(() => null),
      ]);
      setOverview(ov);
      setMarket(mkt);
      setIndexes(idxs);
      setExemptions(ex);
      setLogs(lg);
      setDiagnostics(diag);
      // An embedded panel can finish after the host's richer assembly has loaded.
      if (!onAssemblyChanged) syncPluginUiSlots(registry, ov.active_ui_slots, onOpenPlugins);
    } catch (err) {
      setError(String(err));
    } finally {
      setLoading(false);
    }
  }, [category, onAssemblyChanged, onOpenPlugins, query, registry, sort]);

  useEffect(() => {
    void loadAll();
  }, [loadAll]);

  const hasRunningTask = (overview?.tasks ?? []).some(
    (t) => t.status === 'pending' || t.status === 'running',
  );
  useEffect(() => {
    if (!hasRunningTask) return;
    const timer = setInterval(() => {
      void loadAll();
      void onAssemblyChanged?.();
    }, 600);
    return () => clearInterval(timer);
  }, [hasRunningTask, loadAll, onAssemblyChanged]);

  const handleInstall = async (
    spec: string,
    allowIncompatible = false,
    acceptRisk = false,
    reason?: string,
  ): Promise<void> => {
    try {
      setError(null);
      const task = await hostApiClient.installPlugin({
        spec,
        allow_incompatible: allowIncompatible,
        accept_risk: allowIncompatible ? true : acceptRisk,
        risk_reason: reason ?? null,
      });
      setNotice(`Queued install task ${task.id} for ${task.plugin_id}`);
      setSubTab('tasks');
      await loadAll();
      await onAssemblyChanged?.();
    } catch (err) {
      setError(String(err));
    }
  };

  const handleToggle = async (
    pluginId: string,
    enabled: boolean,
    cascade = false,
  ): Promise<void> => {
    try {
      setError(null);
      const res = await hostApiClient.togglePlugin(pluginId, { enabled, cascade });
      setNotice(
        `Plugin '${res.plugin_id}' ${res.enabled ? 'enabled' : 'disabled'} live (${res.affected_plugins.length} affected, ${res.needs_restart ? 'restart required' : 'zero restart'}).`,
      );
      await loadAll();
      await onAssemblyChanged?.();
    } catch (err) {
      setError(String(err));
    }
  };

  const handleSaveConfig = async (
    pluginId: string, config: Record<string, unknown>, expectedRevision?: number,
  ) => {
    const res = await hostApiClient.updatePluginConfig(pluginId, { config, expected_revision: expectedRevision });
    setNotice(`${res.plugin_id} · ${t(res.applied === false ? 'settings.pending' : 'common.saved')} · ${res.revision}`);
    void loadAll();
    void onAssemblyChanged?.().catch(() => setError(t('settings.refreshFailed')));
    return res;
  };

  const handleUpdatePermissions = async (
    pluginId: string,
    grantedPermissions: string[],
  ): Promise<void> => {
    try {
      setError(null);
      const res = await hostApiClient.updatePluginPermissions(pluginId, {
        granted_permissions: grantedPermissions,
      });
      setNotice(
        `Updated capability grants for '${res.plugin_id}' (${res.granted_permissions.length} granted).`,
      );
      await loadAll();
      await onAssemblyChanged?.();
    } catch (err) {
      setError(String(err));
    }
  };

  const handleUpdate = async (pluginId: string): Promise<void> => {
    try {
      setError(null);
      const task = await hostApiClient.updatePlugin(pluginId);
      setNotice(`Queued update task ${task.id} for ${pluginId}`);
      setSubTab('tasks');
      await loadAll();
      await onAssemblyChanged?.();
    } catch (err) {
      setError(String(err));
    }
  };

  const handleUninstall = async (pluginId: string): Promise<void> => {
    try {
      setError(null);
      const task = await hostApiClient.uninstallPlugin(pluginId);
      setNotice(`Queued uninstall task ${task.id} for ${pluginId}`);
      setSubTab('tasks');
      await loadAll();
      await onAssemblyChanged?.();
    } catch (err) {
      setError(String(err));
    }
  };

  const handleInspect = async (spec: string): Promise<PluginInspectDto | null> => {
    try {
      setError(null);
      return await hostApiClient.inspectPlugin({ spec });
    } catch (err) {
      setError(String(err));
      return null;
    }
  };

  const activeTasksCount = (overview?.tasks ?? []).filter(
    (t) => t.status === 'pending' || t.status === 'running',
  ).length;

  return (
    <div style={{ display: 'flex', flexDirection: 'column', gap: 14 }} data-testid="plugins-panel">
      <div
        style={{
          display: 'flex',
          justifyContent: 'space-between',
          alignItems: 'center',
          gap: 8,
          flexWrap: 'wrap',
        }}
      >
        <span style={{ display: 'inline-flex', alignItems: 'center', gap: 8, fontWeight: 600 }}>
          <Boxes size={16} />
          Plugin Hub &amp; Zero-Privilege Runtime
        </span>
        <div style={{ display: 'flex', gap: 8, alignItems: 'center' }}>
          <SlotHost name="plugins.header" props={{}} />
          <button
            type="button"
            className="btn sm"
            disabled={loading}
            onClick={() => void loadAll()}
          >
            <RefreshCw size={12} />
            {loading ? 'Refreshing...' : 'Refresh'}
          </button>
        </div>
      </div>

      {notice && <div className="pill ok">{notice}</div>}
      {error && <div className="pill err">{error}</div>}

      <div style={{ display: 'flex', gap: 6, flexWrap: 'wrap' }} role="tablist">
        {(
          [
            ['market', `Market (${market?.total ?? 0})`],
            ['installed', `Installed (${overview?.plugins.length ?? 0})`],
            ['custom', 'Custom Install'],
            [
              'tasks',
              activeTasksCount > 0
                ? `Tasks (${activeTasksCount} running)`
                : `Tasks (${overview?.tasks.length ?? 0})`,
            ],
            ['diagnostics', 'Indexes, Logs & Diagnostics'],
          ] as const
        ).map(([id, label]) => (
          <button
            key={id}
            type="button"
            role="tab"
            aria-selected={subTab === id}
            className={`btn sm ${subTab === id ? 'primary' : 'ghost'}`}
            onClick={() => setSubTab(id)}
          >
            {label}
          </button>
        ))}
      </div>

      {subTab === 'market' && (
        <PluginMarketTab
          market={market}
          loading={loading}
          query={query}
          category={category}
          sort={sort}
          onQueryChange={setQuery}
          onCategoryChange={setCategory}
          onSortChange={setSort}
          onSearch={() => void loadMarket()}
          onInstall={(spec, allowIncompat) =>
            handleInstall(spec, allowIncompat, Boolean(allowIncompat))
          }
          onUpdate={handleUpdate}
          onInspect={handleInspect}
        />
      )}

      {subTab === 'installed' && (
        <PluginInstalledTab
          plugins={overview?.plugins ?? []}
          dependencyEdges={overview?.dependency_edges ?? []}
          onToggle={handleToggle}
          onSaveConfig={handleSaveConfig}
          onUpdatePermissions={handleUpdatePermissions}
          onUpdate={handleUpdate}
          onUninstall={handleUninstall}
        />
      )}

      {subTab === 'custom' && (
        <PluginCustomInstallTab
          onInspect={handleInspect}
          onInstall={(spec, allowIncompat, acceptRisk, reason) =>
            handleInstall(spec, allowIncompat, acceptRisk, reason)
          }
        />
      )}

      {subTab === 'tasks' && (
        <PluginTasksTab
          tasks={overview?.tasks ?? []}
          pendingRestarts={overview?.pending_restarts ?? []}
          onCancelTask={async (taskId) => {
            await hostApiClient.cancelPluginTask(taskId);
            await loadAll();
          }}
        />
      )}

      {subTab === 'diagnostics' && (
        <PluginDiagnosticsTab
          indexes={indexes}
          exemptions={exemptions}
          logs={logs}
          diagnostics={diagnostics}
          onSaveIndexes={async (next) => {
            const saved = await hostApiClient.replaceMarketIndexes(next);
            setIndexes(saved);
            await loadMarket();
          }}
          onRevokeExemption={async (pluginId) => {
            await hostApiClient.revokePluginExemption(pluginId);
            await loadAll();
          }}
          onClearLogs={async () => {
            await hostApiClient.clearPluginLogs();
            setLogs([]);
          }}
        />
      )}
    </div>
  );
}
