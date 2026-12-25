import React, { useEffect, useRef, useState } from 'react';
import { ChevronLeft, ChevronRight, Download, ExternalLink, Eye, Puzzle, RotateCcw, Star } from 'lucide-react';

import { LocalBuildInfo, LocalMarketEmpty } from './LocalMarketInfo';
import { MarketPluginIcon } from './MarketPluginIcon';
import {
  PluginInstallReview,
  PluginPublisher,
  type InstallPlugin,
  type ReviewMode,
  type UpdatePlugin,
} from './PluginInstallReview';
import { PluginMarketPacks, type PluginMarketPacksProps } from './PluginMarketPacks';
import { PluginMarketSearch, type PluginMarketSearchProps } from './PluginMarketSearch';
import { marketIssueText, safeMarketText } from './marketIssues';
import { compatibilityLabel, marketWarning, pluginKindLabel, type PluginTranslate } from './pluginLabels';
import { catalogDefault } from '@/i18n/dictionaries/pluginMarket';
import { useI18n } from '@/i18n/localeRuntime';
import type { MarketPackSummaryDto } from '@/generated/MarketPackSummaryDto';
import type { MarketPluginSummaryDto } from '@/generated/MarketPluginSummaryDto';
import type { MarketSearchResponseDto } from '@/generated/MarketSearchResponseDto';
import type { MarketVersionDto } from '@/generated/MarketVersionDto';
import type { PluginInspectDto } from '@/generated/PluginInspectDto';
import type { InstalledPluginDto } from '@/generated/InstalledPluginDto';

import './PluginMarket.css';

export interface PluginMarketTabProps extends PluginMarketSearchProps {
  market: MarketSearchResponseDto | null;
  packs?: MarketPackSummaryDto[];
  page?: number;
  onPageChange?: (page: number) => void;
  onListVersions?: (pluginId: string) => Promise<MarketVersionDto[]>;
  onPlanInstall?: PluginMarketPacksProps['onPlanInstall'];
  onBatchInstall?: PluginMarketPacksProps['onBatchInstall'];
  onInstall: InstallPlugin;
  profile?: string;
  canManageGrants?: boolean;
  installedPlugins?: readonly InstalledPluginDto[];
  onUpdate: UpdatePlugin;
  onInspect: (spec: string) => Promise<PluginInspectDto | null>;
}

function catalogText(item: MarketPluginSummaryDto, locale: string, t: PluginTranslate) {
  const metadata = item.locales?.[locale] ?? item.locales?.[locale.split('-')[0]];
  function fallback(field: 'name' | 'description') {
    if (item.index_id !== 'agistack-official' && item.index_id !== 'agistack-github') return item[field];
    // The signed online examples share the embedded names but ship different descriptions.
    if (item.index_id === 'agistack-github' && field === 'description') {
      const online = catalogDefault(t, `online.${item.id}.description`, item.description);
      if (online !== item.description) return online;
    }
    return catalogDefault(t, `builtin.${item.id}.${field}`, item[field]);
  }
  const title = [metadata?.title, metadata?.name].find(
    (value): value is string => typeof value === 'string' && !!value.trim(),
  );
  const description = metadata?.description;
  return {
    name: title ?? fallback('name'),
    description: typeof description === 'string' && description.trim() ? description : fallback('description'),
  };
}

