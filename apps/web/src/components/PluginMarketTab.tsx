import React, { useState } from 'react';
import { ChevronLeft, ChevronRight, Download, ExternalLink, Eye, RefreshCw, Search, Star } from 'lucide-react';

import { LocalBuildInfo, LocalMarketEmpty } from './LocalMarketInfo';
import {
  PluginInstallReview,
  PluginPublisher,
  type InstallPlugin,
  type ReviewMode,
  type UpdatePlugin,
} from './PluginInstallReview';
import { PluginMarketPacks, type PluginMarketPacksProps } from './PluginMarketPacks';
import { useI18n } from '@/i18n/localeRuntime';
import type { MarketIndexConfigDto } from '@/generated/MarketIndexConfigDto';
import type { MarketPackSummaryDto } from '@/generated/MarketPackSummaryDto';
import type { MarketPluginSummaryDto } from '@/generated/MarketPluginSummaryDto';
import type { MarketSearchResponseDto } from '@/generated/MarketSearchResponseDto';
import type { MarketVersionDto } from '@/generated/MarketVersionDto';
import type { PluginInspectDto } from '@/generated/PluginInspectDto';

export interface PluginMarketTabProps {
  market: MarketSearchResponseDto | null;
  indexes?: MarketIndexConfigDto[];
  packs?: MarketPackSummaryDto[];
  loading: boolean;
  query: string;
  category: string;
  kind?: string;
  indexId?: string;
  updatesOnly?: boolean;
  page?: number;
  sort: string;
  onQueryChange: (q: string) => void;
  onCategoryChange: (cat: string) => void;
  onKindChange?: (kind: string) => void;
  onIndexIdChange?: (indexId: string) => void;
  onUpdatesOnlyChange?: (updatesOnly: boolean) => void;
  onPageChange?: (page: number) => void;
  onSortChange: (sort: string) => void;
  onSearch: () => void;
  onRefreshIndexes?: () => Promise<void>;
  onListVersions?: (pluginId: string) => Promise<MarketVersionDto[]>;
  onPlanInstall?: PluginMarketPacksProps['onPlanInstall'];
  onBatchInstall?: PluginMarketPacksProps['onBatchInstall'];
  onInstall: InstallPlugin;
  profile?: string;
  onUpdate: UpdatePlugin;
  onInspect: (spec: string) => Promise<PluginInspectDto | null>;
}

function isSafeIconUrl(url: string | null | undefined, local: boolean): boolean {
  if (!url) return false;
  return (!local && url.startsWith('https://')) || url.startsWith('data:image/svg+xml;base64,');
}

