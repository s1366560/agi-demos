import React, { useState } from 'react';
import { ChevronLeft, ChevronRight, Download, ExternalLink, Eye, RefreshCw, Search, Star } from 'lucide-react';

import {
  PluginInstallReview,
  PluginPublisher,
  type InstallPlugin,
  type UpdatePlugin,
} from './PluginInstallReview';
import { PluginMarketPacks, type PluginMarketPacksProps } from './PluginMarketPacks';
import type { MarketIndexConfigDto } from '@/generated/MarketIndexConfigDto';
import type { MarketPackSummaryDto } from '@/generated/MarketPackSummaryDto';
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

function isSafeIconUrl(url: string | null | undefined): boolean {
  if (!url) return false;
  return url.startsWith('https://') || url.startsWith('data:image/svg+xml;base64,');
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
  const [detail, setDetail] = useState<PluginInspectDto | null>(null);
  const [detailVersions, setDetailVersions] = useState<MarketVersionDto[]>([]);
  const [busyId, setBusyId] = useState<string | null>(null);
  const [refreshing, setRefreshing] = useState(false);
  const [pending, setPending] = useState<{
    spec: string;
    report: PluginInspectDto;
    mode: 'install' | 'update';
  } | null>(null);

  const handleInspect = async (
    spec: string,
    mode?: 'install' | 'update',
    pluginIdForVersions?: string,
  ): Promise<void> => {
    setBusyId(spec);
    setPending(null);
    setDetail(null);
    setDetailVersions([]);
    try {
      const report = await onInspect(spec);
      if (report && mode) {
        setPending({ spec, report, mode });
      } else if (report) {
        setDetail(report);
        if (onListVersions) {
          const versions = await onListVersions(pluginIdForVersions ?? report.id).catch(() => []);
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
      {packs.length > 0 && onPlanInstall && onBatchInstall && !query.trim() && (
        <PluginMarketPacks
          packs={packs}
          onPlanInstall={onPlanInstall}
          onBatchInstall={onBatchInstall}
        />
      )}
      <div
        className="card"
        style={{ display: 'flex', flexWrap: 'wrap', gap: 8, alignItems: 'center' }}
      >
        <div style={{ display: 'flex', alignItems: 'center', gap: 6, flex: '1 1 220px' }}>
          <Search size={14} style={{ color: 'var(--text-muted)' }} />
          <input
            aria-label="Search plugin market"
            className="text-input"
            style={{ flex: 1 }}
            placeholder="Search plugins (supports keywords & CJK)..."
            value={query}
            onChange={(e) => onQueryChange(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === 'Enter') onSearch();
            }}
          />
        </div>
        <select
          aria-label="Filter category"
          className="text-input"
          style={{ width: 140 }}
          value={category}
          onChange={(e) => onCategoryChange(e.target.value)}
        >
          <option value="all">All categories</option>
          {(market?.categories ?? []).map((cat) => (
            <option key={cat} value={cat}>
              {cat}
            </option>
          ))}
        </select>
        {onKindChange && (
          <select
            aria-label="Filter plugin kind"
            className="text-input"
            style={{ width: 135 }}
            value={kind}
            onChange={(e) => onKindChange(e.target.value)}
          >
            <option value="all">All kinds</option>
            <option value="wasm_js">WASM / JS</option>
            <option value="wasm_module">Compiled WASM</option>
            <option value="mcp">MCP</option>
            <option value="declarative">Declarative</option>
          </select>
        )}
        {onIndexIdChange && indexes.length > 1 && (
          <select
            aria-label="Filter market index"
            className="text-input"
            style={{ width: 150 }}
            value={indexId}
            onChange={(e) => onIndexIdChange(e.target.value)}
          >
            <option value="">All indexes</option>
            {indexes
              .filter((i) => i.enabled)
              .map((idx) => (
                <option key={idx.id} value={idx.id}>
                  {idx.name}
                </option>
              ))}
          </select>
        )}
        <select
          aria-label="Sort plugins"
          className="text-input"
          style={{ width: 130 }}
          value={sort}
          onChange={(e) => onSortChange(e.target.value)}
        >
          <option value="relevance">Relevance</option>
          <option value="stars">Stars</option>
          <option value="forks">Forks</option>
          <option value="updated">Updated</option>
          <option value="name">Name</option>
        </select>
        {onUpdatesOnlyChange && (
          <label style={{ display: 'inline-flex', alignItems: 'center', gap: 4, fontSize: 12 }}>
            <input
              type="checkbox"
              checked={updatesOnly}
              onChange={(e) => onUpdatesOnlyChange(e.target.checked)}
            />
            Updates only
          </label>
        )}
        <button type="button" className="btn" disabled={loading} onClick={onSearch}>
          <RefreshCw size={13} />
          {loading ? 'Searching...' : 'Search'}
        </button>
        {onRefreshIndexes && (
          <button
            type="button"
            className="btn ghost"
            disabled={refreshing || loading}
            onClick={() => {
              setRefreshing(true);
              void onRefreshIndexes().finally(() => setRefreshing(false));
            }}
          >
            <RefreshCw size={13} />
            {refreshing ? 'Syncing...' : 'Sync Indexes'}
          </button>
        )}
      </div>

      {(market?.warnings ?? []).length > 0 && (
        <div className="card" style={{ borderColor: 'var(--border-strong)' }}>
          {market?.warnings.map((w) => (
            <div key={w} style={{ fontSize: 12, color: 'var(--text-muted)' }}>
              Index notice: {w}
            </div>
          ))}
        </div>
      )}

      {pending && (
        <div className="card" data-testid="plugin-install-review-card">
          <div className="card-title">
            {pending.mode === 'update' ? 'Update' : 'Install'} {pending.report.name} (
            {pending.report.id} v{pending.report.version})
          </div>
          {pending.report.entry_error && <p role="alert">{pending.report.entry_error}</p>}
          <PluginInstallReview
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
          return (
            <div key={item.id} className="card" data-testid={`market-card-${item.id}`}>
              <div className="card-title">
                <span style={{ display: 'inline-flex', alignItems: 'center', gap: 6 }}>
                  {isSafeIconUrl(item.icon_url) && (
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
                <span>by {item.author}</span>
                <span className="mono">{item.index_id}</span>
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
              <div style={{ display: 'flex', flexWrap: 'wrap', gap: 6, marginBottom: 10 }}>
                <span className="pill mono">v{item.version}</span>
                <span className="pill">{item.category}</span>
                <span className="pill">
                  <Star size={11} /> {item.stars}
                </span>
                <span
                  className={
                    compatState === 'compatible'
                      ? 'pill ok'
                      : compatState === 'exempted'
                        ? 'pill'
                        : 'pill err'
                  }
                >
                  {compatState}
                </span>
                {item.installed && (
                  <span className="pill ok">installed v{item.installed_version}</span>
                )}
              </div>
              {!item.install_spec ? (
                <span className="pill">Metadata only · {item.keywords.join(' / ')}</span>
              ) : (
              <div style={{ display: 'flex', gap: 8, alignItems: 'center' }}>
                {item.installed && item.update_available ? (
                  <button
                    type="button"
                    className="btn primary sm"
                    disabled={busyId !== null}
                    onClick={() => void handleInspect(`${item.id}@${item.version}`, 'update')}
                  >
                    Update to v{item.version}
                  </button>
                ) : (
                  <button
                    type="button"
                    className={item.installed ? 'btn sm' : 'btn primary sm'}
                    disabled={busyId !== null}
                    onClick={() => void handleInspect(item.install_spec, 'install')}
                  >
                    <Download size={12} />
                    {item.installed ? 'Reinstall' : 'Install'}
                  </button>
                )}
                <button
                  type="button"
                  className="btn ghost sm"
                  disabled={busyId !== null}
                  onClick={() => void handleInspect(item.install_spec, undefined, item.id)}
                >
                  <Eye size={12} />
                  Details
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
              Close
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
                Available Versions ({detailVersions.length})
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
                      disabled={busyId !== null}
                      onClick={() =>
                        void handleInspect(
                          `${detail.id}@${ver.version}`,
                          detail.installed ? 'update' : 'install',
                        )
                      }
                    >
                      {detail.installed ? `Switch to v${ver.version}` : `Install v${ver.version}`}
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
