import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  Check,
  ChevronDown,
  Cpu,
  KeyRound,
  Search,
  Server,
  SlidersHorizontal,
  Sparkles,
} from 'lucide-react';
import { useShallow } from 'zustand/react/shallow';

import { formatTokens } from '../llm/formatters';
import { ProviderLogo } from '../llm/ProviderLogo';
import { useI18n } from '@agistack/plugin-ui-sdk';
import { useLlmStore } from '../llmStore';

import type { ConfigureLlmProviderRequest } from '@agistack/llm-router-contracts/generated/ConfigureLlmProviderRequest';
import type { ConfigureLlmProviderResponse } from '@agistack/llm-router-contracts/generated/ConfigureLlmProviderResponse';
import type { LlmRouterStatusDto } from '@agistack/llm-router-contracts/generated/LlmRouterStatusDto';
import type { ModelsDevCatalogResponseDto } from '@agistack/llm-router-contracts/generated/ModelsDevCatalogResponseDto';
import type { ModelsDevModelDto } from '@agistack/llm-router-contracts/generated/ModelsDevModelDto';
import type { ModelsDevProviderDetailDto } from '@agistack/llm-router-contracts/generated/ModelsDevProviderDetailDto';
import type { ModelsDevProviderSummaryDto } from '@agistack/llm-router-contracts/generated/ModelsDevProviderSummaryDto';
import type { PluginUiSdk } from '@agistack/plugin-ui-sdk';

const INITIAL_MODELS_PER_PROVIDER = 6;
const FEATURED_PROVIDER_IDS = ['deepseek', 'anthropic', 'openai', 'openrouter', 'google'];

export interface ModelSelectorProps {
  llmSdk: PluginUiSdk;
  onOpenModelsSettings?: () => void;
}

function modelSupportsVision(m: ModelsDevModelDto): boolean {
  return m.input_modalities.some((mod) => mod === 'image' || mod.startsWith('image/'));
}

function pickVisibleModels(
  models: readonly ModelsDevModelDto[],
  activeModelId: string | null,
  defaultModelId: string | null,
  expanded: boolean,
): ModelsDevModelDto[] {
  if (expanded || models.length <= INITIAL_MODELS_PER_PROVIDER) {
    return [...models];
  }
  const pinned: ModelsDevModelDto[] = [];
  const rest: ModelsDevModelDto[] = [];
  for (const m of models) {
    if (m.id === activeModelId || m.id === defaultModelId) {
      pinned.push(m);
    } else {
      rest.push(m);
    }
  }
  return [...pinned, ...rest].slice(0, INITIAL_MODELS_PER_PROVIDER);
}

function formatTriggerTitle(status: LlmRouterStatusDto | null, localEchoLabel: string): string {
  if (!status) return '';
  if (status.provider === 'auto') return 'AutoBroker';
  if (status.provider === 'local') return `${localEchoLabel} (${status.model})`;
  const parts = [`${status.provider_name} · ${status.model}`];
  if (status.context_limit > 0) parts.push(`${formatTokens(status.context_limit)} ctx`);
  if (status.supports_reasoning) parts.push('Reasoning');
  if (status.supports_vision) parts.push('Vision');
  if (status.supports_tools) parts.push('Tools');
  return parts.join(' · ');
}