export function PluginMarketTab({
  market,
  indexes = [],
  packs = [],
  profile,
  loading,
  query,
  category,
  kind = 'all',
  indexId = '',
  updatesOnly = false,
  page = 1,
  sort,
  onQueryChange,
  onCategoryChange,
  onKindChange,
  onIndexIdChange,
  onUpdatesOnlyChange,
  onPageChange,
  onSortChange,
  onSearch,
  onRefreshIndexes,
  onListVersions,
  onPlanInstall,
  onBatchInstall,
  onInstall,
  onUpdate,
  onInspect,
}: PluginMarketTabProps): React.JSX.Element {
  const { t } = useI18n();
  const localIndex = indexes.find(i => i.kind === 'local_dir' && i.enabled);
  const local = indexId === localIndex?.id;
  const onlineIndexes = indexes.filter(i => i.kind !== 'local_dir' && i.enabled);
  const filtered = !!query.trim() || category !== 'all' || kind !== 'all' || updatesOnly;
  const [detail, setDetail] = useState<PluginInspectDto | null>(null);
  const [detailVersions, setDetailVersions] = useState<MarketVersionDto[]>([]);
  const [busyId, setBusyId] = useState<string | null>(null);
  const [refreshing, setRefreshing] = useState(false);
  const [pending, setPending] = useState<{
    spec: string;
    report: PluginInspectDto;
    mode: ReviewMode;
  } | null>(null);

  const handleInspect = async (
    spec: string,
    mode?: 'install' | 'update',
    item?: MarketPluginSummaryDto,
  ): Promise<void> => {
    setBusyId(spec);
    setPending(null);
    setDetail(null);
    setDetailVersions([]);
    try {
      const report = await onInspect(spec);
      if (report && mode) {
        const action = local && report.installed
          ? report.installed_version === report.version ? 'reinstall' : 'update'
          : mode;
        setPending({ spec, report, mode: action });
      } else if (report) {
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
    <div style={{ display: 'flex', flexDirection: 'column', gap: 14 }}>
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
      {!local && packs.length > 0 && onPlanInstall && onBatchInstall && !query.trim() && (
        <PluginMarketPacks
          packs={packs}
          onPlanInstall={onPlanInstall}
          onBatchInstall={onBatchInstall}
        />
      )}
      <div
        className="card"
        style={{ flexDirection: 'row', flexWrap: 'wrap', gap: 8, alignItems: 'center' }}
      >
        <div style={{ display: 'flex', alignItems: 'center', gap: 6, flex: '1 1 220px', minWidth: 0 }}>
          <Search size={14} style={{ color: 'var(--text-muted)' }} />
          <input
            aria-label={t('plugin.marketSearch')}
            className="text-input"
            style={{ flex: 1, minWidth: 0 }}
            placeholder={t('plugin.marketSearch')}
            value={query}
            onChange={(e) => onQueryChange(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === 'Enter') onSearch();
            }}
          />
        </div>
        <select
          aria-label={t('plugin.marketCategory')}
          className="text-input"
          style={{ width: 140 }}
          value={category}
          onChange={(e) => onCategoryChange(e.target.value)}
        >
          <option value="all">{t('plugin.marketAllCategories')}</option>
          {(market?.categories ?? []).map((cat) => (
            <option key={cat} value={cat}>
              {cat}
            </option>
          ))}
        </select>
        {onKindChange && (
          <select
            aria-label={t('plugin.marketKind')}
            className="text-input"
            style={{ width: 135 }}
            value={kind}
            onChange={(e) => onKindChange(e.target.value)}
          >
            <option value="all">{t('plugin.marketAllKinds')}</option>
            <option value="wasm_js">WASM / JS</option>
            <option value="wasm_module">Compiled WASM</option>
            <option value="mcp">MCP</option>
            <option value="declarative">{t('plugin.marketDeclarative')}</option>
          </select>
        )}
        {!local && onIndexIdChange && onlineIndexes.length > 1 && (
          <select
            aria-label="Filter market index"
            className="text-input"
            style={{ width: 150 }}
            value={indexId}
            onChange={(e) => onIndexIdChange(e.target.value)}
          >
            <option value="">All indexes</option>
            {onlineIndexes.map((idx) => (
              <option key={idx.id} value={idx.id}>
                {idx.name}
              </option>
            ))}
          </select>
        )}
        <select
          aria-label={t('plugin.marketSort')}
          className="text-input"
          style={{ width: 130 }}
          value={sort}
          onChange={(e) => onSortChange(e.target.value)}
        >
          <option value="relevance">{t('plugin.marketRelevance')}</option>
          {!local && <option value="stars">Stars</option>}
          {!local && <option value="forks">Forks</option>}
          <option value="updated">{t('plugin.marketUpdated')}</option>
          <option value="name">{t('plugin.marketName')}</option>
        </select>
        {onUpdatesOnlyChange && (
          <label style={{ display: 'inline-flex', alignItems: 'center', gap: 4, fontSize: 12 }}>
            <input
              type="checkbox"
              checked={updatesOnly}
              onChange={(e) => onUpdatesOnlyChange(e.target.checked)}
            />
            {t('plugin.marketUpdatesOnly')}
          </label>
        )}
        <button type="button" className="btn" disabled={loading || refreshing} onClick={onSearch}>
          <Search size={13} />
          {loading ? t('common.loading') : t('common.search')}
        </button>
        {onRefreshIndexes && (
          <button
            type="button"
            className={local ? 'btn primary' : 'btn ghost'}
            data-testid={local ? 'local-market-refresh' : undefined}
            disabled={refreshing || loading || busyId !== null}
            onClick={() => {
              setDetail(null);
              setPending(null);
              setRefreshing(true);
              void onRefreshIndexes().finally(() => setRefreshing(false));
            }}
          >
            <RefreshCw size={13} />
            {refreshing ? t('common.loading') : t(local ? 'plugin.localRefresh' : 'plugin.marketSync')}
          </button>
        )}
      </div>

      {(market?.warnings ?? []).length > 0 && (
        <div className="card" style={{ borderColor: 'var(--border-strong)' }}>
          {market?.warnings.map((w) => (
            <div key={w} style={{ fontSize: 12, color: 'var(--text-muted)' }}>
              {t('plugin.marketNotice', { warning: w })}
            </div>
          ))}
        </div>
      )}

      {local && market?.total === 0 && !refreshing && (
        filtered ? <div role="status">{t('plugin.localNoMatch')}</div> : <LocalMarketEmpty />
      )}

      {pending && (
        <div className="card" data-testid="plugin-install-review-card">
          <div className="card-title">
            {t(`plugin.action.${pending.mode}`)} {pending.report.name} (
            {pending.report.id} v{pending.report.version})
          </div>
          {pending.report.entry_error && <p role="alert">{pending.report.entry_error}</p>}
          <PluginInstallReview
            key={pending.spec}
            spec={pending.spec}
            report={pending.report}
            profile={profile}
            mode={pending.mode}
            onInstall={onInstall}
            onUpdate={onUpdate}
            onCancel={() => setPending(null)}
          />
        </div>
      )}

      <div className="panel-grid" data-testid="plugin-market-grid">
        {(market?.items ?? []).map((item) => {
          const compatState = item.compatibility?.state ?? 'compatible';
          const olderLocal = local && item.installed && !item.update_available && item.version !== item.installed_version;
          return (
            <div key={item.id} className="card" style={{ overflowWrap: 'anywhere' }} data-testid={`market-card-${item.id}`}>
              <div className="card-title">
                <span style={{ display: 'inline-flex', alignItems: 'center', gap: 6 }}>
                  {isSafeIconUrl(item.icon_url, local) && (
                    <img
                      src={item.icon_url ?? ''}
                      alt=""
                      width={18}
                      height={18}
                      style={{ borderRadius: 4, objectFit: 'contain' }}
                    />
                  )}
                  {item.name}
                </span>
                <span className="pill">{item.kind}</span>
              </div>
              <div style={{ fontSize: 12, color: 'var(--text-muted)', marginBottom: 6 }}>
                {item.description}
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
                    Repo <ExternalLink size={10} />
                  </a>
                )}
              </div>
              {local && <LocalBuildInfo item={item} />}
              <div style={{ display: 'flex', flexWrap: 'wrap', gap: 6, marginBottom: 10 }}>
                <span className="pill mono">v{item.version}</span>
                <span className="pill">{item.category}</span>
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
                  {t(`plugin.compat.${compatState}`)}
                </span>
                {item.installed && (
                  <span className="pill ok">{t('plugin.installed')} v{item.installed_version}</span>
                )}
              </div>
              {!item.install_spec ? (
                <span className="pill">Metadata only · {item.keywords.join(' / ')}</span>
              ) : (
              <div style={{ display: 'flex', gap: 8, alignItems: 'center', flexWrap: 'wrap', marginTop: 'auto' }}>
                {item.installed && item.update_available ? (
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
                    onClick={() => void handleInspect(item.install_spec, local && item.installed ? 'update' : 'install')}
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
            Showing page {page} of {totalPages} ({market.total} plugins)
          </span>
          <div style={{ display: 'flex', gap: 6 }}>
            <button
              type="button"
              className="btn sm"
              disabled={page <= 1 || loading}
              onClick={() => onPageChange(page - 1)}
            >
              <ChevronLeft size={12} /> Prev
            </button>
            <button
              type="button"
              className="btn sm"
              disabled={page >= totalPages || loading}
              onClick={() => onPageChange(page + 1)}
            >
              Next <ChevronRight size={12} />
            </button>
          </div>
        </div>
      )}

      {detail && (
        <div className="card" data-testid="plugin-detail-card">
          <div className="card-title">
            <span>
              {detail.name} ({detail.id} v{detail.version})
            </span>
            <button type="button" className="btn ghost sm" onClick={() => setDetail(null)}>
              {t('common.close')}
            </button>
          </div>
          <div style={{ display: 'flex', flexWrap: 'wrap', gap: 6, marginBottom: 8 }}>
            <PluginPublisher report={detail} />
            <span className="pill">{detail.kind}</span>
            {detail.engine_range && <span className="pill mono">engine {detail.engine_range}</span>}
            {detail.declared_tools.map((t) => (
              <span key={t} className="pill ok mono">
                tool:{t}
              </span>
            ))}
            {detail.has_skills && <span className="pill">skills</span>}
            {detail.has_workflows && <span className="pill">workflows</span>}
            {detail.has_rules && <span className="pill">rules</span>}
            {detail.has_ui_assets && <span className="pill ok">ui assets</span>}
            {detail.declared_routes.length > 0 && (
              <span className="pill mono">{detail.declared_routes.length} routes</span>
            )}
            {detail.permissions_required.length > 0 && (
              <span className="pill mono">{detail.permissions_required.length} perms</span>
            )}
          </div>
          {detailVersions.length > 0 && (
            <div style={{ marginBottom: 10 }} data-testid="market-versions-list">
              <div style={{ fontSize: 12, fontWeight: 600, marginBottom: 6 }}>
                {t('plugin.marketVersions', { count: detailVersions.length })}
              </div>
              <div style={{ display: 'flex', flexDirection: 'column', gap: 4 }}>
                {detailVersions.map((ver) => (
                  <div
                    key={ver.version}
                    style={{
                      display: 'flex',
                      justifyContent: 'space-between',
                      alignItems: 'center',
                      gap: 8,
                      fontSize: 12,
                      padding: '4px 8px',
                      background: 'var(--bg-subtle)',
                      borderRadius: 6,
                    }}
                  >
                    <span style={{ display: 'inline-flex', gap: 6, alignItems: 'center', flexWrap: 'wrap' }}>
                      <strong className="mono">v{ver.version}</strong>
                      {ver.prerelease && <span className="pill">prerelease</span>}
                      {ver.engine_range && <span className="pill mono">{ver.engine_range}</span>}
                      {ver.published_at && (
                        <span style={{ color: 'var(--text-muted)' }}>{ver.published_at.slice(0, 10)}</span>
                      )}
                      {ver.signer_key_id && (
                        <span className="mono" style={{ fontSize: 11, color: 'var(--text-muted)' }}>
                          key:{ver.signer_key_id.slice(0, 12)}
                        </span>
                      )}
                    </span>
                    <button
                      type="button"
                      className="btn sm"
                      disabled={busyId !== null || (local && !ver.install_spec)}
                      onClick={() => {
                        const spec = local ? ver.install_spec : `${detail.id}@${ver.version}`;
                        if (spec) void handleInspect(spec, detail.installed ? 'update' : 'install');
                      }}
                    >
                      {local && !ver.install_spec ? t('plugin.olderBuild')
                        : local && detail.installed_version === ver.version ? t('plugin.action.reinstall')
                        : t(detail.installed ? 'plugin.marketSwitch' : 'plugin.marketInstall', { version: ver.version })}
                    </button>
                  </div>
                ))}
              </div>
            </div>
          )}
          {detail.readme_markdown && (
            <pre
              className="mono"
              style={{
                whiteSpace: 'pre-wrap',
                fontSize: 12,
                padding: 10,
                background: 'var(--bg-subtle)',
                borderRadius: 8,
                maxHeight: 240,
                overflow: 'auto',
              }}
            >
              {detail.readme_markdown}
            </pre>
          )}
        </div>
      )}
    </div>
  );
}
