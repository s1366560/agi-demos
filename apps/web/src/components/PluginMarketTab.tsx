import React, { useState } from 'react';
import { Download, Eye, RefreshCw, Search, ShieldAlert, Star } from 'lucide-react';

import type { MarketPluginSummaryDto } from '@/generated/MarketPluginSummaryDto';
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
  onInstall: (spec: string, allowIncompatible?: boolean) => Promise<void>;
  onUpdate: (pluginId: string) => Promise<void>;
  onInspect: (spec: string) => Promise<PluginInspectDto | null>;
}

export function PluginMarketTab({
  market,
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
  const [riskPending, setRiskPending] = useState<MarketPluginSummaryDto | null>(null);

  const handleInspect = async (spec: string): Promise<void> => {
    setBusyId(spec);
    try {
      const res = await onInspect(spec);
      setDetail(res);
    } finally {
      setBusyId(null);
    }
  };

  const handleInstallClick = async (item: MarketPluginSummaryDto): Promise<void> => {
    if (item.compatibility?.state === 'incompatible') {
      setRiskPending(item);
      return;
    }
    setBusyId(item.id);
    try {
      await onInstall(item.install_spec, false);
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

      {riskPending && (
        <div className="card" data-testid="compat-risk-confirm">
          <div className="card-title">
            <span style={{ display: 'inline-flex', alignItems: 'center', gap: 6 }}>
              <ShieldAlert size={15} />
              Incompatible Plugin Version ({riskPending.id} v{riskPending.version})
            </span>
          </div>
          <p style={{ fontSize: 12, color: 'var(--text-muted)', margin: '4px 0 10px' }}>
            {riskPending.compatibility?.reason ?? 'Engine version mismatch.'} Installing grants an
            explicit per-profile compatibility exemption.
          </p>
          <div style={{ display: 'flex', gap: 8 }}>
            <button
              type="button"
              className="btn primary sm"
              onClick={() => {
                const target = riskPending;
                setRiskPending(null);
                void onInstall(target.install_spec, true);
              }}
            >
              Accept Risk &amp; Install
            </button>
            <button type="button" className="btn ghost sm" onClick={() => setRiskPending(null)}>
              Cancel
            </button>
          </div>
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
                    disabled={busyId === item.id}
                    onClick={() => void onUpdate(item.id)}
                  >
                    Update
                  </button>
                ) : (
                  <button
                    type="button"
                    className={item.installed ? 'btn sm' : 'btn primary sm'}
                    disabled={busyId === item.id}
                    onClick={() => void handleInstallClick(item)}
                  >
                    <Download size={12} />
                    {item.installed ? 'Reinstall' : 'Install'}
                  </button>
                )}
                <button
                  type="button"
                  className="btn ghost sm"
                  disabled={busyId === item.install_spec}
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
