import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  Check,
  ChevronDown,
  ChevronRight,
  ExternalLink,
  Eye,
  EyeOff,
  KeyRound,
  ShieldCheck,
  Search,
  Trash2,
  Zap,
} from 'lucide-react';

import { CanonicalModelsTab } from './llm/CanonicalModelsTab';
import { formatPrice, formatTokens } from './llm/formatters';
import { ModelSettingsHeader, type PanelTab } from './llm/ModelSettingsHeader';
import { ProviderLogo } from './llm/ProviderLogo';
import { RuntimeModesTab } from './llm/RuntimeModesTab';
import type { PluginSettingsViewProps } from '@agistack/plugin-ui-sdk';
import { useI18n } from '@agistack/plugin-ui-sdk';
import { useLlmStore } from './llmStore';

import type { ConfigureLlmProviderRequest } from '@agistack/llm-router-contracts/generated/ConfigureLlmProviderRequest';
import type { ConfigureLlmProviderResponse } from '@agistack/llm-router-contracts/generated/ConfigureLlmProviderResponse';
import type { ModelsDevCanonicalModelDto } from '@agistack/llm-router-contracts/generated/ModelsDevCanonicalModelDto';
import type { ModelsDevCatalogResponseDto } from '@agistack/llm-router-contracts/generated/ModelsDevCatalogResponseDto';
import type { ModelsDevCatalogStatusDto } from '@agistack/llm-router-contracts/generated/ModelsDevCatalogStatusDto';
import type { ModelsDevModelDto } from '@agistack/llm-router-contracts/generated/ModelsDevModelDto';
import type { ModelsDevProviderDetailDto } from '@agistack/llm-router-contracts/generated/ModelsDevProviderDetailDto';
import type { ModelsDevProviderSummaryDto } from '@agistack/llm-router-contracts/generated/ModelsDevProviderSummaryDto';
import type { TestLlmResponse } from '@agistack/llm-router-contracts/generated/TestLlmResponse';

const NetworkSecurityTab = React.lazy(() => import('./llm/NetworkSecurityTab'));
type ProviderFilter = 'supported' | 'configured' | 'all';

