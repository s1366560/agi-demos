import React, { useCallback, useEffect, useRef, useState } from 'react';
import { Boxes, RefreshCw } from 'lucide-react';

import { PluginInstalledTab, type PluginEditorOptions } from '@/components/PluginInstalledTab';
import { PluginMarketTab } from '@/components/PluginMarketTab';
import {
  PluginCustomInstallTab,
  PluginDiagnosticsTab,
  PluginTasksTab,
} from '@/components/PluginOpsTabs';
import { syncPluginUiSlots } from '@/host/syncPluginUiSlots';
import { useI18n } from '@/i18n/localeRuntime';
import { HttpError } from '@/services/httpBase';
import { hostApiClient } from '@/services/hostApiClient';
import { SlotHost, useSlotRegistry } from '@/slots/SlotRegistry';

import type { CompatibilityExemptionDto } from '@/generated/CompatibilityExemptionDto';
import type { MarketIndexConfigDto } from '@/generated/MarketIndexConfigDto';
import type { MarketSearchResponseDto } from '@/generated/MarketSearchResponseDto';
import type { PluginDiagnosticsDto } from '@/generated/PluginDiagnosticsDto';
import type { PluginInspectDto } from '@/generated/PluginInspectDto';
import type { PluginInstallRequestDto } from '@/generated/PluginInstallRequestDto';
import type { PluginLogEntryDto } from '@/generated/PluginLogEntryDto';

type PluginSubTab = 'market' | 'installed' | 'custom' | 'tasks' | 'diagnostics';

