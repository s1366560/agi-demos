import React from 'react';
import { Search } from 'lucide-react';

import { formatPrice, formatTokens } from './formatters';
import { ProviderLogo } from './ProviderLogo';
import { useI18n } from '@agistack/plugin-ui-sdk';

import type { ConfigureLlmProviderRequest } from '@agistack/llm-router-contracts/generated/ConfigureLlmProviderRequest';
import type { ModelsDevCanonicalModelDto } from '@agistack/llm-router-contracts/generated/ModelsDevCanonicalModelDto';

export interface CanonicalModelsTabProps {
  query: string;
  onQueryChange: (q: string) => void;
  capTools: boolean;
  onToggleTools: () => void;
  capVision: boolean;
  onToggleVision: () => void;
  capReasoning: boolean;
  onToggleReasoning: () => void;
  models: readonly ModelsDevCanonicalModelDto[];
  onActivateConfigured: (req: ConfigureLlmProviderRequest) => Promise<void>;
  onJumpToProvider: (providerId: string, modelId: string) => void;
}

export function CanonicalModelsTab({
  query,
  onQueryChange,
  capTools,
  onToggleTools,
  capVision,
  onToggleVision,
  capReasoning,
  onToggleReasoning,
  models,
  onActivateConfigured,
  onJumpToProvider,
}: CanonicalModelsTabProps): React.JSX.Element {
  const { t } = useI18n();

  return (
    <div className="llm-canonical-pane" data-testid="llm-canonical-models-pane">
      <div className="llm-models-toolbar">
        <div className="llm-search-box" style={{ flex: 1 }}>
          <Search size={13} className="llm-search-icon" />
          <input
            type="text"
            className="text-input llm-search-input"
            placeholder={t('models.searchModels')}
            value={query}
            onChange={(e) => onQueryChange(e.target.value)}
            data-testid="llm-canonical-search"
          />
        </div>
        <div className="llm-filter-chips">
          <button
            type="button"
            className={`llm-chip ${capTools ? 'active' : ''}`}
            onClick={onToggleTools}
          >
            {t('models.cap.tools')}
          </button>
          <button
            type="button"
            className={`llm-chip ${capVision ? 'active' : ''}`}
            onClick={onToggleVision}
          >
            {t('models.cap.vision')}
          </button>
          <button
            type="button"
            className={`llm-chip ${capReasoning ? 'active' : ''}`}
            onClick={onToggleReasoning}
          >
            {t('models.cap.reasoning')}
          </button>
        </div>
      </div>

      <div className="llm-canonical-list">
        {models.length === 0 ? (
          <div className="llm-empty-state">{t('models.emptyModels')}</div>
        ) : (
          models.map((entry) => (
            <div key={entry.id} className="llm-canonical-card">
              <div className="llm-canonical-head">
                <div className="llm-model-row-head">
                  <ProviderLogo
                    src={entry.lab_logo_url}
                    name={entry.lab ?? entry.name}
                    size={18}
                  />
                  <span className="llm-model-name">{entry.name}</span>
                  <span className="llm-model-id mono">{entry.id}</span>
                </div>
                <div className="llm-model-specs">
                  <span className="mono">ctx {formatTokens(entry.context_limit)}</span>
                  {entry.output_limit > 0 && (
                    <span className="mono">out {formatTokens(entry.output_limit)}</span>
                  )}
                  {entry.tool_call && (
                    <span className="llm-cap-tag">{t('models.cap.tools')}</span>
                  )}
                  {entry.reasoning && (
                    <span className="llm-cap-tag">{t('models.cap.reasoning')}</span>
                  )}
                </div>
              </div>
              {entry.description && (
                <div className="llm-canonical-desc">{entry.description}</div>
              )}
              <div className="llm-offerings-row">
                {entry.providers.map((off) => {
                  const price = formatPrice(off.cost_input, off.cost_output);
                  return (
                    <button
                      key={`${off.provider_id}:${off.model_id}`}
                      type="button"
                      className={`llm-offering-btn ${off.configured ? 'configured' : ''}`}
                      onClick={() => {
                        if (off.configured) {
                          void onActivateConfigured({
                            provider_id: off.provider_id,
                            api_key: null,
                            model: off.model_id,
                            base_url: null,
                            activate: true,
                          });
                        } else {
                          onJumpToProvider(off.provider_id, off.model_id);
                        }
                      }}
                    >
                      <ProviderLogo
                        src={off.provider_logo_url}
                        name={off.provider_name}
                        size={14}
                      />
                      <span>{off.provider_name}</span>
                      {price && <span className="mono llm-offering-price">{price}</span>}
                      {off.configured && <span className="llm-dot configured" />}
                    </button>
                  );
                })}
              </div>
            </div>
          ))
        )}
      </div>
    </div>
  );
}
