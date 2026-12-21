import React, { useCallback, useEffect, useRef, useState } from 'react';
import { Boxes, RefreshCw } from 'lucide-react';

import { FirstBootSetup } from '@/components/FirstBootSetupOverlay';
import { PluginInstallReview } from '@/components/PluginInstallReview';
import { PluginInstalledTab, type PluginEditorOptions } from '@/components/PluginInstalledTab';
import { matchesSelection, needsApproval, PluginBatchUpdateReview } from './PluginUpdateReview';
import { PluginMarketTab } from '@/components/PluginMarketTab';
import { PluginCustomInstallTab, PluginTasksTab } from '@/components/PluginOpsTabs';
import { PluginDiagnosticsTab } from '@/components/PluginDiagnosticsTab';
import { syncPluginUiSlots } from '@/host/syncPluginUiSlots';
import { useI18n, type I18nKey, type TranslationParams } from '@/i18n/localeRuntime';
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
import type { PluginTaskDto } from '@/generated/PluginTaskDto';
import type { PluginUpdateCandidateDto } from '@/generated/PluginUpdateCandidateDto';
import type { PluginUpdateRequestDto } from '@/generated/PluginUpdateRequestDto';
import type { PluginUpdateReviewDto } from '@/generated/PluginUpdateReviewDto';
import type { TrustedPublisherDto } from '@/generated/TrustedPublisherDto';

const inProgress = (task: PluginTaskDto) => task.status === 'pending' || task.status === 'running';

type PanelMessage = { key: I18nKey; params?: TranslationParams };

function reviewError(error: unknown): PanelMessage | string {
  if (!(error instanceof HttpError)) return String(error);
  if (error.status === 400 || error.status === 409) {
    return { key: 'plugin.update.reviewFailed', params: { detail: error.message } };
  }
  return String(error);
}

