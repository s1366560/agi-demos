import React, { useCallback, useEffect, useLayoutEffect, useRef, useState } from 'react';
import { Boxes, RefreshCw } from 'lucide-react';
import { StatusBanner } from '@agistack/ui-primitives';

import { FirstBootSetup } from '@/components/FirstBootSetupOverlay';
import { PluginInstallReview } from '@/components/PluginInstallReview';
import { PluginInstalledTab, type PluginEditorOptions } from '@/components/PluginInstalledTab';
import { matchesSelection, needsApproval, PluginBatchUpdateReview } from './PluginUpdateReview';
import { PluginMarketTab } from '@/components/PluginMarketTab';
import { PluginCustomInstallTab, PluginTasksTab } from '@/components/PluginOpsTabs';
import { PluginDiagnosticsTab } from '@/components/PluginDiagnosticsTab';
import { syncPluginUiSlots } from '@/host/syncPluginUiSlots';
import { useI18n, type I18nKey, type TranslationParams } from '@/i18n/localeRuntime';
import { InlineIssues } from '@/host/notifications/InlineIssues';
import { usePanel } from '@/host/notifications/panels';
import { inProgress, usePluginTaskPolling, usePluginTasks } from '@/host/notifications/pluginTasks';
import { marketIssue, marketIssueArgs } from './marketIssues';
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

type PanelMessage = { key: I18nKey; params?: TranslationParams; detail?: string };

function reviewError(error: unknown): PanelMessage {
  return marketIssue(error) ?? { key: error instanceof HttpError && [400,409].includes(error.status)
    ? 'plugin.update.stale' : 'notice.reviewAction' };
}

type BatchUpdate = { phase: 'previewing' | 'applying' } | { phase: 'review'; rows: PluginUpdateReviewDto[] };
type PluginSubTab = 'market' | 'installed' | 'custom' | 'tasks' | 'diagnostics';

export type PluginNavigation = { tab: PluginSubTab; select: (tab: PluginSubTab) => void };