export function ModelSelector({
  llmSdk,
  onOpenModelsSettings,
}: ModelSelectorProps): React.JSX.Element {
  const { t } = useI18n();
  const routes = llmSdk.routes;
  const { status, revision, fetchStatus, applyConfigureResult, notifyChanged } = useLlmStore(
    useShallow((s) => ({
      status: s.status,
      revision: s.revision,
      fetchStatus: s.fetchStatus,
      applyConfigureResult: s.applyConfigureResult,
      notifyChanged: s.notifyChanged,
    })),
  );

  const [open, setOpen] = useState(false);
  const [placement, setPlacement] = useState<'up' | 'down'>('up');
  const [query, setQuery] = useState('');
  const [catalog, setCatalog] = useState<ModelsDevCatalogResponseDto | null>(null);
  const [detailsByProvider, setDetailsByProvider] = useState<
    Record<string, ModelsDevProviderDetailDto>
  >({});
  const [expandedProviders, setExpandedProviders] = useState<Record<string, boolean>>({});
  const [loadingMenu, setLoadingMenu] = useState(false);
  const [switchingKey, setSwitchingKey] = useState<string | null>(null);
  const [errorMsg, setErrorMsg] = useState<string | null>(null);

  const wrapRef = useRef<HTMLDivElement | null>(null);
  const triggerRef = useRef<HTMLButtonElement | null>(null);
  const searchInputRef = useRef<HTMLInputElement | null>(null);
  const loadedRevisionRef = useRef<number>(-1);

  useEffect(() => {
    void fetchStatus(routes);
  }, [fetchStatus, routes]);

  const loadMenuData = useCallback(async () => {
    setLoadingMenu(true);
    setErrorMsg(null);
    try {
      const [cat] = await Promise.all([
        routes.fetch<ModelsDevCatalogResponseDto>('/catalog?supported_only=true'),
        fetchStatus(routes),
      ]);
      setCatalog(cat);
      loadedRevisionRef.current = useLlmStore.getState().revision;

      const configuredIds = cat.providers
        .filter((p) => p.configured && p.supported && !p.needs_base_url)
        .map((p) => p.id);

      if (configuredIds.length === 0) {
        setDetailsByProvider({});
        return;
      }

      const settled = await Promise.all(
        configuredIds.map((pid) =>
          routes
            .fetch<ModelsDevProviderDetailDto>(`/catalog/providers/${encodeURIComponent(pid)}`)
            .then((detail) => [pid, detail] as const)
            .catch(() => null),
        ),
      );
      const nextDetails: Record<string, ModelsDevProviderDetailDto> = {};
      for (const entry of settled) {
        if (entry) {
          nextDetails[entry[0]] = entry[1];
        }
      }
      setDetailsByProvider(nextDetails);
    } catch {
      // Gracefully keep runtime modes available when catalog is unreachable
    } finally {
      setLoadingMenu(false);
    }
  }, [fetchStatus, routes]);

  useEffect(() => {
    if (!open) return;
    if (loadedRevisionRef.current !== revision || !catalog) {
      void loadMenuData();
    } else {
      void fetchStatus(routes);
    }
  }, [open, revision, catalog, loadMenuData, fetchStatus, routes]);

  useEffect(() => {
    if (!open) return;
    const raf = window.requestAnimationFrame(() => {
      searchInputRef.current?.focus();
    });
    const onPointerDown = (e: MouseEvent): void => {
      if (wrapRef.current && !wrapRef.current.contains(e.target as Node)) {
        setOpen(false);
      }
    };
    const onKeyDown = (e: KeyboardEvent): void => {
      if (e.key === 'Escape') {
        e.preventDefault();
        setOpen(false);
        triggerRef.current?.focus();
      }
    };
    document.addEventListener('mousedown', onPointerDown);
    document.addEventListener('keydown', onKeyDown);
    return () => {
      window.cancelAnimationFrame(raf);
      document.removeEventListener('mousedown', onPointerDown);
      document.removeEventListener('keydown', onKeyDown);
    };
  }, [open]);

  const toggleOpen = (): void => {
    setOpen((prev) => {
      const next = !prev;
      if (next) {
        setQuery('');
        setErrorMsg(null);
        const rect = triggerRef.current?.getBoundingClientRect();
        if (rect && rect.top > 0) {
          const spaceBelow = window.innerHeight - rect.bottom;
          setPlacement(rect.top < 320 && spaceBelow > rect.top + 40 ? 'down' : 'up');
        } else {
          setPlacement('up');
        }
      }
      return next;
    });
  };

  const handleSwitch = async (req: ConfigureLlmProviderRequest, key: string): Promise<void> => {
    setSwitchingKey(key);
    setErrorMsg(null);
    try {
      const res = await routes.fetch<ConfigureLlmProviderResponse>('/configure', {
        method: 'POST',
        body: JSON.stringify(req),
      });
      applyConfigureResult(res);
      setOpen(false);
      void notifyChanged(routes);
    } catch (err) {
      setErrorMsg(err instanceof Error ? err.message : String(err));
    } finally {
      setSwitchingKey(null);
    }
  };

  const configuredProviders = useMemo<ModelsDevProviderSummaryDto[]>(() => {
    if (!catalog) return [];
    return catalog.providers.filter((p) => p.configured && p.supported && !p.needs_base_url);
  }, [catalog]);

  const normalizedQuery = query.trim().toLowerCase();

  const filteredConfiguredGroups = useMemo(() => {
    return configuredProviders
      .map((provider) => {
        const detail = detailsByProvider[provider.id];
        const allModels = detail?.models ?? [];
        const providerMatches =
          !normalizedQuery ||
          provider.id.toLowerCase().includes(normalizedQuery) ||
          provider.name.toLowerCase().includes(normalizedQuery);

        const matchingModels = normalizedQuery
          ? allModels.filter(
              (m) =>
                providerMatches ||
                m.id.toLowerCase().includes(normalizedQuery) ||
                m.name.toLowerCase().includes(normalizedQuery) ||
                (m.family?.toLowerCase().includes(normalizedQuery) ?? false),
            )
          : allModels;

        return {
          provider,
          allCount: matchingModels.length,
          models: normalizedQuery
            ? matchingModels
            : pickVisibleModels(
                matchingModels,
                status?.provider === provider.id ? status.model : null,
                provider.default_model_id,
                Boolean(expandedProviders[provider.id]),
              ),
        };
      })
      .filter((g) => g.models.length > 0 || (!normalizedQuery && g.provider.default_model_id));
  }, [configuredProviders, detailsByProvider, expandedProviders, normalizedQuery, status]);

  const suggestedProviders = useMemo<ModelsDevProviderSummaryDto[]>(() => {
    if (!catalog) return [];
    const unconfigured = catalog.providers.filter(
      (p) => !p.configured && p.supported && !p.needs_base_url,
    );
    if (normalizedQuery) {
      return unconfigured
        .filter(
          (p) =>
            p.id.toLowerCase().includes(normalizedQuery) ||
            p.name.toLowerCase().includes(normalizedQuery) ||
            (p.default_model_id?.toLowerCase().includes(normalizedQuery) ?? false),
        )
        .slice(0, 4);
    }
    if (configuredProviders.length > 0) return [];
    const byId = new Map(unconfigured.map((p) => [p.id, p]));
    const picked: ModelsDevProviderSummaryDto[] = [];
    for (const id of FEATURED_PROVIDER_IDS) {
      const match = byId.get(id);
      if (match) picked.push(match);
    }
    for (const p of unconfigured) {
      if (picked.length >= 4) break;
      if (!picked.some((x) => x.id === p.id)) picked.push(p);
    }
    return picked.slice(0, 4);
  }, [catalog, configuredProviders.length, normalizedQuery]);

  const hasKeyedProvider =
    configuredProviders.some((p) => p.key_source !== 'none') ||
    (status?.configured_providers.length ?? 0) > 0;

  const runtimeModes = useMemo(() => {
    const items = [
      {
        key: 'runtime:auto',
        provider_id: 'auto',
        model: null as string | null,
        base_url: null as string | null,
        title: t('models.autoBrokerTitle'),
        description: hasKeyedProvider
          ? t('models.selector.autoBrokerDesc')
          : t('models.selector.autoBrokerNeedKey'),
        icon: 'sparkles' as const,
        active: status?.provider === 'auto',
        disabled: !hasKeyedProvider,
      },
      {
        key: 'runtime:ollama',
        provider_id: 'ollama',
        model: status?.provider === 'ollama' ? status.model : null,
        base_url: status?.provider === 'ollama' && status.base_url ? status.base_url : null,
        title: t('models.ollamaTitle'),
        description:
          status?.provider === 'ollama' && status.model
            ? `${status.model} · ${status.base_url || '127.0.0.1:11434'}`
            : t('models.selector.ollamaDesc'),
        icon: 'server' as const,
        active: status?.provider === 'ollama',
        disabled: false,
      },
      {
        key: 'runtime:local',
        provider_id: 'local',
        model: 'echo',
        base_url: null as string | null,
        title: t('models.selector.localEcho'),
        description: t('models.selector.localEchoDesc'),
        icon: 'cpu' as const,
        active: status?.provider === 'local',
        disabled: false,
      },
    ];

    if (status?.provider === 'openai_compatible') {
      items.unshift({
        key: 'runtime:openai_compatible',
        provider_id: 'openai_compatible',
        model: status.model,
        base_url: status.base_url || null,
        title: status.model_name || status.model || t('models.customGatewayTitle'),
        description: status.base_url || t('models.selector.customGatewayDesc'),
        icon: 'server' as const,
        active: true,
        disabled: false,
      });
    }

    if (!normalizedQuery) return items;
    return items.filter(
      (item) =>
        item.title.toLowerCase().includes(normalizedQuery) ||
        item.description.toLowerCase().includes(normalizedQuery) ||
        item.provider_id.toLowerCase().includes(normalizedQuery) ||
        (item.model?.toLowerCase().includes(normalizedQuery) ?? false),
    );
  }, [hasKeyedProvider, normalizedQuery, status, t]);

  const hasAnyResults =
    filteredConfiguredGroups.length > 0 ||
    suggestedProviders.length > 0 ||
    runtimeModes.length > 0;

  const triggerLabel = useMemo(() => {
    if (switchingKey) return t('models.selector.switching');
    if (!status) return t('models.selector.placeholder');
    if (status.provider === 'auto') return 'AutoBroker';
    if (status.provider === 'local') return t('models.selector.localEcho');
    return status.model_name || status.model;
  }, [status, switchingKey, t]);

  const showProviderHint =
    Boolean(status) &&
    status?.provider !== 'auto' &&
    status?.provider !== 'local' &&
    status?.provider_name &&
    status.provider_name.toLowerCase() !== triggerLabel.toLowerCase();

  return (
    <div ref={wrapRef} className="model-selector-wrap">
      <button
        ref={triggerRef}
        type="button"
        className={`model-selector-trigger ${open ? 'open' : ''}`}
        data-testid="composer-model-selector"
        aria-haspopup="listbox"
        aria-expanded={open}
        aria-label={t('models.selector.aria')}
        title={formatTriggerTitle(status, t('models.selector.localEcho')) || t('models.selector.aria')}
        onClick={toggleOpen}
      >
        {status?.provider === 'auto' ? (
          <Sparkles size={13} className="model-selector-icon" />
        ) : status?.logo_url ? (
          <ProviderLogo src={status.logo_url} name={status.provider_name} size={14} />
        ) : status?.provider === 'ollama' || status?.provider === 'openai_compatible' ? (
          <Server size={13} className="model-selector-icon" />
        ) : (
          <Cpu size={13} className="model-selector-icon" />
        )}
        <span className="model-selector-label">{triggerLabel}</span>
        {showProviderHint && (
          <span className="model-selector-provider-hint">{status?.provider_name}</span>
        )}
        <ChevronDown
          size={12}
          className={`model-selector-chevron ${open ? 'rotated' : ''}`}
        />
      </button>

      {open && (
        <div
          className={`model-selector-popover placement-${placement}`}
          role="dialog"
          aria-label={t('models.selector.aria')}
          data-testid="composer-model-popover"
        >
          <div className="model-selector-search">
            <Search size={13} className="model-selector-search-icon" />
            <input
              ref={searchInputRef}
              type="text"
              className="model-selector-search-input"
              value={query}
              onChange={(e) => setQuery(e.target.value)}
              placeholder={t('models.selector.searchPlaceholder')}
              aria-label={t('models.selector.searchPlaceholder')}
              data-testid="composer-model-search"
            />
          </div>

          {errorMsg && (
            <div className="model-selector-error" role="alert">
              {errorMsg}
            </div>
          )}

          <div className="model-selector-list" role="listbox">
            {loadingMenu && !catalog && (
              <div className="model-selector-empty">{t('models.selector.loading')}</div>
            )}

            {filteredConfiguredGroups.length > 0 && (
              <div className="model-selector-section">
                <div className="model-selector-section-label">
                  {t('models.selector.configuredSection')}
                </div>
                {filteredConfiguredGroups.map(({ provider, models, allCount }) => {
                  const isExpanded = Boolean(expandedProviders[provider.id]);
                  const hasMore = !normalizedQuery && allCount > INITIAL_MODELS_PER_PROVIDER;
                  const displayModels: ModelsDevModelDto[] =
                    models.length > 0
                      ? models
                      : provider.default_model_id
                        ? [
                            {
                              id: provider.default_model_id,
                              provider_id: provider.id,
                              name: provider.default_model_id,
                              description: null,
                              family: null,
                              canonical_model_id: null,
                              lab: null,
                              lab_logo_url: null,
                              model_type: null,
                              status: null,
                              attachment: false,
                              reasoning: false,
                              tool_call: true,
                              structured_output: null,
                              temperature: null,
                              open_weights: false,
                              knowledge: null,
                              release_date: null,
                              last_updated: null,
                              context_limit: 0,
                              input_limit: null,
                              output_limit: 0,
                              input_modalities: ['text'],
                              output_modalities: ['text'],
                              cost_input: null,
                              cost_output: null,
                              cost_cache_read: null,
                              cost_cache_write: null,
                              cost_reasoning: null,
                            },
                          ]
                        : [];

                  return (
                    <div key={provider.id} className="model-selector-group">
                      <div className="model-selector-group-head">
                        <ProviderLogo src={provider.logo_url} name={provider.name} size={14} />
                        <span className="model-selector-group-name">{provider.name}</span>
                        <span className="model-selector-key-pill">
                          {provider.key_source === 'env'
                            ? provider.env_var_matched || 'ENV'
                            : provider.key_source === 'vault'
                              ? 'Vault'
                              : t('models.selector.localBadge')}
                        </span>
                      </div>
                      {displayModels.map((m) => {
                        const isActive =
                          status?.provider === provider.id && status?.model === m.id;
                        const rowKey = `${provider.id}:${m.id}`;
                        return (
                          <button
                            key={rowKey}
                            type="button"
                            role="option"
                            aria-selected={isActive}
                            className={`model-selector-item ${isActive ? 'active' : ''}`}
                            disabled={switchingKey !== null}
                            data-testid={`model-option-${provider.id}-${m.id}`}
                            onClick={() =>
                              void handleSwitch(
                                {
                                  provider_id: provider.id,
                                  api_key: null,
                                  model: m.id,
                                  base_url: null,
                                  activate: true,
                                },
                                rowKey,
                              )
                            }
                          >
                            <span className="model-selector-item-main">
                              <span className="model-selector-item-title">{m.name}</span>
                              {m.id !== m.name && (
                                <span className="model-selector-item-sub mono">{m.id}</span>
                              )}
                            </span>
                            <span className="model-selector-item-meta">
                              {m.context_limit > 0 && (
                                <span className="model-selector-tag mono">
                                  {formatTokens(m.context_limit)}
                                </span>
                              )}
                              {m.reasoning && (
                                <span className="model-selector-tag">
                                  {t('models.cap.reasoning')}
                                </span>
                              )}
                              {modelSupportsVision(m) && (
                                <span className="model-selector-tag">
                                  {t('models.cap.vision')}
                                </span>
                              )}
                              {isActive && <Check size={13} className="model-selector-check" />}
                            </span>
                          </button>
                        );
                      })}
                      {hasMore && (
                        <button
                          type="button"
                          className="model-selector-more-btn"
                          onClick={() =>
                            setExpandedProviders((prev) => ({
                              ...prev,
                              [provider.id]: !prev[provider.id],
                            }))
                          }
                        >
                          {isExpanded
                            ? t('models.selector.showLess')
                            : t('models.selector.showAll', { count: allCount })}
                        </button>
                      )}
                    </div>
                  );
                })}
              </div>
            )}

            {suggestedProviders.length > 0 && (
              <div className="model-selector-section">
                <div className="model-selector-section-label">
                  {t('models.selector.suggestedSection')}
                </div>
                {configuredProviders.length === 0 && !normalizedQuery && (
                  <div className="model-selector-hint">
                    {t('models.selector.noConfiguredHint')}
                  </div>
                )}
                {suggestedProviders.map((provider) => (
                  <button
                    key={provider.id}
                    type="button"
                    className="model-selector-item suggested"
                    onClick={() => {
                      setOpen(false);
                      onOpenModelsSettings?.();
                    }}
                  >
                    <span className="model-selector-item-lead">
                      <ProviderLogo src={provider.logo_url} name={provider.name} size={15} />
                      <span className="model-selector-item-main">
                        <span className="model-selector-item-title">{provider.name}</span>
                        {provider.default_model_id && (
                          <span className="model-selector-item-sub mono">
                            {provider.default_model_id}
                          </span>
                        )}
                      </span>
                    </span>
                    <span className="model-selector-setkey-pill">
                      <KeyRound size={11} />
                      <span>{t('models.selector.setKey')}</span>
                    </span>
                  </button>
                ))}
              </div>
            )}

            {runtimeModes.length > 0 && (
              <div className="model-selector-section">
                <div className="model-selector-section-label">
                  {t('models.selector.runtimeSection')}
                </div>
                {runtimeModes.map((mode) => (
                  <button
                    key={mode.key}
                    type="button"
                    role="option"
                    aria-selected={mode.active}
                    className={`model-selector-item ${mode.active ? 'active' : ''}`}
                    disabled={mode.disabled || switchingKey !== null}
                    data-testid={`model-option-${mode.provider_id}`}
                    onClick={() =>
                      void handleSwitch(
                        {
                          provider_id: mode.provider_id,
                          api_key: null,
                          model: mode.model,
                          base_url: mode.base_url,
                          activate: true,
                        },
                        mode.key,
                      )
                    }
                  >
                    <span className="model-selector-item-lead">
                      {mode.icon === 'sparkles' ? (
                        <Sparkles size={14} className="model-selector-icon" />
                      ) : mode.icon === 'server' ? (
                        <Server size={14} className="model-selector-icon" />
                      ) : (
                        <Cpu size={14} className="model-selector-icon" />
                      )}
                      <span className="model-selector-item-main">
                        <span className="model-selector-item-title">{mode.title}</span>
                        <span className="model-selector-item-sub">{mode.description}</span>
                      </span>
                    </span>
                    {mode.active && <Check size={13} className="model-selector-check" />}
                  </button>
                ))}
              </div>
            )}

            {!hasAnyResults && !loadingMenu && (
              <div className="model-selector-empty">
                {t('models.selector.noMatches', { query: query.trim() })}
              </div>
            )}
          </div>

          <div className="model-selector-footer">
            <span className="model-selector-footer-meta mono">
              {status && status.context_limit > 0
                ? t('models.selector.ctx', { ctx: formatTokens(status.context_limit) })
                : status
                  ? `${status.provider}/${status.model}`
                  : ''}
            </span>
            {onOpenModelsSettings && (
              <button
                type="button"
                className="model-selector-manage-btn"
                data-testid="composer-manage-models-btn"
                onClick={() => {
                  setOpen(false);
                  onOpenModelsSettings();
                }}
              >
                <SlidersHorizontal size={12} />
                <span>{t('models.selector.manageModels')}</span>
              </button>
            )}
          </div>
        </div>
      )}
    </div>
  );
}
