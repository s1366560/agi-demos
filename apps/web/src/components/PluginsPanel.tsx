import React, { useCallback, useEffect, useRef, useState } from 'react';
import { Boxes, RefreshCw } from 'lucide-react';

import { FirstBootSetup } from '@/components/FirstBootSetupOverlay';
import { PluginInstallReview } from '@/components/PluginInstallReview';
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
import type { InstallPlanDto } from '@/generated/InstallPlanDto';
import type { MarketIndexConfigDto } from '@/generated/MarketIndexConfigDto';
import type { MarketPackSummaryDto } from '@/generated/MarketPackSummaryDto';
import type { MarketSearchResponseDto } from '@/generated/MarketSearchResponseDto';
import type { PluginDiagnosticsDto } from '@/generated/PluginDiagnosticsDto';
import type { PluginInspectDto } from '@/generated/PluginInspectDto';
import type { PluginInstallRequestDto } from '@/generated/PluginInstallRequestDto';
import type { PluginLogEntryDto } from '@/generated/PluginLogEntryDto';
import type { PluginUpdateCandidateDto } from '@/generated/PluginUpdateCandidateDto';
import type { PluginUpdateRequestDto } from '@/generated/PluginUpdateRequestDto';
import type { TrustedPublisherDto } from '@/generated/TrustedPublisherDto';

type PluginSubTab = 'market' | 'installed' | 'custom' | 'tasks' | 'diagnostics';

export type PluginNavigation = { tab: PluginSubTab; select: (tab: PluginSubTab) => void };

