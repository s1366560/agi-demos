import {
  ArrowDownWideNarrow, Boxes, ChevronDown, CornerDownLeft, Database,
  LayoutGrid, LoaderCircle, RefreshCw, Search, X, type LucideIcon,
} from 'lucide-react';

import { marketIndexName } from './pluginLabels';
import { catalogDefault } from '@/i18n/dictionaries/pluginMarket';
import type { MarketIndexConfigDto } from '@/generated/MarketIndexConfigDto';
import { useI18n } from '@/i18n/localeRuntime';

export interface PluginMarketSearchProps {
  indexes?: MarketIndexConfigDto[];
  loading: boolean;
  query: string;
  category: string;
  kind?: string;
  indexId?: string;
  updatesOnly?: boolean;
  sort: string;
  onQueryChange: (q: string) => void;
  onCategoryChange: (cat: string) => void;
  onKindChange?: (kind: string) => void;
  onIndexIdChange?: (indexId: string) => void;
  onUpdatesOnlyChange?: (updatesOnly: boolean) => void;
  onSortChange: (sort: string) => void;
  onSearch: () => void;
  onRefreshIndexes?: () => Promise<void>;
}

function MarketSelect({ icon: Icon, label, value, title, onChange, children }: {
  icon: LucideIcon;
  label: string;
  value: string;
  title?: string;
  onChange: (value: string) => void;
  children: React.ReactNode;
}): React.JSX.Element {
  return (
    <label className="market-select">
      <Icon size={15} aria-hidden />
      <select
        className="select-input"
        aria-label={label}
        title={title}
        value={value}
        onChange={(event) => onChange(event.target.value)}
      >
        {children}
      </select>
      <ChevronDown size={14} aria-hidden />
    </label>
  );
}

export function PluginMarketSearch({
  inputRef, categories, indexes = [], local, inspecting, refreshing, loading,
  query, category, kind = 'all', indexId = '',
  updatesOnly = false, sort, onQueryChange, onCategoryChange, onKindChange,
  onIndexIdChange, onUpdatesOnlyChange, onSortChange, onSearch, onRefreshIndexes,
}: PluginMarketSearchProps & {
  categories: string[];
  local: boolean;
  inspecting: boolean;
  refreshing: boolean;
  inputRef: React.RefObject<HTMLInputElement | null>;
}): React.JSX.Element {
  const { t } = useI18n();
  const selectedIndex = indexes.find((idx) => idx.id === indexId);
  const categoryLabel = (cat: string) => catalogDefault(t, `category.${cat}`, cat);

  return (
    <form
      className="market-search"
      role="search"
      aria-label={t('plugin.market')}
      onSubmit={(event) => {
        event.preventDefault();
        if (!loading && !refreshing) onSearch();
      }}
    >
      <fieldset disabled={local && refreshing}>
        <div className="market-query">
          <Search size={19} aria-hidden />
          <input
            ref={inputRef}
            type="search"
            aria-label={t('plugin.marketSearch')}
            placeholder={t('plugin.marketPlaceholder')}
            value={query}
            onChange={(event) => onQueryChange(event.target.value)}
          />
          {query && (
            <button
              type="button"
              className="btn ghost icon-only sm"
              aria-label={t('plugin.clearSearch')}
              onClick={() => {
                onQueryChange('');
                inputRef.current?.focus();
              }}
            >
              <X size={15} aria-hidden />
            </button>
          )}
          <button
            type="submit"
            className="btn primary"
            disabled={loading || refreshing}
            aria-label={loading ? t('plugin.searching') : undefined}
          >
            {t('common.search')}
            {loading ? <LoaderCircle size={14} aria-hidden /> : <CornerDownLeft size={14} aria-hidden />}
          </button>
        </div>

        <div className="market-filters">
          <div className="market-selects">
            <MarketSelect
              icon={LayoutGrid} label={t('plugin.marketCategory')} value={category}
              title={category === 'all' ? undefined : categoryLabel(category)} onChange={onCategoryChange}
            >
              <option value="all">{t('plugin.marketAllCategories')}</option>
              {category !== 'all' && !categories.includes(category) && <option value={category}>{categoryLabel(category)}</option>}
              {categories.map((cat) => <option key={cat} value={cat}>{categoryLabel(cat)}</option>)}
            </MarketSelect>
            {onKindChange && (
              <MarketSelect icon={Boxes} label={t('plugin.marketKind')} value={kind} onChange={onKindChange}>
                <option value="all">{t('plugin.marketAllKinds')}</option>
                <option value="wasm_js">WASM / JS</option>
                <option value="wasm_module">{t('plugin.compiledWasm')}</option>
                <option value="mcp">MCP</option>
                <option value="declarative">{t('plugin.marketDeclarative')}</option>
              </MarketSelect>
            )}
            {!local && onIndexIdChange && indexes.length > 1 && (
              <MarketSelect
                icon={Database} label={t('plugin.filterIndex')} value={indexId}
                title={selectedIndex && marketIndexName(t, selectedIndex)} onChange={onIndexIdChange}
              >
                <option value="">{t('plugin.allIndexes')}</option>
                {indexes.map((idx) => (
                  <option key={idx.id} value={idx.id}>{marketIndexName(t, idx)}</option>
                ))}
              </MarketSelect>
            )}
            <MarketSelect icon={ArrowDownWideNarrow} label={t('plugin.marketSort')} value={sort} onChange={onSortChange}>
              <option value="relevance">{t('plugin.marketRelevance')}</option>
              {!local && <option value="stars">{t('plugin.sortStars')}</option>}
              {!local && <option value="forks">{t('plugin.sortForks')}</option>}
              <option value="updated">{t('plugin.marketUpdated')}</option>
              <option value="name">{t('plugin.marketName')}</option>
            </MarketSelect>
          </div>
          {onUpdatesOnlyChange && (
            <label className="toggle-switch toggle-switch-labeled">
              <input
                type="checkbox"
                checked={updatesOnly}
                onChange={(event) => onUpdatesOnlyChange(event.target.checked)}
              />
              <span className="toggle-track" aria-hidden><span className="toggle-thumb" /></span>
              {t('plugin.marketUpdatesOnly')}
            </label>
          )}
          {onRefreshIndexes && (
            <button
              type="button"
              className={local ? 'btn primary' : 'btn ghost'}
              data-testid={local ? 'local-market-refresh' : undefined}
              disabled={refreshing || loading || inspecting}
              onClick={() => void onRefreshIndexes()}
            >
              <RefreshCw size={14} aria-hidden />
              {t(refreshing ? 'plugin.syncing' : local ? 'plugin.localRefresh' : 'plugin.marketSync')}
            </button>
          )}
        </div>
      </fieldset>
    </form>
  );
}
