import { useEffect, useState } from 'react';
import { Search } from 'lucide-react';

import { formatPrice, formatTokens } from './formatters';
import { ProviderLogo } from './ProviderLogo';
import { denied } from './access';
import { useI18n } from '@agistack/plugin-ui-sdk';

import type { PluginUiSdk } from '@agistack/plugin-ui-sdk';
import type { ModelsDevCanonicalModelDto } from '@agistack/llm-router-contracts/generated/ModelsDevCanonicalModelDto';

export function CanonicalModelsTab({sdk, onJumpToProvider, revokeRead}: {
  sdk: PluginUiSdk;
  revokeRead: () => void;
  onJumpToProvider?: (providerId:string, modelId:string) => void;
}) {
  const [query, onQueryChange] = useState('');
  const [capTools, tools] = useState(false);
  const [capVision, vision] = useState(false);
  const [capReasoning, reasoning] = useState(false);
  const [models, setModels] = useState<ModelsDevCanonicalModelDto[]>([]);
  const [failed, setFailed] = useState(false);
  useEffect(() => {
    const params = new URLSearchParams();
    if (query.trim()) params.set('q', query.trim());
    if (capTools) params.set('tool_call', 'true');
    if (capVision) params.set('vision', 'true');
    if (capReasoning) params.set('reasoning', 'true');
    params.set('limit','60');
    const controller = new AbortController();
    setFailed(false);
    setModels([]);
    sdk.routes.fetch<ModelsDevCanonicalModelDto[]>('/catalog/models?' + params, {signal:controller.signal})
      .then(result => { if (!controller.signal.aborted) setModels(result); })
      .catch(error => {
        if (controller.signal.aborted) return;
        if (denied(error)) revokeRead();
        else setFailed(true);
      });
    return () => controller.abort();
  }, [sdk,query,capTools,capVision,capReasoning,revokeRead]);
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
            onClick={() => tools(v => !v)}
          >
            {t('models.cap.tools')}
          </button>
          <button
            type="button"
            className={`llm-chip ${capVision ? 'active' : ''}`}
            onClick={() => vision(v => !v)}
          >
            {t('models.cap.vision')}
          </button>
          <button
            type="button"
            className={`llm-chip ${capReasoning ? 'active' : ''}`}
            onClick={() => reasoning(v => !v)}
          >
            {t('models.cap.reasoning')}
          </button>
        </div>
      </div>

      <div className="llm-canonical-list">
        {models.length === 0 ? (
          <div className="llm-empty-state">{t(failed ? 'models.loadFailed' : 'models.emptyModels')}</div>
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
                      disabled={!onJumpToProvider}
                      onClick={() => onJumpToProvider?.(off.provider_id, off.model_id)}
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
