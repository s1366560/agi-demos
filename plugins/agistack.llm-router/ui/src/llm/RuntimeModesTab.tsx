import React, { useState } from 'react';
import { Cpu, RefreshCw, Sparkles } from 'lucide-react';

import { useI18n } from '@agistack/plugin-ui-sdk';

import type { ConfigureLlmProviderRequest } from '@agistack/llm-router-contracts/generated/ConfigureLlmProviderRequest';

export interface RuntimeModesTabProps {
  catalogUrl: string;
  onCatalogUrlChange: (url: string) => void;
  syncing: boolean;
  saving: boolean;
  onRefreshCatalog: (overrideUrl?: string) => Promise<void>;
  onConfigure: (req: ConfigureLlmProviderRequest) => Promise<void>;
}

export function RuntimeModesTab({
  catalogUrl,
  onCatalogUrlChange,
  syncing,
  saving,
  onRefreshCatalog,
  onConfigure,
}: RuntimeModesTabProps): React.JSX.Element {
  const { t } = useI18n();
  const [ollamaUrl, setOllamaUrl] = useState('http://127.0.0.1:11434/v1');
  const [ollamaModel, setOllamaModel] = useState('llama3.2');
  const [customGwUrl, setCustomGwUrl] = useState('');
  const [customGwKey, setCustomGwKey] = useState('');
  const [customGwModel, setCustomGwModel] = useState('');

  return (
    <div className="llm-runtime-pane" data-testid="llm-runtime-pane">
      <div className="llm-detail-card">
        <div className="llm-runtime-head">
          <Cpu size={14} />
          <span>{t('models.catalogSourceTitle')}</span>
        </div>
        <div className="llm-field-hint">{t('models.catalogSourceDesc')}</div>
        <div className="llm-key-input-row">
          <input
            type="text"
            className="text-input mono"
            style={{ flex: 1 }}
            value={catalogUrl}
            onChange={(e) => onCatalogUrlChange(e.target.value)}
            data-testid="models-dev-url-input"
          />
          <button
            type="button"
            className="btn primary sm"
            disabled={syncing}
            onClick={() => void onRefreshCatalog(catalogUrl)}
          >
            <RefreshCw size={12} />
            {syncing ? t('models.syncing') : t('models.syncNow')}
          </button>
        </div>
      </div>

      <div className="llm-detail-card">
        <div className="llm-runtime-head">
          <Sparkles size={14} />
          <span>{t('models.runtimeModesTitle')}</span>
        </div>
        <div className="llm-field-hint">{t('models.runtimeModesDesc')}</div>

        <div className="llm-runtime-grid">
          <div className="llm-runtime-item">
            <div className="llm-runtime-item-title">{t('models.autoBrokerTitle')}</div>
            <button
              type="button"
              className="btn secondary sm"
              disabled={saving}
              onClick={() =>
                void onConfigure({
                  provider_id: 'auto',
                  api_key: null,
                  model: null,
                  base_url: null,
                  activate: true,
                })
              }
            >
              {t('models.activateMode')}
            </button>
          </div>

          <div className="llm-runtime-item">
            <div className="llm-runtime-item-title">{t('models.localEchoTitle')}</div>
            <button
              type="button"
              className="btn ghost sm"
              disabled={saving}
              onClick={() =>
                void onConfigure({
                  provider_id: 'local',
                  api_key: null,
                  model: 'echo',
                  base_url: null,
                  activate: true,
                })
              }
            >
              {t('models.activateMode')}
            </button>
          </div>
        </div>

        <div className="llm-runtime-form">
          <div className="llm-runtime-item-title">{t('models.ollamaTitle')}</div>
          <div className="llm-advanced-grid">
            <input
              type="text"
              className="text-input mono"
              value={ollamaUrl}
              onChange={(e) => setOllamaUrl(e.target.value)}
              placeholder="http://127.0.0.1:11434/v1"
            />
            <input
              type="text"
              className="text-input mono"
              value={ollamaModel}
              onChange={(e) => setOllamaModel(e.target.value)}
              placeholder="llama3.2"
            />
          </div>
          <button
            type="button"
            className="btn secondary sm"
            disabled={saving}
            onClick={() =>
              void onConfigure({
                provider_id: 'ollama',
                api_key: null,
                model: ollamaModel.trim() || null,
                base_url: ollamaUrl.trim() || null,
                activate: true,
              })
            }
          >
            {t('models.activateMode')}
          </button>
        </div>

        <div className="llm-runtime-form">
          <div className="llm-runtime-item-title">{t('models.customGatewayTitle')}</div>
          <div className="llm-advanced-grid">
            <input
              type="text"
              className="text-input mono"
              value={customGwUrl}
              onChange={(e) => setCustomGwUrl(e.target.value)}
              placeholder="https://gateway.example.com/v1"
            />
            <input
              type="text"
              className="text-input mono"
              value={customGwModel}
              onChange={(e) => setCustomGwModel(e.target.value)}
              placeholder="model-id"
            />
          </div>
          <input
            type="password"
            className="text-input"
            value={customGwKey}
            onChange={(e) => setCustomGwKey(e.target.value)}
            placeholder={t('models.apiKeyLabel')}
          />
          <button
            type="button"
            className="btn secondary sm"
            disabled={saving || !customGwUrl.trim()}
            onClick={() =>
              void onConfigure({
                provider_id: 'openai_compatible',
                api_key: customGwKey.trim() || null,
                model: customGwModel.trim() || null,
                base_url: customGwUrl.trim(),
                activate: true,
              })
            }
          >
            {t('models.activateMode')}
          </button>
        </div>
      </div>
    </div>
  );
}
