import React, { useState } from 'react';
import { Download, Eye, RefreshCw, Search, Star } from 'lucide-react';

import { PluginInstallReview, PluginPublisher, type InstallPlugin } from './PluginInstallReview';
import type { MarketSearchResponseDto } from '@/generated/MarketSearchResponseDto';
import type { PluginInspectDto } from '@/generated/PluginInspectDto';

export interface PluginMarketTabProps {
  market: MarketSearchResponseDto | null;
  loading: boolean;
  query: string;
  category: string;
  sort: string;
  onQueryChange: (q: string) => void;
  onCategoryChange: (cat: string) => void;
  onSortChange: (sort: string) => void;
  onSearch: () => void;
  onInstall: InstallPlugin;
  profile?: string;
  onUpdate: (pluginId: string) => Promise<void>;
  onInspect: (spec: string) => Promise<PluginInspectDto | null>;
}

export function PluginMarketTab({
  market,
  profile,
  loading,
  query,
  category,
  sort,
  onQueryChange,
  onCategoryChange,
  onSortChange,
  onSearch,
  onInstall,
  onUpdate,
  onInspect,
}: PluginMarketTabProps): React.JSX.Element {
  const [detail, setDetail] = useState<PluginInspectDto | null>(null);
  const [busyId, setBusyId] = useState<string | null>(null);
  const [pending, setPending] = useState<{ spec: string; report: PluginInspectDto } | null>(null);

  const handleInspect = async (spec: string, install = false): Promise<void> => {
    setBusyId(spec);
    setPending(null);
    setDetail(null);
    try {
      const report = await onInspect(spec);
      if (report && install) setPending({ spec, report });
      else setDetail(report);
    } finally {
      setBusyId(null);
    }
  };

  return (
    <div style={{ display: 'flex', flexDirection: 'column', gap: 14 }}>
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
          style={{ width: 150 }}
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
        <select
          aria-label="Sort plugins"
          className="text-input"
          style={{ width: 140 }}
          value={sort}
          onChange={(e) => onSortChange(e.target.value)}
        >
          <option value="relevance">Relevance</option>
          <option value="stars">Stars</option>
          <option value="forks">Forks</option>
          <option value="updated">Updated</option>
          <option value="name">Name</option>
        </select>
        <button type="button" className="btn" disabled={loading} onClick={onSearch}>
          <RefreshCw size={13} />
          {loading ? 'Searching...' : 'Search'}
        </button>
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
        <div className="card">
          <div className="card-title">
            Install {pending.report.name} ({pending.report.id} v{pending.report.version})
          </div>
          {pending.report.entry_error && <p role="alert">{pending.report.entry_error}</p>}
          <PluginInstallReview
            spec={pending.spec}
            report={pending.report}
            profile={profile}
            onInstall={onInstall}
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
                <span>{item.name}</span>
                <span className="pill">{item.kind}</span>
              </div>
              <div style={{ fontSize: 12, color: 'var(--text-muted)', marginBottom: 8 }}>
                {item.description}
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
              <div style={{ display: 'flex', gap: 8, alignItems: 'center' }}>
                {item.installed && item.update_available ? (
                  <button
                    type="button"
                    className="btn primary sm"
                    disabled={busyId !== null}
                    onClick={() => void onUpdate(item.id)}
                  >
                    Update
                  </button>
                ) : (
                  <button
                    type="button"
                    className={item.installed ? 'btn sm' : 'btn primary sm'}
                    disabled={busyId !== null}
                    onClick={() => void handleInspect(item.install_spec, true)}
                  >
                    <Download size={12} />
                    {item.installed ? 'Reinstall' : 'Install'}
                  </button>
                )}
                <button
                  type="button"
                  className="btn ghost sm"
                  disabled={busyId !== null}
                  onClick={() => void handleInspect(item.install_spec)}
                >
                  <Eye size={12} />
                  Details
                </button>
              </div>
            </div>
          );
        })}
      </div>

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