export function PluginsPanel({
  navigation,
  profile,
  onOpenPlugins,
  onAssemblyChanged,
  access, onConfigure, sections,
}: PluginEditorOptions & {
  navigation?: PluginNavigation;
  profile?: string;
  onOpenPlugins?: (targetView?: string) => void;
  onAssemblyChanged?: () => Promise<void>;
}): React.JSX.Element {
  const { t } = useI18n();
  const registry = useSlotRegistry();
  const [localTab, selectLocalTab] = useState<PluginSubTab>('installed');
  const { tab: subTab, select: setSubTab } = navigation ?? { tab: localTab, select: selectLocalTab };
  const manage = !!access.can_manage_plugins;
  const selectedTab = manage ? subTab : 'installed';
  const [overview, setOverview] = useState<Awaited<ReturnType<typeof hostApiClient.getPluginsOverview>> | null>(null);
  const [packs, setPacks] = useState<MarketPackSummaryDto[]>([]);
  const [market, setMarket] = useState<MarketSearchResponseDto | null>(null);
  const [indexes, setIndexes] = useState<MarketIndexConfigDto[]>([]);
  const [marketReady, setMarketReady] = useState(false);
  const [publishers, setPublishers] = useState<TrustedPublisherDto[]>([]);
  const [updates, setUpdates] = useState<PluginUpdateCandidateDto[]>([]);
  const [checkingUpdates, setCheckingUpdates] = useState(false);
  const [pendingUpdate, setPendingUpdate] = useState<{ spec: string; report: PluginInspectDto } | null>(null);
  const [exemptions, setExemptions] = useState<CompatibilityExemptionDto[]>([]);
  const [logs, setLogs] = useState<PluginLogEntryDto[]>([]);
  const [diagnostics, setDiagnostics] = useState<PluginDiagnosticsDto | null>(null);

  const [query, setQuery] = useState('');
  const [category, setCategory] = useState('all');
  const [kind, setKind] = useState('all');
  const [selectedIndex, setSelectedIndex] = useState<string>();
  const localIndex = indexes.find(index => index.kind === 'local_dir' && index.enabled);
  const indexId = selectedIndex ?? localIndex?.id ?? '';
  const localMarket = indexId === localIndex?.id;
  const [updatesOnly, setUpdatesOnly] = useState(false);
  const [page, setPage] = useState(1);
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
    setError(null);
    try {
      const result = await hostApiClient.searchPluginMarket({
        q: query.trim() || undefined,
        category: category === 'all' ? undefined : category,
        kind: kind === 'all' ? undefined : kind,
        index_id: indexId || undefined,
        updates_only: updatesOnly || undefined,
        page,
        sort,
      });
      if (request === marketRequest.current) setMarket(result);
    } catch (err) {
      if (request === marketRequest.current) {
        setMarket(null);
        setError(String(err));
      }
    }
  }, [category, indexId, kind, page, query, sort, updatesOnly]);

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
      // Diagnostics probes every remote index. Market discovery must stay offline.
      if (tab === 'diagnostics' || (tab === 'custom' && !profile)) {
        const next = await hostApiClient.getPluginDiagnostics().catch(() => null);
        if (request !== overviewRequest.current) return;
        setDiagnostics(next);
      }
      if (tab === 'market') {
        const idxs = await hostApiClient.listMarketIndexes();
        if (request !== overviewRequest.current) return;
        setIndexes(idxs);
        setSelectedIndex(id => id && !idxs.some(i => i.enabled && i.id === id) ? undefined : id);
        setMarketReady(true);
      }
      if (tab === 'diagnostics') {
        const [idxs, pubs, ex, lg] = await Promise.all([
          hostApiClient.listMarketIndexes(),
          hostApiClient.listTrustedPublishers().catch(() => []),
          hostApiClient.listPluginExemptions(),
          hostApiClient.listPluginLogs({ limit: 80 }),
        ]);
        if (request !== overviewRequest.current) return;
        setIndexes(idxs);
        setPublishers(pubs);
        setExemptions(ex);
        setLogs(lg);
      }
    } catch (err) {
      if (request === overviewRequest.current) setError(String(err));
    } finally {
      if (request === overviewRequest.current) setLoading(false);
    }
  }, [onAssemblyChanged, onOpenPlugins, profile, registry]);

  // The settings dialog can save a different instance (including an inactive
  // one) while this panel remains mounted. Refresh the overview with each new
  // assembly so lifecycle actions use its current profile version.
  useEffect(() => {
    void loadAll();
    return () => { overviewRequest.current++; };
  }, [loadAll, selectedTab, sections]);

  useEffect(() => {
    if (selectedTab !== 'market') {
      setMarketReady(false);
      setMarket(null);
    } else if (marketReady) {
      void loadMarket();
    }
    return () => { marketRequest.current++; };
  }, [loadMarket, marketReady, selectedTab]);

  useEffect(() => {
    if (!marketReady || localMarket || selectedTab !== 'market') {
      setPacks([]);
      return;
    }
    let current = true;
    void hostApiClient.listMarketPacks().catch(() => []).then(next => {
      if (current) setPacks(next);
    });
    return () => { current = false; };
  }, [localMarket, marketReady, selectedTab, indexes]);

  const changeIndex = (id: string) => {
    if (id === indexId) return;
    setSelectedIndex(id);
    setMarket(null);
    setNotice(null);
    setCategory('all');
    if (id === localIndex?.id && (sort === 'stars' || sort === 'forks')) setSort('relevance');
    setPage(1);
  };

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

  const handlePlanInstall = async (specs: string[]): Promise<InstallPlanDto | null> => {
    try {
      setError(null);
      return await hostApiClient.planMarketInstall(specs);
    } catch (err) {
      setError(String(err));
      return null;
    }
  };

  const handleBatchInstall = async (specs: string[], planSha256: string): Promise<void> => {
    try {
      setError(null);
      const res = await hostApiClient.installPluginBatch({
        specs,
        plan_sha256: planSha256,
        accept_risk: false,
        accept_compat_exception: false,
      });
      if (res.unresolved.length) {
        setError(t('plugin.packUnresolved', { ids: res.unresolved.join(', ') }));
        return;
      }
      setNotice(t('plugin.packQueued', { count: res.enqueued_tasks.length }));
      if (res.enqueued_tasks.length) setSubTab('tasks');
      await loadAll();
      await onAssemblyChanged?.();
    } catch (err) {
      setError(String(err));
    }
  };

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

  const handleUpdate = async (pluginId: string, req?: PluginUpdateRequestDto): Promise<void> => {
    try {
      setError(null);
      const task = await hostApiClient.updatePlugin(pluginId, req);
      setPendingUpdate(null);
      setNotice(`Queued update task ${task.id} for ${pluginId}`);
      setSubTab('tasks');
      await loadAll();
      await onAssemblyChanged?.();
    } catch (err) {
      setError(String(err));
    }
  };

  const handleCheckUpdates = async (): Promise<void> => {
    setCheckingUpdates(true);
    setError(null);
    try {
      const found = await hostApiClient.checkPluginUpdates(true);
      setUpdates(found);
      setNotice(
        found.length > 0
          ? `Found ${found.length} plugin update(s) available.`
          : 'All installed plugins are up to date.',
      );
    } catch (err) {
      setError(String(err));
    } finally {
      setCheckingUpdates(false);
    }
  };

  const handleUpdateAll = async (): Promise<void> => {
    try {
      setError(null);
      const tasks = await hostApiClient.applyPluginUpdates();
      setNotice(`Queued ${tasks.length} update task(s).`);
      setSubTab('tasks');
      await loadAll();
      await onAssemblyChanged?.();
    } catch (err) {
      setError(String(err));
    }
  };

  const handleReviewUpdate = async (pluginId: string, targetVersion: string): Promise<void> => {
    const spec = `${pluginId}@${targetVersion}`;
    const report = await handleInspect(spec);
    if (report) {
      setPendingUpdate({ spec, report });
    }
  };

  const handleRefreshIndexes = async (targetIndexId?: string): Promise<void> => {
    const request = ++marketRequest.current;
    const refreshingLocal = targetIndexId !== undefined && targetIndexId === localIndex?.id;
    try {
      setError(null);
      setNotice(null);
      if (refreshingLocal) setMarket(null);
      const results = await hostApiClient.refreshMarketIndexes(targetIndexId);
      if (request !== marketRequest.current) return;
      if (refreshingLocal) {
        const local = results.find(result => result.id === targetIndexId);
        if (!local?.ok) {
          setError(local?.error || t('plugin.localSyncFailed'));
          return;
        }
        setNotice(t('plugin.localSynced', { count: local.item_count }));
      } else {
        const ok = results.filter((r) => r.ok).length;
        setNotice(`Synced ${ok}/${results.length} market index(es).`);
      }
      if (activeTab.current === 'market') await loadMarket();
    } catch (err) {
      if (request === marketRequest.current) setError(String(err));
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

      {!navigation && access.can_inspect_plugins && (
        <FirstBootSetup manage={manage} onOpen={setSubTab} onRefresh={onAssemblyChanged ?? loadAll} />
      )}

      {selectedTab === 'market' && marketReady && (
        <PluginMarketTab
          key={indexId}
          market={market}
          indexes={indexes}
          packs={packs}
          loading={loading}
          query={query}
          category={category}
          kind={kind}
          indexId={indexId}
          updatesOnly={updatesOnly}
          page={page}
          sort={sort}
          onQueryChange={(q) => { setQuery(q); setPage(1); }}
          onCategoryChange={(c) => { setCategory(c); setPage(1); }}
          onKindChange={(k) => { setKind(k); setPage(1); }}
          onIndexIdChange={changeIndex}
          onUpdatesOnlyChange={(v) => { setUpdatesOnly(v); setPage(1); }}
          onPageChange={setPage}
          onSortChange={setSort}
          onSearch={() => void loadMarket()}
          onRefreshIndexes={() => handleRefreshIndexes(indexId || undefined)}
          onListVersions={(pluginId) => hostApiClient.listMarketVersions(pluginId)}
          onPlanInstall={handlePlanInstall}
          onBatchInstall={handleBatchInstall}
          profile={profile ?? diagnostics?.profile}
          onInstall={handleInstall}
          onUpdate={handleUpdate}
          onInspect={handleInspect}
        />
      )}

      {selectedTab === 'installed' && (
        <>
          {pendingUpdate && (
            <div className="card" data-testid="installed-update-review-card">
              <div className="card-title">
                Update {pendingUpdate.report.name} ({pendingUpdate.report.id} v{pendingUpdate.report.version})
              </div>
              <PluginInstallReview
                spec={pendingUpdate.spec}
                report={pendingUpdate.report}
                profile={profile ?? diagnostics?.profile}
                mode="update"
                onInstall={handleInstall}
                onUpdate={handleUpdate}
                onCancel={() => setPendingUpdate(null)}
              />
            </div>
          )}
          <PluginInstalledTab
            plugins={overview?.plugins ?? []}
            updates={updates}
            checkingUpdates={checkingUpdates}
            refreshing={loading}
            patchRevision={overview?.patchRevision}
            access={access}
            sections={sections}
            onConfigure={onConfigure}
            onToggle={handleToggle}
            onUpdatePermissions={handleUpdatePermissions}
            onUpdate={(id) => handleUpdate(id)}
            onCheckUpdates={handleCheckUpdates}
            onUpdateAll={handleUpdateAll}
            onReviewUpdate={handleReviewUpdate}
            onUninstall={handleUninstall}
          />
        </>
      )}

      {selectedTab === 'custom' && (
        <PluginCustomInstallTab
          onInspect={handleInspect}
          profile={profile ?? diagnostics?.profile}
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
          publishers={publishers}
          exemptions={exemptions}
          logs={logs}
          diagnostics={diagnostics}
          onSaveIndexes={async (next) => {
            const saved = await hostApiClient.replaceMarketIndexes(next.filter(i => i.kind !== 'local_dir'));
            setIndexes(saved);
          }}
          onRefreshIndexes={handleRefreshIndexes}
          onAddPublisher={async (publicKeyEd25519, label) => {
            const added = await hostApiClient.addTrustedPublisher({
              public_key_ed25519: publicKeyEd25519,
              ...(label ? { label } : {}),
            });
            setPublishers((prev) => [...prev.filter((p) => p.key_id !== added.key_id), added]);
            setNotice(`Trusted publisher ${added.key_id}`);
          }}
          onRemovePublisher={async (keyId) => {
            await hostApiClient.removeTrustedPublisher(keyId);
            setPublishers((prev) => prev.filter((p) => p.key_id !== keyId));
            setNotice(`Removed publisher ${keyId}`);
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
