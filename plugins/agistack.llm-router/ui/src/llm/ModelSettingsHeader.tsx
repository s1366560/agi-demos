import { RefreshCw } from 'lucide-react';

import { ProviderLogo } from './ProviderLogo';
import { useI18n } from '@agistack/plugin-ui-sdk';

import type { ModelsDevCatalogResponseDto } from '@agistack/llm-router-contracts/generated/ModelsDevCatalogResponseDto';

import './networkSecurity.css';

const tabs = ['providers', 'models', 'runtime', 'network'] as const;
export type PanelTab = (typeof tabs)[number];

interface Props {
  catalog: ModelsDevCatalogResponseDto | null;
  syncing: boolean;
  onSync: () => void;
  tab: PanelTab;
  onTab: (tab: PanelTab) => void;
}

export function ModelSettingsHeader({ catalog, syncing, onSync, tab, onTab }: Props) {
  const { t } = useI18n();
  const sourceLabel = catalog
    ? catalog.status.source === 'live'
      ? t('models.source.live')
      : catalog.status.source === 'cache'
        ? t('models.source.cache')
        : t('models.source.builtin')
    : t('models.source.builtin');

  const activeProviderSummary = catalog?.providers.find((p) => p.active) ?? null;

  return (
    <>
      {tab !== 'network' && (
        <div className="llm-active-banner">
          <div className="llm-active-left">
            <ProviderLogo
              src={activeProviderSummary?.logo_url}
              name={activeProviderSummary?.name ?? catalog?.active_provider ?? 'LLM'}
              size={24}
            />
            <div className="llm-active-meta">
              <div className="llm-active-title-row">
                <span className="llm-active-eyebrow">{t('models.activeBannerTitle')}</span>
                <span className={`pill ${catalog?.llm_intelligence ? 'ok' : 'neutral'}`}>
                  {catalog?.active_provider ?? 'local'}
                </span>
              </div>
              <div className="llm-active-model mono" data-testid="llm-active-model">
                {catalog?.active_model ?? 'echo'}
              </div>
            </div>
          </div>

          <div className="llm-active-right">
            {catalog && (
              <span className="llm-source-meta" data-testid="models-dev-source-badge">
                {t('models.sourceBadge', {
                  source: sourceLabel,
                  providers: catalog.status.provider_count,
                  models: catalog.status.model_count,
                })}
              </span>
            )}
            <button
              type="button"
              className="btn ghost sm"
              disabled={syncing}
              data-testid="models-dev-sync-btn"
              onClick={onSync}
            >
              <RefreshCw size={12} className={syncing ? 'spin' : undefined} />
              {syncing ? t('models.syncing') : t('models.syncNow')}
            </button>
          </div>
        </div>
      )}
      <div className="llm-tabs-bar">
        <div className="llm-tabs" role="tablist">
          {tabs.map((tabId) => (
            <button
              key={tabId}
              type="button"
              role="tab"
              aria-selected={tab === tabId}
              data-testid={`llm-tab-${tabId}`}
              className={`llm-tab-btn ${tab === tabId ? 'active' : ''}`}
              onClick={() => onTab(tabId)}
            >
              {t(`models.tab.${tabId}`)}
            </button>
          ))}
        </div>
      </div>
    </>
  );
}