export function PluginsPanel({
  onOpenPlugins,
  onAssemblyChanged,
  access, onConfigure, sections,
}: PluginEditorOptions & {
  onOpenPlugins?: (targetView?: string) => void;
  onAssemblyChanged?: () => Promise<void>;
}): React.JSX.Element {
  const { t } = useI18n();
  const registry = useSlotRegistry();
  const [subTab, setSubTab] = useState<PluginSubTab>('installed');
  const manage = !!access.can_manage_plugins;
  const selectedTab = manage ? subTab : 'installed';
  const [overview, setOverview] = useState<Awaited<ReturnType<typeof hostApiClient.getPluginsOverview>> | null>(null);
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

  const overviewRequest = useRef(0);
  const marketRequest = useRef(0);
  const activeTab = useRef(selectedTab);
  activeTab.current = selectedTab;

  const loadMarket = useCallback(async () => {
    const request = ++marketRequest.current;
    try {
      const result = await hostApiClient.searchPluginMarket({
        q: query.trim() || undefined,
        category: category === 'all' ? undefined : category,
        sort,
      });
      if (request === marketRequest.current) setMarket(result);
    } catch (err) {
      if (request === marketRequest.current) setError(String(err));
    }
  }, [category, query, sort]);

  const loadAll = useCallback(async () => {
    const request = ++overviewRequest.current;
    const tab = activeTab.current;
    setLoading(true);
    try {
      setError(null);
      const ov = await hostApiClient.getPluginsOverview();
      if (request !== overviewRequest.current) return;
      setOverview(ov);
      // The full Host assembly owns slots when this panel is embedded in the shell.
      if (!onAssemblyChanged) syncPluginUiSlots(registry, ov.active_ui_slots, onOpenPlugins);
      if (tab === 'custom' || tab === 'market' || tab === 'diagnostics') {
        const next = await hostApiClient.getPluginDiagnostics().catch(() => null);
        if (request !== overviewRequest.current) return;
        setDiagnostics(next);
      }
      if (tab === 'diagnostics') {
        const [idxs, ex, lg] = await Promise.all([
          hostApiClient.listMarketIndexes(), hostApiClient.listPluginExemptions(),
          hostApiClient.listPluginLogs({ limit: 80 }),
        ]);
        if (request !== overviewRequest.current) return;
        setIndexes(idxs);
        setExemptions(ex);
        setLogs(lg);
      }
    } catch (err) {
      if (request === overviewRequest.current) setError(String(err));
    } finally {
      if (request === overviewRequest.current) setLoading(false);
    }
  }, [onAssemblyChanged, onOpenPlugins, registry]);

  // The settings dialog can save a different instance (including an inactive
  // one) while this panel remains mounted. Refresh the overview with each new
  // assembly so lifecycle actions use its current profile version.
  useEffect(() => {
    void loadAll();
    return () => { overviewRequest.current++; };
  }, [loadAll, selectedTab, sections]);

  useEffect(() => {
    if (selectedTab === 'market') void loadMarket();
    return () => { marketRequest.current++; };
  }, [loadMarket, selectedTab]);

  const hasRunningTask = (overview?.tasks ?? []).some(
    (t) => t.status === 'pending' || t.status === 'running',
  );
  useEffect(() => {
    if (!hasRunningTask || loading) return;
    const timer = setTimeout(() => {
      void loadAll();
      void onAssemblyChanged?.();
    }, 600);
    return () => clearTimeout(timer);
  }, [hasRunningTask, loading, loadAll, onAssemblyChanged]);

  const handleInstall = async (request: PluginInstallRequestDto): Promise<void> => {
    try {
      setError(null);
      const task = await hostApiClient.installPlugin(request);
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
      setNotice(null);
      if (overview?.patchRevision == null) return;
      const res = await hostApiClient.togglePlugin(pluginId, {
        enabled, cascade, expected_patch_revision: overview.patchRevision,
      });
      setNotice(
        `Plugin '${res.plugin_id}' ${res.enabled ? 'enabled' : 'disabled'} live (${res.affected_plugins.length} affected, ${res.needs_restart ? 'restart required' : 'zero restart'}).`,
      );
      await loadAll();
      await onAssemblyChanged?.();
    } catch (err) {
      if (err instanceof HttpError && err.status === 409) {
        await Promise.allSettled([loadAll(), onAssemblyChanged?.()]);
        setError(t('plugin.toggleConflict'));
        return;
      }
      setError(String(err));
    }
  };

  const handleUpdatePermissions = async (pluginId: string, permissions: string[], revision: number) => {
    setError(null);
    await hostApiClient.updatePluginPermissions(pluginId, {
      granted_permissions: permissions, expected_patch_revision: revision,
    });
    setNotice(t('common.saved'));
    await Promise.allSettled([loadAll(), onAssemblyChanged?.()]);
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
          {t('settings.cat.plugins')}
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
            ['installed', `${t('plugin.installed')} (${overview?.plugins.length ?? 0})`],
            ['market', t('plugin.market')],
            ['custom', t('plugin.install')],
            [
              'tasks',
              activeTasksCount > 0
                ? `Tasks (${activeTasksCount} running)`
                : `Tasks (${overview?.tasks.length ?? 0})`,
            ],
            ['diagnostics', 'Indexes, Logs & Diagnostics'],
          ] as const
        ).filter(([id]) => manage || id === 'installed').map(([id, label]) => (
          <button
            key={id}
            type="button"
            role="tab"
            aria-selected={selectedTab === id}
            className={`btn sm ${selectedTab === id ? 'primary' : 'ghost'}`}
            onClick={() => setSubTab(id)}
          >
            {label}
          </button>
        ))}
      </div>

      {selectedTab === 'market' && (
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
          profile={diagnostics?.profile}
          onInstall={handleInstall}
          onUpdate={handleUpdate}
          onInspect={handleInspect}
        />
      )}

      {selectedTab === 'installed' && (
        <PluginInstalledTab
          plugins={overview?.plugins ?? []}
          refreshing={loading}
          patchRevision={overview?.patchRevision}
          access={access}
          sections={sections}
          onConfigure={onConfigure}
          onToggle={handleToggle}
          onUpdatePermissions={handleUpdatePermissions}
          onUpdate={handleUpdate}
          onUninstall={handleUninstall}
        />
      )}

      {selectedTab === 'custom' && (
        <PluginCustomInstallTab
          onInspect={handleInspect}
          profile={diagnostics?.profile}
          onInstall={handleInstall}
        />
      )}

      {selectedTab === 'tasks' && (
        <PluginTasksTab
          tasks={overview?.tasks ?? []}
          pendingRestarts={overview?.pending_restarts ?? []}
          onCancelTask={async (taskId) => {
            await hostApiClient.cancelPluginTask(taskId);
            await loadAll();
          }}
        />
      )}

      {selectedTab === 'diagnostics' && (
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