type BatchUpdate = { phase: 'previewing' | 'applying' } | { phase: 'review'; rows: PluginUpdateReviewDto[] };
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
  const [tasks, setTasks] = useState<PluginTaskDto[]>([]);
  const taskRevision = useRef(0);
  const [taskRequest, setTaskRequest] = useState(selectedTab === 'tasks' ? 1 : 0);
  const taskTabOpen = useRef(selectedTab === 'tasks');
  const activeTasksCount = tasks.filter(inProgress).length;
  const hasRunningTask = activeTasksCount > 0;
  const deferOverview = selectedTab === 'tasks' && (hasRunningTask || taskRequest > 0);
  const [packs, setPacks] = useState<MarketPackSummaryDto[]>([]);
  const [market, setMarket] = useState<MarketSearchResponseDto | null>(null);
  const [searching, setSearching] = useState(false);
  const [marketRevision, setMarketRevision] = useState(0);
  const [indexes, setIndexes] = useState<MarketIndexConfigDto[]>([]);
  const [marketReady, setMarketReady] = useState(false);
  const [publishers, setPublishers] = useState<TrustedPublisherDto[]>([]);
  const [updates, setUpdates] = useState<PluginUpdateCandidateDto[]>([]);
  const [checkingUpdates, setCheckingUpdates] = useState(false);
  const [pendingUpdate, setPendingUpdate] = useState<{ spec: string; report: PluginInspectDto } | null>(null);
  const [batch, setBatch] = useState<BatchUpdate | null>(null);
  const previewRequest = useRef<AbortController | null>(null);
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
  const [notice, setNotice] = useState<PanelMessage | null>(null);
  const [error, setError] = useState<string | PanelMessage | null>(null);

  const overviewRequest = useRef(0);
  const marketRequest = useRef(0);
  const syncRequest = useRef(0);
  const activeTab = useRef(selectedTab);
  activeTab.current = selectedTab;

  const loadMarket = useCallback(async () => {
    const request = ++marketRequest.current;
    setError(null);
    setSearching(true);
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
    } finally {
      if (request === marketRequest.current) setSearching(false);
    }
  }, [category, indexId, kind, page, query, sort, updatesOnly]);

  const loadAll = useCallback(async () => {
    const request = ++overviewRequest.current;
    const revision = taskRevision.current;
    const tab = activeTab.current;
    setLoading(true);
    try {
      setError(null);
      const ov = await hostApiClient.getPluginsOverview();
      if (request !== overviewRequest.current) return;
      setOverview(ov);
      // Once polling starts it owns the terminal transition and refreshes
      // the assembly, even if an overview sees the completed batch first.
      if (revision === taskRevision.current) {
        setTasks(current => current.some(inProgress) ? current : ov.tasks);
      }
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
    // Another window may have queued a batch while Installed is still loading.
    const enteringTasks = selectedTab === 'tasks' && !taskTabOpen.current;
    taskTabOpen.current = selectedTab === 'tasks';
    if (enteringTasks && !deferOverview) setTaskRequest(1);
    // Opening Tasks and each hot-mount event would otherwise queue another
    // profile read behind the installer. Resume when the task feed settles.
    if (deferOverview || enteringTasks) {
      setLoading(false);
      return;
    }
    void loadAll();
    return () => { overviewRequest.current++; };
  }, [loadAll, selectedTab, sections, deferOverview]);

  useEffect(() => {
    if (selectedTab !== 'market') {
      setMarketReady(false);
      setMarket(null);
    } else if (marketReady) {
      void loadMarket();
    }
    return () => { marketRequest.current++; };
  }, [loadMarket, marketReady, marketRevision, selectedTab]);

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

  const showQueuedTasks = async (queued: PluginTaskDto[]) => {
    const ids = new Set(queued.map(task => task.id));
    taskRevision.current++;
    // Enqueue returns FIFO order but the task feed displays newest first.
    const newestFirst = [...queued].reverse();
    setTasks(previous => [...newestFirst, ...previous.filter(task => !ids.has(task.id))]);
    // This transition already has a fresh queue response.
    taskTabOpen.current = true;
    setSubTab('tasks');
    if (!queued.some(inProgress)) await onAssemblyChanged?.();
  };

  // Reading the full profile waits for the install transaction. The task
  // queue is independent, so progress and cancellation can stay live.
  const refreshTasks = () => setTaskRequest(request => request + 1);
  useEffect(() => {
    if (!hasRunningTask && !taskRequest) return;
    let stopped = false;
    const poll = async () => {
      const revision = taskRevision.current;
      try {
        const next = await hostApiClient.listPluginTasks();
        if (stopped) return;
        if (revision === taskRevision.current) {
          taskRevision.current++;
          setTasks(next);
          if (!next.some(inProgress)) {
            if (hasRunningTask) {
              if (activeTab.current !== 'tasks') void loadAll();
              void onAssemblyChanged?.();
            }
            return;
          }
        }
      } catch (err) {
        if (!stopped && revision === taskRevision.current) setError(String(err));
      } finally {
        if (!stopped && taskRequest) setTaskRequest(0);
      }
      if (!stopped && !taskRequest) timer = setTimeout(poll, 600);
    };
    let timer = setTimeout(poll, taskRequest ? 0 : 600);
    return () => {
      stopped = true;
      clearTimeout(timer);
    };
  }, [hasRunningTask, taskRequest, loadAll, onAssemblyChanged]);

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
        setError({ key: 'plugin.packUnresolved', params: { ids: res.unresolved.join(', ') } });
        return;
      }
      setNotice({ key: 'plugin.packQueued', params: { count: res.enqueued_tasks.length } });
      if (res.enqueued_tasks.length) await showQueuedTasks(res.enqueued_tasks);
      else {
        await loadAll();
        await onAssemblyChanged?.();
      }
    } catch (err) {
      setError(String(err));
    }
  };

  const handleInstall = async (request: PluginInstallRequestDto): Promise<void> => {
    try {
      setError(null);
      const task = await hostApiClient.installPlugin(request);
      setNotice({ key: 'plugin.hub.installQueued', params: { task: task.id, id: task.plugin_id } });
      await showQueuedTasks([task]);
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
      setNotice({
        key: res.enabled
          ? res.needs_restart ? 'plugin.hub.enabledRestart' : 'plugin.hub.enabled'
          : res.needs_restart ? 'plugin.hub.disabledRestart' : 'plugin.hub.disabled',
        params: { id: res.plugin_id, count: res.affected_plugins.length },
      });
      await loadAll();
      await onAssemblyChanged?.();
    } catch (err) {
      if (err instanceof HttpError && err.status === 409) {
        await Promise.allSettled([loadAll(), onAssemblyChanged?.()]);
        setError({ key: 'plugin.toggleConflict' });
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
    setNotice({ key: 'common.saved' });
    await Promise.allSettled([loadAll(), onAssemblyChanged?.()]);
  };

  const handleUpdate = async (
    pluginId: string, req?: PluginUpdateRequestDto, rollbackRevision?: string,
  ): Promise<void> => {
    const request = previewRequest.current;
    try {
      setError(null);
      const task = rollbackRevision
        ? await hostApiClient.rollbackPlugin(pluginId, rollbackRevision)
        : await hostApiClient.updatePlugin(pluginId, req);
      if (request && previewRequest.current !== request) return;
      setPendingUpdate(null);
      setNotice({ key: 'plugin.hub.updateQueued', params: { task: task.id, id: pluginId } });
      await showQueuedTasks([task]);
    } catch (err) {
      if (request && previewRequest.current !== request) return;
      setError(req?.approved_review ? reviewError(err) : String(err));
    }
  };

  const handleCheckUpdates = async (): Promise<void> => {
    setCheckingUpdates(true);
    setError(null);
    try {
      const found = await hostApiClient.checkPluginUpdates(true);
      setUpdates(found);
      setNotice(found.length
        ? { key: 'plugin.hub.updatesAvailable', params: { count: found.length } }
        : { key: 'plugin.hub.upToDate' });
    } catch (err) {
      setError(String(err));
    } finally {
      setCheckingUpdates(false);
    }
  };

  const cancelPreview = () => {
    previewRequest.current?.abort();
    previewRequest.current = null;
    setBatch(null);
  };

  // A preview is valid only in the tab and permission context that requested it.
  useEffect(() => {
    setBatch(null);
    setPendingUpdate(null);
    return () => {
      previewRequest.current?.abort();
      previewRequest.current = null;
    };
  }, [selectedTab, manage, access.can_manage_grants, overview?.patchRevision]);

  const applyReviewedUpdates = async (rows: PluginUpdateReviewDto[]) => {
    if (!manage || (rows.some(needsApproval) && !access.can_manage_grants)) return;
    setBatch({ phase: 'applying' });
    try {
      setError(null);
      const tasks = await hostApiClient.applyPluginUpdates({ reviewed_updates: rows });
      setNotice({ key: 'plugin.hub.allQueued', params: { count: tasks.length } });
      await showQueuedTasks(tasks);
    } catch (err) {
      setError(reviewError(err));
    } finally {
      setBatch(null);
    }
  };

  const handleUpdateAll = async (selected: PluginUpdateCandidateDto[]) => {
    if (batch || !manage || !selected.length) return;
    const controller = new AbortController();
    previewRequest.current = controller;
    setError(null);
    setNotice(null);
    setPendingUpdate(null);
    setBatch({ phase: 'previewing' });
    try {
      const rows = await hostApiClient.previewPluginUpdates(selected.map(p => p.plugin_id), controller.signal);
      if (controller.signal.aborted) return;
      if (!matchesSelection(selected, rows)) {
        setBatch(null);
        setError({ key: 'plugin.update.stale' });
      } else if (rows.some(needsApproval)) {
        setBatch({ phase: 'review', rows });
      } else {
        await applyReviewedUpdates(rows);
      }
    } catch (err) {
      if (!controller.signal.aborted) {
        setBatch(null);
        setError(reviewError(err));
      }
    }
  };

  const handleReviewUpdate = async (pluginId: string, targetVersion?: string): Promise<void> => {
    if (batch || !manage) return;
    const controller = new AbortController();
    previewRequest.current = controller;
    const current = () => previewRequest.current === controller && activeTab.current === 'installed';
    setError(null);
    setPendingUpdate(null);
    try {
      // Advanced Update is available before Check Updates. A successful check
      // with no market release is the only fallback to the original source.
      if (!targetVersion) {
        const found = await hostApiClient.checkPluginUpdates(true);
        if (!current()) return;
        const candidate = found.find(item => item.plugin_id === pluginId);
        if (!candidate) return handleUpdate(pluginId);
        targetVersion = candidate.latest_version;
      }
      const spec = `${pluginId}@${targetVersion}`;
      const report = await hostApiClient.inspectPlugin({ spec });
      if (!current()) return;
      if (report.id !== pluginId || report.version !== targetVersion) {
        setError({ key: 'plugin.update.stale' });
        return;
      }
      setPendingUpdate({ spec, report });
    } catch (err) {
      if (current()) setError(reviewError(err));
    }
  };

  // Editing a query does not cancel the index refresh. Switching sources does.
  useEffect(() => () => { syncRequest.current++; }, [selectedTab, indexId]);

  const handleRefreshIndexes = async (targetIndexId?: string): Promise<void> => {
    const request = ++syncRequest.current;
    const refreshingLocal = targetIndexId !== undefined && targetIndexId === localIndex?.id;
    try {
      setError(null);
      setNotice(null);
      if (refreshingLocal) setMarket(null);
      const results = await hostApiClient.refreshMarketIndexes(targetIndexId);
      if (request !== syncRequest.current) return;
      if (refreshingLocal) {
        const local = results.find(result => result.id === targetIndexId);
        if (!local?.ok) {
          setError(local?.error || { key: 'plugin.localSyncFailed' });
          return;
        }
        setNotice({ key: 'plugin.localSynced', params: { count: local.item_count } });
      } else {
        const ok = results.filter((r) => r.ok).length;
        setNotice({ key: 'plugin.syncResult', params: { ok, total: results.length } });
      }
      if (activeTab.current === 'diagnostics') {
        await loadAll();
      } else if (activeTab.current === 'market') {
        // Re-run with the current filters even if they changed while syncing.
        setMarketRevision((revision) => revision + 1);
      }
    } catch (err) {
      if (request === syncRequest.current) setError(String(err));
    }
  };

  const handleUninstall = async (pluginId: string): Promise<void> => {
    try {
      setError(null);
      const task = await hostApiClient.uninstallPlugin(pluginId);
      setNotice({ key: 'plugin.hub.uninstallQueued', params: { task: task.id, id: pluginId } });
      await showQueuedTasks([task]);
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
            onClick={() => selectedTab === 'tasks' ? refreshTasks() : void loadAll()}
          >
            <RefreshCw size={12} />
            {t(loading ? 'plugin.hub.refreshing' : 'common.refresh')}
          </button>
        </div>
      </div>

      {notice && (
        <div className="pill ok" role="status" style={{ whiteSpace: 'normal', overflowWrap: 'anywhere' }}>
          {t(notice.key, notice.params)}
        </div>
      )}
      {error && (
        <div className="pill err" role="alert" style={{ whiteSpace: 'normal', overflowWrap: 'anywhere' }}>
          {typeof error === 'string' ? error : t(error.key, error.params)}
        </div>
      )}

      <div style={{ display: 'flex', gap: 6, flexWrap: 'wrap' }} role="tablist">
        {(
          [
            ['installed', t('plugin.installedTab.filter', { kind: t('plugin.installed'), count: overview?.plugins.length ?? 0 })],
            ['market', t('plugin.market')],
            ['custom', t('plugin.install')],
            [
              'tasks',
              activeTasksCount > 0
                ? t('plugin.hub.activeTasks', { count: activeTasksCount })
                : t('plugin.hub.tasks', { count: tasks.length }),
            ],
            ['diagnostics', t('plugin.hub.diagnostics')],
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
          loading={loading || searching}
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
          canManageGrants={access.can_manage_grants}
          onInspect={handleInspect}
        />
      )}

      {selectedTab === 'installed' && (
        <>
          {batch && (batch.phase === 'review' ? (
            <PluginBatchUpdateReview
              reviews={batch.rows}
              canManageGrants={!!access.can_manage_grants}
              onConfirm={() => void applyReviewedUpdates(batch.rows)}
              onCancel={cancelPreview}
            />
          ) : (
            <div className="card" role="status" style={{ display: 'flex', alignItems: 'center', gap: 10 }}>
              {t(batch.phase === 'previewing' ? 'plugin.update.previewing' : 'plugin.update.applying')}
              {batch.phase === 'previewing' && (
                <button type="button" className="btn ghost sm" onClick={cancelPreview}>{t('common.cancel')}</button>
              )}
            </div>
          ))}
          {pendingUpdate && (
            <div className="card" data-testid="installed-update-review-card">
              <div className="card-title">
                {t('plugin.hub.update', {
                  name: pendingUpdate.report.name, id: pendingUpdate.report.id, version: pendingUpdate.report.version,
                })}
              </div>
              <PluginInstallReview
                spec={pendingUpdate.spec}
                report={pendingUpdate.report}
                profile={profile ?? diagnostics?.profile}
                mode="update"
                canManageGrants={access.can_manage_grants}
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
            batchState={batch?.phase}
            refreshing={loading}
            patchRevision={overview?.patchRevision}
            access={access}
            sections={sections}
            onConfigure={onConfigure}
            onToggle={handleToggle}
            onUpdatePermissions={handleUpdatePermissions}
            onUpdate={handleReviewUpdate}
            onRollback={(id, revision) => handleUpdate(id, undefined, revision)}
            onCheckUpdates={handleCheckUpdates}
            onUpdateAll={handleUpdateAll}
            onUninstall={handleUninstall}
          />
        </>
      )}

      {selectedTab === 'custom' && (
        <PluginCustomInstallTab
          onInspect={handleInspect}
          profile={profile ?? diagnostics?.profile}
          canManageGrants={access.can_manage_grants}
          onInstall={handleInstall}
        />
      )}

      {selectedTab === 'tasks' && (
        <PluginTasksTab
          tasks={tasks}
          pendingRestarts={overview?.pending_restarts ?? []}
          onCancelTask={async (taskId) => {
            try {
              await hostApiClient.cancelPluginTask(taskId);
              refreshTasks();
            } catch (err) {
              setError(String(err));
            }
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
            await loadAll();
          }}
          onRefreshIndexes={handleRefreshIndexes}
          onAddPublisher={async (publicKeyEd25519, label) => {
            const added = await hostApiClient.addTrustedPublisher({
              public_key_ed25519: publicKeyEd25519,
              ...(label ? { label } : {}),
            });
            setPublishers((prev) => [...prev.filter((p) => p.key_id !== added.key_id), added]);
            setNotice({ key: 'plugin.hub.trusted', params: { id: added.key_id } });
          }}
          onRemovePublisher={async (keyId) => {
            await hostApiClient.removeTrustedPublisher(keyId);
            setPublishers((prev) => prev.filter((p) => p.key_id !== keyId));
            setNotice({ key: 'plugin.hub.removed', params: { id: keyId } });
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
