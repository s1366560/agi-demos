import { ChevronDown, ChevronRight } from 'lucide-react';
import { useI18n } from '@agistack/plugin-ui-sdk';
import { ProviderLogo } from './ProviderLogo';
import type { ModelsDevCatalogResponseDto } from '@agistack/llm-router-contracts/generated/ModelsDevCatalogResponseDto';
import './networkSecurity.css';

const tabs = ['providers', 'models', 'runtime', 'network'] as const;
export type PanelTab = (typeof tabs)[number];

interface Props {
  catalog?: ModelsDevCatalogResponseDto;
  tab: PanelTab;
  enabled: boolean;
  advanced: boolean;
  toggle: () => void;
  onTab: (tab: PanelTab) => void;
}

export function ModelSettingsHeader({ catalog, tab, enabled, advanced, toggle, onTab }: Props) {
  const { t } = useI18n();
  const active = catalog?.providers.find(p => p.active);
  return <>
    {catalog && tab !== 'network' && <div className="llm-active-banner">
      <div className="llm-active-left">
        <ProviderLogo src={active?.logo_url} name={active?.name ?? catalog.active_provider ?? 'LLM'} size={26} />
        <div className="llm-active-meta">
          <div className="llm-active-title-row">
            <span className="llm-active-eyebrow">{t('models.activeBannerTitle')}</span>
            <span className={`pill ${catalog.llm_intelligence ? 'ok' : 'neutral'}`}>
              {active?.name ?? catalog.active_provider}
            </span>
          </div>
          <div className="llm-active-model mono" data-testid="llm-active-model" title={catalog.active_model}>
            {catalog.active_model}
          </div>
        </div>
      </div>
      <button type="button" className="btn ghost sm" data-testid="llm-advanced" aria-expanded={advanced} onClick={toggle}>
        {t('models.advanced')}{advanced ? <ChevronDown size={14}/> : <ChevronRight size={14}/>}
      </button>
    </div>}
    {advanced && <div className="llm-tabs-bar">
      <div className="llm-tabs">
        {tabs.map(id => id === 'runtime' && !enabled ? null : <button
          key={id} type="button" aria-pressed={tab === id} data-testid={`llm-tab-${id}`}
          className={`llm-tab-btn ${tab === id ? 'active' : ''}`} onClick={() => onTab(id)}>
          {t(`models.tab.${id}`)}
        </button>)}
      </div>
    </div>}
  </>;
}