export function LlmModelsSettingsPanel({
  sdk,
  onRefreshAssembly,
  initialTarget,
  onClose,
  registerCloseGuard,
}: PluginSettingsViewProps): React.JSX.Element {
  const { t } = useI18n();

  const networkTarget = initialTarget?.tab === 'network' ? initialTarget : undefined;
  const [tab, setTab] = useState<PanelTab>(networkTarget ? 'network' : 'providers');
  const [networkProvider, setNetworkProvider] = useState(
    networkTarget && (networkTarget.params?.provider ?? ''),
  );
  const networkGuard = useRef<(() => boolean) | undefined>(undefined);
  const registerNetworkGuard = useCallback((guard: () => boolean) => {
    networkGuard.current = guard;
    const unregister = registerCloseGuard?.(guard);
    return () => {
      networkGuard.current = undefined;
      unregister?.();
    };
  }, [registerCloseGuard]);
  const [providerFilter, setProviderFilter] = useState<ProviderFilter>('supported');
  const [providerQuery, setProviderQuery] = useState('');
  const [modelQuery, setModelQuery] = useState('');
  const [canonicalQuery, setCanonicalQuery] = useState('');
  const [capTools, setCapTools] = useState(false);
  const [capVision, setCapVision] = useState(false);
  const [capReasoning, setCapReasoning] = useState(false);

  const [catalog, setCatalog] = useState<ModelsDevCatalogResponseDto | null>(null);
  const [selectedProviderId, setSelectedProviderId] = useState<string>('');
  const [providerDetail, setProviderDetail] = useState<ModelsDevProviderDetailDto | null>(null);
  const [canonicalModels, setCanonicalModels] = useState<ModelsDevCanonicalModelDto[]>([]);
  const [loadingCatalog, setLoadingCatalog] = useState(true);
  const [loadingDetail, setLoadingDetail] = useState(false);
  const [syncing, setSyncing] = useState(false);
  const [saving, setSaving] = useState(false);
  const [testing, setTesting] = useState(false);

  const [apiKeyDraft, setApiKeyDraft] = useState('');
  const [revealKey, setRevealKey] = useState(false);
  const [showAdvanced, setShowAdvanced] = useState(false);
  const [baseUrlOverride, setBaseUrlOverride] = useState('');
  const [customModelOverride, setCustomModelOverride] = useState('');
  const [catalogUrlDraft, setCatalogUrlDraft] = useState('https://models.dev');

  const [notice, setNotice] = useState<{ kind: 'ok' | 'err'; text: string } | null>(null);
  const [testResult, setTestResult] = useState<TestLlmResponse | null>(null);

  const loadCatalog = useCallback(async () => {
    setLoadingCatalog(true);
    try {
      const res = await sdk.routes.fetch<ModelsDevCatalogResponseDto>('/catalog');
      setCatalog(res);
      setCatalogUrlDraft(res.status.base_url);
      setSelectedProviderId((prev) => {
        if (prev && res.providers.some((p) => p.id === prev)) return prev;
        const active = res.providers.find((p) => p.active);
        if (active) return active.id;
        const configured = res.providers.find((p) => p.configured);
        if (configured) return configured.id;
        return res.providers[0]?.id ?? '';
      });
    } catch (err) {
      setNotice({ kind: 'err', text: String(err) });
    } finally {
      setLoadingCatalog(false);
    }
  }, [sdk]);

  const needCatalog = tab !== 'network' && !catalog;
  useEffect(() => {
    if (needCatalog) void loadCatalog();
  }, [needCatalog, loadCatalog]);

  const loadProviderDetail = useCallback(
    async (providerId: string) => {
      if (!providerId) {
        setProviderDetail(null);
        return;
      }
      setLoadingDetail(true);
      try {
        const res = await sdk.routes.fetch<ModelsDevProviderDetailDto>(
          `/catalog/providers/${encodeURIComponent(providerId)}`,
        );
        setProviderDetail(res);
      } catch (err) {
        setNotice({ kind: 'err', text: String(err) });
      } finally {
        setLoadingDetail(false);
      }
    },
    [sdk],
  );

  useEffect(() => {
    if (selectedProviderId) {
      void loadProviderDetail(selectedProviderId);
    }
  }, [selectedProviderId, loadProviderDetail]);

  const loadCanonicalModels = useCallback(async () => {
    const params = new URLSearchParams();
    if (canonicalQuery.trim()) params.set('q', canonicalQuery.trim());
    if (capTools) params.set('tool_call', 'true');
    if (capVision) params.set('vision', 'true');
    if (capReasoning) params.set('reasoning', 'true');
    params.set('limit', '60');
    try {
      const res = await sdk.routes.fetch<ModelsDevCanonicalModelDto[]>(
        `/catalog/models?${params.toString()}`,
      );
      setCanonicalModels(res);
    } catch (err) {
      setNotice({ kind: 'err', text: String(err) });
    }
  }, [sdk, canonicalQuery, capTools, capVision, capReasoning]);

  useEffect(() => {
    if (tab === 'models') {
      void loadCanonicalModels();
    }
  }, [tab, loadCanonicalModels]);

  const filteredProviders = useMemo<ModelsDevProviderSummaryDto[]>(() => {
    if (!catalog) return [];
    const q = providerQuery.trim().toLowerCase();
    return catalog.providers.filter((p) => {
      if (providerFilter === 'supported' && !p.supported) return false;
      if (providerFilter === 'configured' && !p.configured) return false;
      if (!q) return true;
      return (
        p.id.toLowerCase().includes(q) ||
        p.name.toLowerCase().includes(q) ||
        p.env.some((e) => e.toLowerCase().includes(q)) ||
        (p.default_model_id?.toLowerCase().includes(q) ?? false)
      );
    });
  }, [catalog, providerFilter, providerQuery]);

  const filteredProviderModels = useMemo<ModelsDevModelDto[]>(() => {
    if (!providerDetail) return [];
    const q = modelQuery.trim().toLowerCase();
    return providerDetail.models.filter((m) => {
      if (capTools && !m.tool_call) return false;
      if (
        capVision &&
        !m.input_modalities.some((mod) => mod === 'image' || mod.startsWith('image/'))
      ) {
        return false;
      }
      if (capReasoning && !m.reasoning) return false;
      if (!q) return true;
      return (
        m.id.toLowerCase().includes(q) ||
        m.name.toLowerCase().includes(q) ||
        (m.family?.toLowerCase().includes(q) ?? false) ||
        (m.description?.toLowerCase().includes(q) ?? false)
      );
    });
  }, [providerDetail, modelQuery, capTools, capVision, capReasoning]);

  const handleSelectProvider = (providerId: string): void => {
    setSelectedProviderId(providerId);
    setApiKeyDraft('');
    setRevealKey(false);
    setBaseUrlOverride('');
    setCustomModelOverride('');
    setModelQuery('');
    setTestResult(null);
    setNotice(null);
  };

  const handleRefreshCatalog = async (overrideUrl?: string): Promise<void> => {
    setSyncing(true);
    setNotice(null);
    try {
      const targetUrl = overrideUrl ?? catalogUrlDraft.trim();
      const status = await sdk.routes.fetch<ModelsDevCatalogStatusDto>('/catalog/refresh', {
        method: 'POST',
        body: JSON.stringify(targetUrl ? { base_url: targetUrl } : {}),
      });
      setNotice({
        kind: 'ok',
        text: t('models.sourceBadge', {
          source: t('models.source.live'),
          providers: status.provider_count,
          models: status.model_count,
        }),
      });
      await loadCatalog();
      if (selectedProviderId) await loadProviderDetail(selectedProviderId);
      if (tab === 'models') await loadCanonicalModels();
    } catch (err) {
      setNotice({ kind: 'err', text: String(err) });
    } finally {
      setSyncing(false);
    }
  };

  const handleConfigure = async (req: ConfigureLlmProviderRequest): Promise<void> => {
    setSaving(true);
    setNotice(null);
    try {
      const res = await sdk.routes.fetch<ConfigureLlmProviderResponse>('/configure', {
        method: 'POST',
        body: JSON.stringify(req),
      });
      setApiKeyDraft('');
      setNotice({ kind: 'ok', text: res.message });
      sdk.ui.notify(res.message);
      if (req.activate) {
        useLlmStore.getState().applyConfigureResult(res);
      }
      void useLlmStore.getState().notifyChanged(sdk.routes);
      await Promise.all([
        loadCatalog(),
        selectedProviderId ? loadProviderDetail(selectedProviderId) : Promise.resolve(),
        onRefreshAssembly(),
      ]);
    } catch (err) {
      setNotice({ kind: 'err', text: String(err) });
    } finally {
      setSaving(false);
    }
  };

  const handleTest = async (): Promise<void> => {
    if (!selectedProviderId) return;
    setTesting(true);
    setTestResult(null);
    try {
      const res = await sdk.routes.fetch<TestLlmResponse>('/test', {
        method: 'POST',
        body: JSON.stringify({
          provider: selectedProviderId,
          model: customModelOverride.trim() || null,
          base_url: baseUrlOverride.trim() || null,
          api_key: apiKeyDraft.trim() || null,
        }),
      });
      setTestResult(res);
    } catch (err) {
      setTestResult({
        ok: false,
        provider: selectedProviderId,
        model: customModelOverride,
        latency_ms: 0,
        message: String(err),
        available_models: [],
      });
    } finally {
      setTesting(false);
    }
  };

  const handleDeleteKey = async (providerId: string): Promise<void> => {
    setSaving(true);
    setNotice(null);
    try {
      await sdk.routes.fetch(`/providers/${encodeURIComponent(providerId)}/key`, {
        method: 'DELETE',
      });
      setApiKeyDraft('');
      void useLlmStore.getState().notifyChanged(sdk.routes);
      await Promise.all([loadCatalog(), loadProviderDetail(providerId)]);
    } catch (err) {
      setNotice({ kind: 'err', text: String(err) });
    } finally {
      setSaving(false);
    }
  };

  const selectedProvider =
    providerDetail?.provider ?? catalog?.providers.find((p) => p.id === selectedProviderId) ?? null;

  const changeTab = (next: PanelTab, provider?: string) => {
    if (tab === next || (networkGuard.current && !networkGuard.current())) return;
    setNetworkProvider(provider);
    setTab(next);
  };

  const catalogOnly = testResult?.ok && testResult.connection_verified === false;

  return (
    <div className="llm-settings-root" data-testid="llm-models-settings-panel">
      <ModelSettingsHeader
        catalog={catalog}
        syncing={syncing}
        onSync={() => void handleRefreshCatalog()}
        tab={tab}
        onTab={changeTab}
      />

      {tab === 'network' && (
        <React.Suspense fallback={<div>{t('common.loading')}</div>}>
          <NetworkSecurityTab
            sdk={sdk}
            provider={networkProvider}
            diagnosticId={networkTarget?.params?.diagnosticId}
            recovery={Boolean(networkTarget)}
            onClose={onClose && (() => {
              if (registerCloseGuard || !networkGuard.current || networkGuard.current()) onClose();
            })}
            registerGuard={registerNetworkGuard}
          />
        </React.Suspense>
      )}

      {notice && tab !== 'network' && (
        <div
          className={`pill ${notice.kind === 'ok' ? 'ok' : 'err'}`}
          data-testid="llm-settings-notice"
        >
          {notice.text}
        </div>
      )}

      {tab === 'providers' && (
        <div className="llm-providers-layout">
          <div className="llm-provider-list-col">
            <div className="llm-search-box">
              <Search size={13} className="llm-search-icon" />
              <input
                type="text"
                className="text-input llm-search-input"
                aria-label={t('models.searchProviders')}
                placeholder={t('models.searchProviders')}
                value={providerQuery}
                onChange={(e) => setProviderQuery(e.target.value)}
                data-testid="llm-provider-search"
              />
            </div>

            <div className="llm-filter-chips">
              {(['supported', 'configured', 'all'] as ProviderFilter[]).map((f) => (
                <button
                  key={f}
                  type="button"
                  className={`llm-chip ${providerFilter === f ? 'active' : ''}`}
                  onClick={() => setProviderFilter(f)}
                >
                  {f === 'supported'
                    ? t('models.filter.all')
                    : f === 'configured'
                      ? t('models.filter.configured')
                      : t('models.filter.everything')}
                </button>
              ))}
            </div>

            <div className="llm-provider-list" role="listbox" aria-label="LLM Providers">
              {loadingCatalog && !catalog ? (
                <div className="llm-empty-state">{t('common.loading')}</div>
              ) : filteredProviders.length === 0 ? (
                <div className="llm-empty-state">{t('models.emptyProviders')}</div>
              ) : (
                filteredProviders.map((prov) => (
                  <button
                    key={prov.id}
                    type="button"
                    role="option"
                    aria-selected={prov.id === selectedProviderId}
                    data-testid={`llm-provider-item-${prov.id}`}
                    className={`llm-provider-item ${prov.id === selectedProviderId ? 'selected' : ''}`}
                    onClick={() => handleSelectProvider(prov.id)}
                  >
                    <ProviderLogo src={prov.logo_url} name={prov.name} size={18} />
                    <div className="llm-provider-item-text">
                      <span className="llm-provider-item-name">{prov.name}</span>
                      <span className="llm-provider-item-sub">{prov.model_count} models</span>
                    </div>
                    <div className="llm-provider-item-badges">
                      {prov.active && (
                        <span className="llm-dot active" title={t('models.activePill')} />
                      )}
                      {!prov.active && prov.configured && (
                        <span className="llm-dot configured" title={t('models.apiKeySavedBadge')} />
                      )}
                    </div>
                  </button>
                ))
              )}
            </div>
          </div>

          <div className="llm-provider-detail-col">
            {selectedProvider ? (
              <>
                <div className="llm-detail-card">
                  <div className="llm-detail-header">
                    <div className="llm-detail-title-group">
                      <ProviderLogo
                        src={selectedProvider.logo_url}
                        name={selectedProvider.name}
                        size={26}
                      />
                      <div>
                        <div className="llm-detail-title">
                          <span>{selectedProvider.name}</span>
                          {selectedProvider.active && (
                            <span className="pill ok">{t('models.activePill')}</span>
                          )}
                        </div>
                        <div className="llm-detail-sub mono">
                          {selectedProvider.api ?? selectedProvider.protocol}
                        </div>
                      </div>
                    </div>

                    <div className="llm-detail-links">
                      {selectedProvider.key_source === 'vault' ? (
                        <span className="pill ok">{t('models.apiKeySavedBadge')}</span>
                      ) : selectedProvider.key_source === 'env' ? (
                        <span className="pill ok">
                          {t('models.apiKeyEnvBadge', {
                            env:
                              selectedProvider.env_var_matched ?? selectedProvider.env[0] ?? 'ENV',
                          })}
                        </span>
                      ) : (
                        <span className="pill neutral">{t('models.apiKeyNotSet')}</span>
                      )}
                      {selectedProvider.doc && (
                        <a
                          href={selectedProvider.doc}
                          target="_blank"
                          rel="noreferrer"
                          className="btn ghost sm"
                        >
                          {t('models.docsLink')}
                          <ExternalLink size={11} />
                        </a>
                      )}
                    </div>
                  </div>

                  <form
                    className="llm-key-form"
                    onSubmit={(e) => {
                      e.preventDefault();
                      void handleConfigure({
                        provider_id: selectedProvider.id,
                        api_key: apiKeyDraft.trim() || null,
                        model: customModelOverride.trim() || null,
                        base_url: baseUrlOverride.trim() || null,
                        activate: true,
                      });
                    }}
                  >
                    <label className="llm-field-label" htmlFor="llm-provider-api-key">
                      <KeyRound size={12} />
                      <span>{t('models.apiKeyLabel')}</span>
                    </label>
                    <div className="llm-key-input-row">
                      <input
                        id="llm-provider-api-key"
                        data-testid="llm-api-key-input"
                        type={revealKey ? 'text' : 'password'}
                        className="text-input"
                        style={{ flex: 1 }}
                        placeholder={
                          selectedProvider.configured
                            ? '•••••••• (configured — paste new key to replace)'
                            : t('models.apiKeyPlaceholder')
                        }
                        value={apiKeyDraft}
                        onChange={(e) => setApiKeyDraft(e.target.value)}
                      />
                      <button
                        type="button"
                        className="btn ghost sm"
                        aria-label="Toggle API key visibility"
                        onClick={() => setRevealKey((v) => !v)}
                      >
                        {revealKey ? <EyeOff size={13} /> : <Eye size={13} />}
                      </button>
                    </div>

                    {selectedProvider.env.length > 0 && (
                      <div className="llm-field-hint">
                        {t('models.apiKeyHint', { env: selectedProvider.env.join(', ') })}
                      </div>
                    )}

                    <button
                      type="button"
                      className="settings-disclosure-btn"
                      onClick={() => setShowAdvanced((v) => !v)}
                    >
                      {showAdvanced ? <ChevronDown size={12} /> : <ChevronRight size={12} />}
                      <span>{t('models.advancedOverride')}</span>
                    </button>

                    {showAdvanced && (
                      <div className="llm-advanced-grid">
                        <label className="llm-sub-field">
                          <span>{t('models.baseUrlLabel')}</span>
                          <input
                            type="text"
                            className="text-input mono"
                            placeholder={selectedProvider.api ?? 'https://...'}
                            value={baseUrlOverride}
                            onChange={(e) => setBaseUrlOverride(e.target.value)}
                          />
                        </label>
                        <label className="llm-sub-field">
                          <span>{t('models.customModelLabel')}</span>
                          <input
                            type="text"
                            className="text-input mono"
                            placeholder={selectedProvider.default_model_id ?? 'model-id'}
                            value={customModelOverride}
                            onChange={(e) => setCustomModelOverride(e.target.value)}
                          />
                        </label>
                      </div>
                    )}

                    <div className="llm-key-actions">
                      <button
                        type="submit"
                        className="btn primary sm"
                        disabled={
                          saving ||
                          (!selectedProvider.supported && !baseUrlOverride.trim()) ||
                          (selectedProvider.needs_api_key &&
                            !selectedProvider.configured &&
                            !apiKeyDraft.trim())
                        }
                        data-testid="llm-save-use-btn"
                      >
                        <Check size={13} />
                        {saving
                          ? t('common.saving')
                          : apiKeyDraft.trim() || !selectedProvider.configured
                            ? t('models.saveAndUse')
                            : t('models.useProvider')}
                      </button>

                      <button
                        type="button"
                        className="btn ghost sm"
                        disabled={testing}
                        data-testid="llm-test-btn"
                        onClick={() => void handleTest()}
                      >
                        <Zap size={12} />
                        {testing ? t('models.testing') : t('models.testConnection')}
                      </button>

                      <button
                        type="button"
                        className="btn ghost sm"
                        data-testid="llm-network-open"
                        onClick={() => changeTab('network', selectedProvider.id)}
                      >
                        <ShieldCheck size={13} />
                        {t('models.tab.network')}
                      </button>

                      {selectedProvider.key_source === 'vault' && (
                        <button
                          type="button"
                          className="btn ghost sm"
                          disabled={saving}
                          data-testid="llm-remove-key-btn"
                          onClick={() => void handleDeleteKey(selectedProvider.id)}
                        >
                          <Trash2 size={12} />
                          {t('models.removeKey')}
                        </button>
                      )}
                    </div>

                    {testResult && (
                      <div
                        className={`pill mono ${catalogOnly ? '' : testResult.ok ? 'ok' : 'err'}`}
                        data-testid="llm-test-result"
                      >
                        {catalogOnly ? t('models.network.status.catalog_only') : testResult.ok ? 'OK' : 'ERR'}
                        {' · '}{testResult.latency_ms} ms{' · '}{testResult.message}
                      </div>
                    )}
                  </form>
                </div>

                <div className="llm-models-section">
                  <div className="llm-models-toolbar">
                    <div className="llm-search-box" style={{ flex: 1 }}>
                      <Search size={13} className="llm-search-icon" />
                      <input
                        type="text"
                        className="text-input llm-search-input"
                        placeholder={t('models.searchProviderModels', {
                          provider: selectedProvider.name,
                        })}
                        value={modelQuery}
                        onChange={(e) => setModelQuery(e.target.value)}
                      />
                    </div>
                    <div className="llm-filter-chips">
                      <button
                        type="button"
                        className={`llm-chip ${capTools ? 'active' : ''}`}
                        onClick={() => setCapTools((v) => !v)}
                      >
                        {t('models.cap.tools')}
                      </button>
                      <button
                        type="button"
                        className={`llm-chip ${capVision ? 'active' : ''}`}
                        onClick={() => setCapVision((v) => !v)}
                      >
                        {t('models.cap.vision')}
                      </button>
                      <button
                        type="button"
                        className={`llm-chip ${capReasoning ? 'active' : ''}`}
                        onClick={() => setCapReasoning((v) => !v)}
                      >
                        {t('models.cap.reasoning')}
                      </button>
                    </div>
                  </div>

                  <div className="llm-model-list" data-testid="llm-provider-models-list">
                    {loadingDetail ? (
                      <div className="llm-empty-state">{t('common.loading')}</div>
                    ) : filteredProviderModels.length === 0 ? (
                      <div className="llm-empty-state">{t('models.emptyModels')}</div>
                    ) : (
                      filteredProviderModels.map((model) => {
                        const isActiveModel =
                          selectedProvider.active && catalog?.active_model === model.id;
                        const priceStr = formatPrice(model.cost_input, model.cost_output);
                        const hasVision = model.input_modalities.some(
                          (mod) => mod === 'image' || mod.startsWith('image/'),
                        );
                        return (
                          <div
                            key={model.id}
                            className={`llm-model-row ${isActiveModel ? 'active' : ''}`}
                            data-testid={`llm-model-row-${model.id}`}
                          >
                            <div className="llm-model-row-main">
                              <div className="llm-model-row-head">
                                {model.lab_logo_url && (
                                  <ProviderLogo
                                    src={model.lab_logo_url}
                                    name={model.lab ?? model.name}
                                    size={14}
                                  />
                                )}
                                <span className="llm-model-name">{model.name}</span>
                                <span className="llm-model-id mono">{model.id}</span>
                              </div>
                              <div className="llm-model-specs">
                                <span className="mono">ctx {formatTokens(model.context_limit)}</span>
                                {model.output_limit > 0 && (
                                  <span className="mono">
                                    out {formatTokens(model.output_limit)}
                                  </span>
                                )}
                                {priceStr && <span className="mono">{priceStr}</span>}
                                {model.tool_call && (
                                  <span className="llm-cap-tag">{t('models.cap.tools')}</span>
                                )}
                                {hasVision && (
                                  <span className="llm-cap-tag">{t('models.cap.vision')}</span>
                                )}
                                {model.reasoning && (
                                  <span className="llm-cap-tag">{t('models.cap.reasoning')}</span>
                                )}
                                {model.open_weights && (
                                  <span className="llm-cap-tag">
                                    {t('models.cap.openWeights')}
                                  </span>
                                )}
                              </div>
                            </div>

                            <button
                              type="button"
                              className={`btn sm ${isActiveModel ? 'ghost' : 'secondary'}`}
                              disabled={
                                saving ||
                                isActiveModel ||
                                (selectedProvider.needs_api_key &&
                                  !selectedProvider.configured &&
                                  !apiKeyDraft.trim())
                              }
                              data-testid={`llm-use-model-${model.id}`}
                              onClick={() =>
                                void handleConfigure({
                                  provider_id: selectedProvider.id,
                                  api_key: apiKeyDraft.trim() || null,
                                  model: model.id,
                                  base_url: baseUrlOverride.trim() || null,
                                  activate: true,
                                })
                              }
                            >
                              {isActiveModel ? t('models.activePill') : t('models.useModel')}
                            </button>
                          </div>
                        );
                      })
                    )}
                  </div>
                </div>
              </>
            ) : (
              <div className="llm-empty-state">{t('models.emptyProviders')}</div>
            )}
          </div>
        </div>
      )}

      {tab === 'models' && (
        <CanonicalModelsTab
          query={canonicalQuery}
          onQueryChange={setCanonicalQuery}
          capTools={capTools}
          onToggleTools={() => setCapTools((v) => !v)}
          capVision={capVision}
          onToggleVision={() => setCapVision((v) => !v)}
          capReasoning={capReasoning}
          onToggleReasoning={() => setCapReasoning((v) => !v)}
          models={canonicalModels}
          onActivateConfigured={handleConfigure}
          onJumpToProvider={(providerId, modelId) => {
            handleSelectProvider(providerId);
            setCustomModelOverride(modelId);
            setTab('providers');
          }}
        />
      )}

      {tab === 'runtime' && (
        <RuntimeModesTab
          catalogUrl={catalogUrlDraft}
          onCatalogUrlChange={setCatalogUrlDraft}
          syncing={syncing}
          saving={saving}
          onRefreshCatalog={handleRefreshCatalog}
          onConfigure={handleConfigure}
        />
      )}
    </div>
  );
}