export function PluginsPanel({
  navigation,
  profile,
  pageUpdates,
  onOpenPlugins,
  onAssemblyChanged,
  access, onConfigure, sections,
}: PluginEditorOptions & {
  navigation?: PluginNavigation;
  profile?: string;
  pageUpdates?: readonly string[];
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
  const [canEditIndexes,setCanEditIndexes] = useState(false);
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
  const panel = usePanel(`plugins:${selectedTab}`);
  const tracking = usePluginTasks();
  const setError = (error: PanelMessage | null) => {
    if (error) panel.report('action',error.key,error.detail);
    else panel.resolve('action','removed');
  };
  useEffect(() => {
    if (!notice) return;
    const timer = setTimeout(() => setNotice(null), 3200);
    return () => clearTimeout(timer);
  },[notice]);

  const overviewRequest = useRef(0);
  const marketRequest = useRef(0);
  const syncRequest = useRef(0);
  const activeTab = useRef<PluginSubTab | null>(selectedTab);
  useLayoutEffect(() => {
    activeTab.current = selectedTab;
    return () => { activeTab.current = null; };
  }, [selectedTab]);

  const loadMarket = useCallback(async () => {
    const request = ++marketRequest.current;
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
      if (request === marketRequest.current) {
        setMarket(result);
        panel.resolve('market');
      }
    } catch (err) {
      if (request === marketRequest.current) {
        setMarket(null);
        panel.report('market', ...marketIssueArgs(err, 'notice.marketRead'));
      }
    } finally {
      if (request === marketRequest.current) setSearching(false);
    }
  }, [panel,category, indexId, kind, page, query, sort, updatesOnly]);

  const loadAll = useCallback(async () => {
    const tab = selectedTab;
    if (tab !== activeTab.current) return;
    const request = ++overviewRequest.current;
    const revision = taskRevision.current;
    setLoading(true);
    try {
      if (tab === 'diagnostics') setCanEditIndexes(false);
      const applyTasks = tracking?.beginRead();
      const ov = await hostApiClient.getPluginsOverview();
      if (request !== overviewRequest.current) return;
      setOverview(ov);
      // Once polling starts it owns the terminal transition and refreshes
      // the assembly, even if an overview sees the completed batch first.
      if (revision === taskRevision.current) {
        applyTasks?.(ov.tasks);
        setTasks(current => current.some(inProgress) ? current : ov.tasks);
      }
      // The full Host assembly owns slots when this panel is embedded in the shell.
      if (!onAssemblyChanged) syncPluginUiSlots(registry, ov.active_ui_slots, onOpenPlugins);
      // Diagnostics probes every remote index. Market discovery must stay offline.
      if (tab === 'diagnostics' || (tab === 'custom' && !profile)) {
        const next = await hostApiClient.getPluginDiagnostics().catch(() => null);
        if (request !== overviewRequest.current) return;
        setDiagnostics(next);
        if (next) panel.resolve('diagnostics');
        else if (tab === 'diagnostics') panel.report('diagnostics','notice.pluginsRead');
      }
      if (tab === 'market') {
        const idxs = await hostApiClient.listMarketIndexes();
        if (request !== overviewRequest.current) return;
        setIndexes(idxs);
        setSelectedIndex(id => id && !idxs.some(i => i.enabled && i.id === id) ? undefined : id);
        setMarketReady(true);
      }
      if (tab === 'diagnostics') {
        const [idxs, pubs, ex, lg] = await Promise.allSettled([
          hostApiClient.listMarketIndexes(),
          hostApiClient.listTrustedPublishers(),
          hostApiClient.listPluginExemptions(),
          hostApiClient.listPluginLogs({ limit: 80 }),
        ]);
        if (request !== overviewRequest.current) return;
        setCanEditIndexes(idxs.status === 'fulfilled');
        if (idxs.status === 'fulfilled') setIndexes(idxs.value);
        if (pubs.status === 'fulfilled') setPublishers(pubs.value);
        if (ex.status === 'fulfilled') setExemptions(ex.value);
        if (lg.status === 'fulfilled') setLogs(lg.value);
        if ([idxs,pubs,ex,lg].some(result=>result.status==='rejected')) {
          panel.report('read','notice.pluginsRead');
          return;
        }
      }
      panel.resolve('read');
    } catch {
      if (request === overviewRequest.current) panel.report('read',
        tab === 'market' ? 'notice.marketRead' : 'notice.pluginsRead');
    } finally {
      if (request === overviewRequest.current) setLoading(false);
    }
  }, [onAssemblyChanged, onOpenPlugins, profile, registry, panel, tracking, selectedTab]);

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
    void hostApiClient.listMarketPacks().then(next => {
      if (current) { setPacks(next); panel.resolve('packs'); }
    }).catch(() => {
      if (current) { setPacks([]); panel.report('packs','notice.pluginsRead'); }
    });
    return () => { current = false; };
  }, [localMarket, marketReady, selectedTab, indexes, panel]);

  const changeIndex = (id: string) => {
    if (id === indexId) return;
    panel.resolve('sync','removed');
    panel.resolve('packs','removed');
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
    if (activeTab.current === selectedTab) {
      // This transition already has a fresh queue response.
      taskTabOpen.current = true;
      setSubTab('tasks');
    }
    if (!queued.some(inProgress)) await onAssemblyChanged?.();
  };

  const refreshTasks = () => setTaskRequest(request => request + 1);
  usePluginTaskPolling({
    running: hasRunningTask, request: taskRequest, setRequest: setTaskRequest,
    taskRevision, setTasks, loadAll, onAssemblyChanged, panel,
  });

  const handlePlanInstall = async (specs: string[]): Promise<InstallPlanDto | null> => {
    try {
      setError(null);
      return await hostApiClient.planMarketInstall(specs);
    } catch (err) {
      setError(marketIssue(err) ?? {key:'notice.reviewAction'});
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
      tracking?.submitted(res.enqueued_tasks);
      if (res.unresolved.length) {
        setError({key:'notice.reviewAction'});
        return;
      }
      setNotice({ key: 'plugin.packQueued', params: { count: res.enqueued_tasks.length } });
      if (res.enqueued_tasks.length) await showQueuedTasks(res.enqueued_tasks);
      else {
        await loadAll();
        await onAssemblyChanged?.();
      }
    } catch (err) {
      panel.report('batch', ...marketIssueArgs(err, 'notice.checkTask'));
    }
  };

  const handleInstall = async (request: PluginInstallRequestDto): Promise<void> => {
    try {
      setError(null);
      const task = await hostApiClient.installPlugin(request);
      tracking?.submitted([task]);
      setNotice({ key: 'plugin.hub.installQueued', params: { task: task.id, id: task.plugin_id } });
      await showQueuedTasks([task]);
    } catch (err) {
      panel.report('install', ...marketIssueArgs(err, 'notice.checkTask'));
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
      panel.report('toggle','notice.checkTask');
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
    pluginId: string, req?: PluginUpdateRequestDto,
    rollback?: [revision: string, review?: PluginUpdateReviewDto],
  ): Promise<void> => {
    const request = previewRequest.current;
    try {
      setError(null);
      const task = rollback
        ? await hostApiClient.rollbackPlugin(pluginId, ...rollback)
        : await hostApiClient.updatePlugin(pluginId, req);
      tracking?.submitted([task]);
      if (request && previewRequest.current !== request) return;
      setPendingUpdate(null);
      const key = rollback ? 'plugin.rollback.queued' : 'plugin.hub.updateQueued';
      setNotice({ key, params: { task: task.id, id: pluginId } });
      await showQueuedTasks([task]);
    } catch (err) {
      // A preview can expire after submitting. Keep the original tab's write outcome.
      const stale = rollback ? 'plugin.rollback.stale' : 'plugin.update.stale';
      const key = err instanceof HttpError && [400,409].includes(err.status) ? stale : 'notice.checkTask';
      panel.report('update:' + pluginId, ...marketIssueArgs(err, key));
    }
  };

  const handleCheckUpdates = async (): Promise<void> => {
    setCheckingUpdates(true);
    setError(null);
    setNotice(null);
    try {
      const found = await hostApiClient.checkPluginUpdates(true);
      setUpdates(found);
      setNotice(found.length
        ? { key: 'plugin.hub.updatesAvailable', params: { count: found.length } }
        : { key: 'plugin.hub.upToDate' });
    } catch (err) {
      setError(marketIssue(err) ?? {key:'notice.reviewAction'});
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
      tracking?.submitted(tasks);
      setNotice({ key: 'plugin.hub.allQueued', params: { count: tasks.length } });
      await showQueuedTasks(tasks);
    } catch (err) {
      if (err instanceof HttpError && [400,409].includes(err.status)) setError(reviewError(err));
      else panel.report('batch', ...marketIssueArgs(err, 'notice.checkTask'));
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
        // Preview can fail during download or verification before any task exists.
        setError(marketIssue(err) ?? { key: err instanceof HttpError && err.status === 409
          ? 'plugin.update.stale' : 'plugin.update.reviewFailed' });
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
          panel.report('sync','plugin.localSyncFailed');
          return;
        }
        panel.resolve('sync');
        setNotice({ key: 'plugin.localSynced', params: { count: local.item_count } });
      } else {
        const ok = results.filter((r) => r.ok).length;
        if (ok === results.length) panel.resolve('sync');
        else {
          const issue = results.map(row => marketIssue(row.error)).find(Boolean);
          panel.report('sync', issue?.key ?? 'notice.marketSync', issue?.detail);
        }
        setNotice({ key: 'plugin.syncResult', params: { ok, total: results.length } });
      }
      if (activeTab.current === 'diagnostics') {
        await loadAll();
      } else if (activeTab.current === 'market') {
        // Re-run with the current filters even if they changed while syncing.
        setMarketRevision((revision) => revision + 1);
      }
    } catch (err) {
      if (request === syncRequest.current) {
        panel.report('sync', ...marketIssueArgs(err, refreshingLocal ? 'plugin.localSyncFailed' : 'notice.marketSync'));
      }
    }
  };

  const handleUninstall = async (pluginId: string): Promise<void> => {
    try {
      setError(null);
      const task = await hostApiClient.uninstallPlugin(pluginId);
      tracking?.submitted([task]);
      setNotice({ key: 'plugin.hub.uninstallQueued', params: { task: task.id, id: pluginId } });
      await showQueuedTasks([task]);
    } catch (err) {
      panel.report('uninstall','notice.checkTask');
    }
  };

  const handleInspect = async (spec: string): Promise<PluginInspectDto | null> => {
    try {
      setError(null);
      return await hostApiClient.inspectPlugin({ spec });
    } catch (err) {
      setError(marketIssue(err) ?? {key:'notice.reviewAction'});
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
            onClick={() => { setNotice(null); setSubTab(id); }}
          >
            {label}
          </button>
        ))}
      </div>

      {!!pageUpdates?.length && (
        <StatusBanner tone="warning" role="status">
          {t((profile ?? diagnostics?.profile) === 'desktop' ? 'plugin.ops.reloadWindow' : 'plugin.ops.reloadPage', { plugins: pageUpdates.join(', ') })}
        </StatusBanner>
      )}
      <InlineIssues panel={panel} busy={loading || searching} reload={() => {
        void loadAll();
        if (selectedTab === 'market' && marketReady) setMarketRevision(n=>n+1);
      }} />
      {notice && <div className="host-issue" role="status">{t(notice.key, notice.params)}</div>}

      {!navigation && access.can_inspect_plugins && (
        <FirstBootSetup activePluginCount={overview?.plugins.length} manage={manage} onOpen={setSubTab} onRefresh={onAssemblyChanged ?? loadAll} />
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
            onRollback={(id, ...args) => handleUpdate(id, undefined, args)}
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
          profile={profile ?? diagnostics?.profile}
          panel={panel}
          pendingRestarts={overview?.pending_restarts ?? []}
          onCancelTask={async (taskId) => {
            try {
              await hostApiClient.cancelPluginTask(taskId);
              panel.resolve('cancel');
              refreshTasks();
            } catch { panel.report('cancel','notice.checkTask'); }
          }}
        />
      )}

      {selectedTab === 'diagnostics' && (
        <PluginDiagnosticsTab
          canEditIndexes={canEditIndexes && !loading}
          onFailure={(id, label) => {
            if (id === 'indexes') setCanEditIndexes(false);
            panel.report('edit:' + id, 'notice.checkChange', label);
          }}
          onSuccess={id => panel.resolve('edit:' + id)}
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