export function PluginMarketTab({
  market,
  packs = [],
  profile,
  canManageGrants,
  installedPlugins,
  page = 1,
  onPageChange,
  onListVersions,
  onPlanInstall,
  onBatchInstall,
  onInstall,
  onUpdate,
  onInspect,
  ...search
}: PluginMarketTabProps): React.JSX.Element {
  const { locale, t } = useI18n();
  const searchInput = useRef<HTMLInputElement>(null);
  const detailRef = useRef<HTMLElement>(null);
  const { loading, query, category, kind = 'all', indexId = '', updatesOnly, sort, indexes = [], onIndexIdChange } = search;
  const localIndex = indexes.find(i => i.kind === 'local_dir' && i.enabled);
  const local = indexId === localIndex?.id;
  const onlineIndexes = indexes.filter(i => i.kind !== 'local_dir' && i.enabled);
  const [refreshing, setRefreshing] = useState(false);
  const filtered = !!query.trim() || category !== 'all' || kind !== 'all' || (!local && !!indexId) || updatesOnly;
  const resetSearch = () => {
    search.onQueryChange('');
    search.onCategoryChange('all');
    search.onKindChange?.('all');
    if (!local) onIndexIdChange?.('');
    search.onUpdatesOnlyChange?.(false);
    search.onSortChange('relevance');
    searchInput.current?.focus();
  };
  const [detail, setDetail] = useState<PluginInspectDto | null>(null);
  const [detailMeta, setDetailMeta] = useState<{ iconUrl?: string | null; category?: string } | null>(null);
  const [detailVersions, setDetailVersions] = useState<MarketVersionDto[]>([]);
  const [busyId, setBusyId] = useState<string | null>(null);
  const [pending, setPending] = useState<{
    spec: string;
    report: PluginInspectDto;
    mode: ReviewMode;
  } | null>(null);

  useEffect(() => {
    if (!detail) return;
    const node = detailRef.current;
    if (node) {
      if (typeof node.scrollIntoView === 'function') {
        node.scrollIntoView({ behavior: 'smooth', block: 'nearest' });
      }
      node.focus?.({ preventScroll: true });
    }
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === 'Escape' && !event.defaultPrevented && !event.isComposing) {
        event.preventDefault();
        setDetail(null);
      }
    };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, [detail]);

  const handleInspect = async (
    spec: string,
    mode?: 'install' | 'update',
    item?: MarketPluginSummaryDto,
  ): Promise<void> => {
    setBusyId(spec);
    setPending(null);
    setDetail(null);
    setDetailMeta(null);
    setDetailVersions([]);
    try {
      const report = await onInspect(spec);
      if (report && mode) {
        const action = local && report.installed
          ? report.installed_version === report.version ? 'reinstall' : 'update'
          : mode;
        setPending({ spec, report, mode: action });
      } else if (report) {
        setDetailMeta(item ? { iconUrl: item.icon_url, category: item.category } : null);
        setDetail(report);
        if (local) {
          setDetailVersions(item?.versions ?? []);
        } else if (onListVersions) {
          const versions = await onListVersions(item?.id ?? report.id).catch(() => []);
          setDetailVersions(versions);
        }
      }
    } finally {
      setBusyId(null);
    }
  };

  const totalPages = market ? Math.max(1, Math.ceil(market.total / Math.max(1, market.page_size))) : 1;

  return (
    <div className="plugin-market">
      {localIndex && onIndexIdChange && (
        <div role="group" aria-label={t('plugin.marketSource')}
          style={{ display: 'flex', alignItems: 'center', flexWrap: 'wrap', gap: 6 }}>
          <button type="button" className={local ? 'btn sm primary' : 'btn sm ghost'}
            data-testid="market-source-local" aria-pressed={local}
            onClick={() => onIndexIdChange(localIndex.id)}>
            {t('plugin.localMarket')}
          </button>
          <button type="button" className={local ? 'btn sm ghost' : 'btn sm primary'}
            data-testid="market-source-online" aria-pressed={!local}
            onClick={() => onIndexIdChange('')}>
            {t('plugin.onlineMarket')}
          </button>
          {local && <span style={{ color: 'var(--text-muted)', fontSize: 12 }}>
            {t('plugin.localRefreshHint')}
          </span>}
        </div>
      )}
      <PluginMarketSearch
        {...search}
        inputRef={searchInput}
        categories={market?.categories ?? []}
        indexes={onlineIndexes}
        local={local}
        inspecting={busyId !== null}
        refreshing={refreshing}
        onRefreshIndexes={search.onRefreshIndexes && (async () => {
          setDetail(null);
          setPending(null);
          setRefreshing(true);
          try {
            await search.onRefreshIndexes?.();
          } finally {
            setRefreshing(false);
          }
        })}
      />
      {!local && packs.length > 0 && onPlanInstall && onBatchInstall && !filtered && (
        <PluginMarketPacks
          canManageGrants={canManageGrants}
          packs={packs}
          onPlanInstall={onPlanInstall}
          onBatchInstall={onBatchInstall}
        />
      )}

      {(market?.warnings ?? []).length > 0 && (
        <div className="card" style={{ borderColor: 'var(--border-strong)' }}>
          {market?.warnings.map((w) => (
            <div key={w} title={marketIssueText(t, w) ?? safeMarketText(w)} style={{ fontSize: 12, color: 'var(--text-muted)', overflowWrap: 'anywhere' }}>
              {t('plugin.marketNotice', { warning: marketWarning(t, w) })}
            </div>
          ))}
        </div>
      )}

      {local && market?.total === 0 && !filtered && !refreshing && <LocalMarketEmpty />}

      {pending && (
        <div className="card" data-testid="plugin-install-review-card">
          <div className="card-title">
            {t(`plugin.action.${pending.mode}`)} {pending.report.name} (
            {pending.report.id} v{pending.report.version})
          </div>
          {pending.report.entry_error && <p role="alert" className="host-issue">{t('notice.reviewAction')}</p>}
          <PluginInstallReview
            key={pending.spec}
            spec={pending.spec}
            report={pending.report}
            installedPlugins={installedPlugins}
            profile={profile}
            canManageGrants={canManageGrants}
            mode={pending.mode}
            onInstall={onInstall}
            onUpdate={onUpdate}
            onCancel={() => setPending(null)}
          />
        </div>
      )}

      {market && (!local || market.total > 0 || filtered) && (
        <div className="market-results-heading">
          <Puzzle size={15} aria-hidden />
          <span role="status" aria-busy={loading}>
            {market.total ? t('plugin.marketResults', { count: market.total }) : t(local ? 'plugin.localNoMatch' : 'plugin.noMatches')}
          </span>
          {(filtered || sort !== 'relevance') && (
            <button type="button" className="btn ghost sm" onClick={resetSearch}>
              <RotateCcw size={13} aria-hidden />
              {t('common.reset')}
            </button>
          )}
        </div>
      )}
      <div className="panel-grid" data-testid="plugin-market-grid">
        {(market?.items ?? []).map((item) => {
          const compatState = item.compatibility?.state ?? 'compatible';
          const resolution = item.resolution;
          const resStatus = resolution?.status;
          const upgradeVersion = resolution?.latest_visible_requires_upgrade_version;
          const minRequired = resolution?.min_client_version ?? resolution?.min_host_version;
          const cardBlocked =
            resStatus === 'upgrade_required' ||
            resStatus === 'update_requires_upgrade' ||
            resStatus === 'unsupported_or_unknown';
          const selectedInstallable = item.versions?.find(
            (v) => v.version === resolution?.latest_installable_version,
          );
          const installableTarget =
            !local && resolution?.latest_installable_version && selectedInstallable?.download_url
              ? `${item.id}@${resolution.latest_installable_version}`
              : item.install_spec;
          const desktopUpdater = typeof window !== 'undefined' ? window.agistackDesktop?.updater : undefined;
          const olderLocal = local && item.installed && !item.update_available && item.version !== item.installed_version;
          const { name, description } = catalogText(item, locale, t);
          return (
            <div key={item.id} className="card" style={{ overflowWrap: 'anywhere' }} data-testid={`market-card-${item.id}`}>
              <div className="card-title">
                <span style={{ display: 'inline-flex', alignItems: 'center', gap: 6 }}>
                  <MarketPluginIcon
                    iconUrl={item.icon_url}
                    category={item.category}
                    kind={item.kind}
                    local={local}
                    size={18}
                  />
                  {name}
                </span>
                <span className="pill">{pluginKindLabel(t, item.kind)}</span>
              </div>
              <div style={{ fontSize: 12, color: 'var(--text-muted)', marginBottom: 6 }}>
                {description}
              </div>
              <div
                style={{
                  fontSize: 11,
                  color: 'var(--text-muted)',
                  marginBottom: 8,
                  display: 'flex',
                  gap: 8,
                  flexWrap: 'wrap',
                  alignItems: 'center',
                }}
              >
                {item.author && <span>{t('plugin.marketAuthor', { author: item.author })}</span>}
                <span className="mono">{local ? t('plugin.localMarket') : item.index_id}</span>
                {item.repository?.startsWith('https://') && (
                  <a
                    href={item.repository}
                    target="_blank"
                    rel="noreferrer noopener"
                    style={{ display: 'inline-flex', alignItems: 'center', gap: 3 }}
                  >
                    {t('plugin.catalog.repo')} <ExternalLink size={10} />
                  </a>
                )}
              </div>
              {local && <LocalBuildInfo item={item} />}
              <div style={{ display: 'flex', flexWrap: 'wrap', gap: 6, marginBottom: 10 }}>
                <span className="pill mono">v{item.version}</span>
                <span className="pill">{catalogDefault(t, `category.${item.category}`, item.category)}</span>
                {!local && <span className="pill">
                  <Star size={11} /> {item.stars}
                </span>}
                <span
                  className={
                    compatState === 'compatible'
                      ? 'pill ok'
                      : compatState === 'exempted'
                        ? 'pill'
                        : 'pill err'
                  }
                >
                  {compatibilityLabel(t, compatState)}
                </span>
                {item.installed && (
                  <span className="pill ok">
                    {item.installed_version
                      ? t('plugin.catalog.installedVersion', { version: item.installed_version })
                      : t('plugin.installed')}
                  </span>
                )}
              </div>
              {upgradeVersion && (
                <div
                  style={{
                    fontSize: 12,
                    color: 'var(--text-muted)',
                    marginBottom: 8,
                    display: 'flex',
                    flexWrap: 'wrap',
                    alignItems: 'center',
                    gap: 6,
                  }}
                  data-testid={`market-upgrade-notice-${item.id}`}
                >
                  <span className="pill warn">
                    {minRequired
                      ? t('plugin.marketUpgradeNotice', { version: upgradeVersion, minVersion: minRequired })
                      : t('plugin.marketUpgradeNoticeGeneric', { version: upgradeVersion })}
                  </span>
                  {desktopUpdater ? (
                    <button
                      type="button"
                      className="btn ghost sm"
                      data-testid={`market-client-upgrade-${item.id}`}
                      onClick={() => void desktopUpdater.checkForUpdates()}
                    >
                      {t('plugin.marketUpgradeClientCta')}
                    </button>
                  ) : (
                    <span
                      style={{ fontSize: 11, color: 'var(--text-muted)' }}
                      data-testid={`market-web-upgrade-guidance-${item.id}`}
                    >
                      {minRequired
                        ? t('plugin.webUpgradeGuidance', { minVersion: minRequired })
                        : t('plugin.webUpgradeGuidanceGeneric')}
                    </span>
                  )}
                </div>
              )}
              {resStatus === 'unsupported_or_unknown' && resolution?.reason && (
                <div style={{ fontSize: 12, color: 'var(--text-muted)', marginBottom: 8 }}>
                  {resolution.reason}
                </div>
              )}
              {!item.install_spec ? (
                <span className="pill">{t('plugin.catalog.metadata')} · {item.keywords.join(' / ')}</span>
              ) : (
              <div style={{ display: 'flex', gap: 8, alignItems: 'center', flexWrap: 'wrap', marginTop: 'auto' }}>
                {cardBlocked ? (
                  <button
                    type="button"
                    className="btn sm"
                    data-testid={`market-install-${item.id}`}
                    disabled
                  >
                    {resStatus === 'unsupported_or_unknown'
                      ? t('plugin.marketUnsupported')
                      : minRequired
                        ? t('plugin.marketUpgradeRequired', { minVersion: minRequired })
                        : t('plugin.marketUpgradeNoticeGeneric', { version: upgradeVersion ?? item.version })}
                  </button>
                ) : item.installed && item.update_available ? (
                  <button
                    type="button"
                    className="btn primary sm"
                    data-testid={`market-install-${item.id}`}
                    disabled={busyId !== null || refreshing}
                    onClick={() => void handleInspect(local ? item.install_spec : `${item.id}@${item.version}`, 'update')}
                  >
                    {t('plugin.marketUpdate', { version: item.version })}
                  </button>
                ) : (
                  <button
                    type="button"
                    className={item.installed ? 'btn sm' : 'btn primary sm'}
                    data-testid={`market-install-${item.id}`}
                    disabled={olderLocal || busyId !== null || refreshing}
                    onClick={() => void handleInspect(installableTarget, local && item.installed ? 'update' : 'install')}
                  >
                    {!olderLocal && <Download size={12} />}
                    {t(olderLocal ? 'plugin.olderBuild' : item.installed ? 'plugin.action.reinstall' : 'plugin.action.install')}
                  </button>
                )}
                <button
                  type="button"
                  className="btn ghost sm"
                  disabled={busyId !== null || refreshing}
                  onClick={() => void handleInspect(item.install_spec, undefined, item)}
                >
                  <Eye size={12} />
                  {t('plugin.marketDetails')}
                </button>
              </div>
              )}
            </div>
          );
        })}
      </div>

      {onPageChange && market && totalPages > 1 && (
        <div
          style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center', fontSize: 12 }}
          data-testid="market-pagination"
        >
          <span style={{ color: 'var(--text-muted)' }}>
            {t('plugin.catalog.pagination', { page, pages: totalPages, count: market.total })}
          </span>
          <div style={{ display: 'flex', gap: 6 }}>
            <button
              type="button"
              className="btn sm"
              disabled={page <= 1 || loading}
              onClick={() => onPageChange(page - 1)}
            >
              <ChevronLeft size={12} /> {t('plugin.catalog.prev')}
            </button>
            <button
              type="button"
              className="btn sm"
              disabled={page >= totalPages || loading}
              onClick={() => onPageChange(page + 1)}
            >
              {t('plugin.catalog.next')} <ChevronRight size={12} />
            </button>
          </div>
        </div>
      )}

      {detail && (
        <section
          ref={detailRef}
          tabIndex={-1}
          aria-labelledby="plugin-detail-heading"
          className="card plugin-detail-card"
          data-testid="plugin-detail-card"
        >
          <div className="card-title">
            <h3 id="plugin-detail-heading" className="plugin-detail-title">
              <MarketPluginIcon
                iconUrl={detailMeta?.iconUrl}
                category={detailMeta?.category}
                kind={detail.kind}
                local={local}
                size={20}
              />
              <span>
                {detail.name} ({detail.id} v{detail.version})
              </span>
            </h3>
            <button type="button" className="btn ghost sm" onClick={() => setDetail(null)}>
              {t('common.close')}
            </button>
          </div>
          <div style={{ display: 'flex', flexWrap: 'wrap', gap: 6, marginBottom: 8 }}>
            <PluginPublisher report={detail} />
            <span className="pill">{pluginKindLabel(t, detail.kind)}</span>
            {detail.engine_range && <span className="pill mono">{t('plugin.catalog.engine', { range: detail.engine_range })}</span>}
            {detail.declared_tools.map((name) => (
              <span key={name} className="pill ok mono">
                {t('plugin.ops.tool', { name })}
              </span>
            ))}
            {detail.has_skills && <span className="pill">{t('plugin.ops.skills')}</span>}
            {detail.has_workflows && <span className="pill">{t('plugin.ops.workflows')}</span>}
            {detail.has_rules && <span className="pill">{t('plugin.ops.rules')}</span>}
            {detail.has_ui_assets && <span className="pill ok">{t('plugin.ops.uiAssets')}</span>}
            {detail.declared_routes.length > 0 && (
              <span className="pill mono">{t('plugin.catalog.routes', { count: detail.declared_routes.length })}</span>
            )}
            {detail.permissions_required.length > 0 && (
              <span className="pill mono">{t('plugin.catalog.permissions', { count: detail.permissions_required.length })}</span>
            )}
          </div>
          {(detail.permissions_required.length > 0 || (detail.permissions_optional?.length ?? 0) > 0) && (
            <details style={{ marginBottom: 10, fontSize: 12 }} data-testid="plugin-detail-permissions">
              <summary style={{ cursor: 'pointer', fontWeight: 500 }}>
                {detail.permissions_required.length > 0
                  ? t('plugin.install.requiredPermissions', { count: detail.permissions_required.length })
                  : t('plugin.install.optionalPermissions', { count: detail.permissions_optional?.length ?? 0 })}
              </summary>
              <div style={{ display: 'grid', gap: 6, marginTop: 6 }}>
                {detail.permissions_required.length > 0 && (
                  <ul
                    role="list"
                    style={{
                      display: 'flex',
                      flexWrap: 'wrap',
                      gap: 6,
                      margin: 0,
                      padding: 0,
                      listStyle: 'none',
                    }}
                  >
                    {detail.permissions_required.map((perm) => (
                      <li key={`detail-req-${perm}`}>
                        <code className="pill mono" style={{ whiteSpace: 'normal', overflowWrap: 'anywhere' }}>
                          {perm}
                        </code>
                      </li>
                    ))}
                  </ul>
                )}
                {(detail.permissions_optional?.length ?? 0) > 0 && (
                  <div style={{ display: 'grid', gap: 4 }}>
                    {detail.permissions_required.length > 0 && (
                      <span style={{ color: 'var(--text-muted)', fontWeight: 500 }}>
                        {t('plugin.install.optionalPermissions', { count: detail.permissions_optional?.length ?? 0 })}
                      </span>
                    )}
                    <ul
                      role="list"
                      style={{
                        display: 'flex',
                        flexWrap: 'wrap',
                        gap: 6,
                        margin: 0,
                        padding: 0,
                        listStyle: 'none',
                      }}
                    >
                      {(detail.permissions_optional ?? []).map((perm) => (
                        <li key={`detail-opt-${perm}`}>
                          <code className="pill mono" style={{ whiteSpace: 'normal', overflowWrap: 'anywhere' }}>
                            {perm}
                          </code>
                        </li>
                      ))}
                    </ul>
                  </div>
                )}
              </div>
            </details>
          )}
          {detailVersions.length > 0 && (
            <div style={{ marginBottom: 10 }} data-testid="market-versions-list">
              <div style={{ fontSize: 12, fontWeight: 600, marginBottom: 6 }}>
                {t('plugin.marketVersions', { count: detailVersions.length })}
              </div>
              <div style={{ display: 'flex', flexDirection: 'column', gap: 4 }}>
                {detailVersions.map((ver) => {
                  const marketItem = (market?.items ?? []).find((m) => m.id === detail.id);
                  const vis =
                    ver.visibility ??
                    marketItem?.versions?.find((v) => v.version === ver.version)?.visibility;
                  const verBlocked =
                    vis?.state === 'requires_upgrade' || vis?.state === 'unsupported_or_unknown';
                  const verMin = vis?.min_client_version ?? vis?.min_host_version;
                  return (
                  <div
                    key={ver.version}
                    style={{
                      display: 'flex',
                      justifyContent: 'space-between',
                      alignItems: 'center',
                      gap: 8,
                      fontSize: 12,
                      padding: '4px 8px',
                      background: 'var(--bg-subcard)',
                      borderRadius: 6,
                    }}
                  >
                    <span style={{ display: 'inline-flex', gap: 6, alignItems: 'center', flexWrap: 'wrap' }}>
                      <strong className="mono">v{ver.version}</strong>
                      {ver.prerelease && <span className="pill">{t('plugin.catalog.prerelease')}</span>}
                      {vis && (
                        <span className={vis.state === 'installable' ? 'pill ok' : vis.state === 'requires_upgrade' ? 'pill warn' : 'pill err'}>
                          {t(`plugin.versionState.${vis.state}`)}
                          {vis.state === 'requires_upgrade' && verMin ? ` (>= ${verMin})` : ''}
                        </span>
                      )}
                      {ver.engine_range && <span className="pill mono">{ver.engine_range}</span>}
                      {ver.published_at && (
                        <span style={{ color: 'var(--text-muted)' }}>{ver.published_at.slice(0, 10)}</span>
                      )}
                      {ver.signer_key_id && (
                        <span className="mono" style={{ fontSize: 11, color: 'var(--text-muted)' }}>
                          {t('plugin.catalog.key', { id: ver.signer_key_id.slice(0, 12) })}
                        </span>
                      )}
                    </span>
                    <button
                      type="button"
                      className="btn sm"
                      data-testid={`market-version-action-${ver.version}`}
                      disabled={
                        busyId !== null ||
                        (local && !ver.install_spec) ||
                        (!local && detail.installed && detail.installed_version === ver.version) ||
                        verBlocked
                      }
                      onClick={() => {
                        const spec = local
                          ? ver.install_spec
                          : ver.download_url
                            ? `${detail.id}@${ver.version}`
                            : detail.id;
                        if (spec) void handleInspect(spec, detail.installed ? 'update' : 'install');
                      }}
                    >
                      {verBlocked
                        ? vis?.state === 'requires_upgrade' && verMin
                          ? t('plugin.marketUpgradeRequired', { minVersion: verMin })
                          : t('plugin.marketUnsupported')
                        : local && !ver.install_spec ? t('plugin.olderBuild')
                        : local && detail.installed_version === ver.version ? t('plugin.action.reinstall')
                        : !local && detail.installed && detail.installed_version === ver.version ? t('plugin.installed')
                        : t(detail.installed ? 'plugin.marketSwitch' : 'plugin.marketInstall', { version: ver.version })}
                    </button>
                  </div>
                  );
                })}
              </div>
            </div>
          )}
          {detail.readme_markdown && (
            <pre className="mono plugin-detail-readme">
              {detail.readme_markdown}
            </pre>
          )}
        </section>
      )}
    </div>
  );
}
