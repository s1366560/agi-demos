import { act, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { ModelSelector } from '@/components/composer/ModelSelector';
import { localeRuntime } from '@/i18n/localeRuntime';
import { apiClient } from '@/services/apiClient';
import { useLlmStore } from '@/stores/llmStore';

import type { ConfigureLlmProviderResponse } from '@/generated/ConfigureLlmProviderResponse';
import type { LlmRouterStatusDto } from '@/generated/LlmRouterStatusDto';
import type { ModelsDevCatalogResponseDto } from '@/generated/ModelsDevCatalogResponseDto';
import type { ModelsDevProviderDetailDto } from '@/generated/ModelsDevProviderDetailDto';

const activeDeepSeekStatus: LlmRouterStatusDto = {
  provider: 'deepseek',
  provider_name: 'DeepSeek',
  logo_url: 'https://models.dev/logos/deepseek.svg',
  model: 'deepseek-chat',
  model_name: 'DeepSeek Chat',
  base_url: 'https://api.deepseek.com',
  llm_intelligence: true,
  context_limit: 128000,
  output_limit: 8192,
  supports_vision: false,
  supports_tools: true,
  supports_reasoning: false,
  configured_providers: ['deepseek'],
  catalog_source: 'builtin',
  catalog_synced_at_ms: null,
};

const localEchoStatus: LlmRouterStatusDto = {
  provider: 'local',
  provider_name: 'local',
  logo_url: null,
  model: 'echo',
  model_name: 'echo',
  base_url: '',
  llm_intelligence: false,
  context_limit: 0,
  output_limit: 0,
  supports_vision: false,
  supports_tools: false,
  supports_reasoning: false,
  configured_providers: [],
  catalog_source: 'builtin',
  catalog_synced_at_ms: null,
};

const configuredCatalog: ModelsDevCatalogResponseDto = {
  status: {
    source: 'builtin',
    base_url: 'https://models.dev',
    synced_at_ms: null,
    provider_count: 2,
    model_count: 4,
    canonical_model_count: 2,
    last_error: null,
  },
  active_provider: 'deepseek',
  active_model: 'deepseek-chat',
  active_base_url: 'https://api.deepseek.com',
  llm_intelligence: true,
  providers: [
    {
      id: 'deepseek',
      name: 'DeepSeek',
      logo_url: 'https://models.dev/logos/deepseek.svg',
      doc: 'https://api-docs.deepseek.com',
      api: 'https://api.deepseek.com',
      npm: '@ai-sdk/deepseek',
      env: ['DEEPSEEK_API_KEY'],
      protocol: 'openai_compatible',
      supported: true,
      needs_api_key: true,
      needs_base_url: false,
      model_count: 2,
      default_model_id: 'deepseek-chat',
      configured: true,
      key_source: 'vault',
      env_var_matched: null,
      active: true,
    },
    {
      id: 'anthropic',
      name: 'Anthropic',
      logo_url: 'https://models.dev/logos/anthropic.svg',
      doc: 'https://docs.anthropic.com',
      api: 'https://api.anthropic.com',
      npm: '@ai-sdk/anthropic',
      env: ['ANTHROPIC_API_KEY'],
      protocol: 'anthropic',
      supported: true,
      needs_api_key: true,
      needs_base_url: false,
      model_count: 2,
      default_model_id: 'claude-sonnet-4-6',
      configured: false,
      key_source: 'none',
      env_var_matched: null,
      active: false,
    },
  ],
};

const deepSeekDetail: ModelsDevProviderDetailDto = {
  provider: configuredCatalog.providers[0],
  models: [
    {
      id: 'deepseek-chat',
      provider_id: 'deepseek',
      name: 'DeepSeek Chat',
      description: 'Fast coding model',
      family: 'deepseek-v3',
      canonical_model_id: 'deepseek/deepseek-chat',
      lab: 'deepseek',
      lab_logo_url: null,
      model_type: null,
      status: null,
      attachment: false,
      reasoning: false,
      tool_call: true,
      structured_output: true,
      temperature: true,
      open_weights: true,
      knowledge: null,
      release_date: '2025-12-01',
      last_updated: '2025-12-01',
      context_limit: 128000,
      input_limit: null,
      output_limit: 8192,
      input_modalities: ['text'],
      output_modalities: ['text'],
      cost_input: 0.27,
      cost_output: 1.1,
      cost_cache_read: null,
      cost_cache_write: null,
      cost_reasoning: null,
    },
    {
      id: 'deepseek-reasoner',
      provider_id: 'deepseek',
      name: 'DeepSeek Reasoner',
      description: 'Chain-of-thought reasoning model',
      family: 'deepseek-r1',
      canonical_model_id: 'deepseek/deepseek-reasoner',
      lab: 'deepseek',
      lab_logo_url: null,
      model_type: null,
      status: null,
      attachment: false,
      reasoning: true,
      tool_call: true,
      structured_output: true,
      temperature: false,
      open_weights: true,
      knowledge: null,
      release_date: '2025-12-01',
      last_updated: '2025-12-01',
      context_limit: 128000,
      input_limit: null,
      output_limit: 16384,
      input_modalities: ['text'],
      output_modalities: ['text'],
      cost_input: 0.55,
      cost_output: 2.19,
      cost_cache_read: null,
      cost_cache_write: null,
      cost_reasoning: null,
    },
  ],
};

describe('ModelSelector', () => {
  beforeEach(() => {
    localeRuntime.setLocale('en');
    act(() => {
      useLlmStore.getState().reset();
    });
  });

  afterEach(() => {
    vi.restoreAllMocks();
    act(() => {
      useLlmStore.getState().reset();
    });
  });

  it('loads active status, lists configured models, filters by search, and switches active model', async () => {
    const updatedStatus: LlmRouterStatusDto = {
      ...activeDeepSeekStatus,
      model: 'deepseek-reasoner',
      model_name: 'DeepSeek Reasoner',
      supports_reasoning: true,
    };

    let switched = false;
    vi.spyOn(apiClient, 'getLlmStatus').mockImplementation(async () =>
      switched ? updatedStatus : activeDeepSeekStatus,
    );
    vi.spyOn(apiClient, 'getLlmCatalog').mockResolvedValue(configuredCatalog);
    vi.spyOn(apiClient, 'getLlmCatalogProvider').mockResolvedValue(deepSeekDetail);
    const configureSpy = vi.spyOn(apiClient, 'configureLlmProvider').mockImplementation(async () => {
      switched = true;
      const res: ConfigureLlmProviderResponse = {
        ok: true,
        provider_id: 'deepseek',
        provider_name: 'DeepSeek',
        model_id: 'deepseek-reasoner',
        model_name: 'DeepSeek Reasoner',
        base_url: 'https://api.deepseek.com',
        llm_intelligence: true,
        key_saved: false,
        key_source: 'vault',
        message: 'Active model switched to DeepSeek (deepseek-reasoner).',
      };
      return res;
    });

    render(<ModelSelector onOpenModelsSettings={vi.fn()} />);

    const trigger = screen.getByTestId('composer-model-selector');
    await waitFor(() => {
      expect(trigger).toHaveTextContent('DeepSeek Chat');
    });

    fireEvent.click(trigger);

    await waitFor(() => {
      expect(screen.getByTestId('model-option-deepseek-deepseek-reasoner')).toBeInTheDocument();
    });

    const searchInput = screen.getByTestId('composer-model-search');
    fireEvent.change(searchInput, { target: { value: 'reasoner' } });
    expect(screen.queryByTestId('model-option-deepseek-deepseek-chat')).not.toBeInTheDocument();
    expect(screen.getByTestId('model-option-deepseek-deepseek-reasoner')).toBeInTheDocument();

    fireEvent.click(screen.getByTestId('model-option-deepseek-deepseek-reasoner'));

    await waitFor(() => {
      expect(configureSpy).toHaveBeenCalledWith({
        provider_id: 'deepseek',
        api_key: null,
        model: 'deepseek-reasoner',
        base_url: null,
        activate: true,
      });
    });

    await waitFor(() => {
      expect(screen.queryByTestId('composer-model-popover')).not.toBeInTheDocument();
      expect(screen.getByTestId('composer-model-selector')).toHaveTextContent('DeepSeek Reasoner');
    });
  });

  it('shows suggested providers and disables AutoBroker when no cloud keys are configured', async () => {
    const onOpenModelsSettings = vi.fn();
    vi.spyOn(apiClient, 'getLlmStatus').mockResolvedValue(localEchoStatus);
    vi.spyOn(apiClient, 'getLlmCatalog').mockResolvedValue({
      ...configuredCatalog,
      active_provider: 'local',
      active_model: 'echo',
      llm_intelligence: false,
      providers: configuredCatalog.providers.map((p) => ({
        ...p,
        configured: false,
        key_source: 'none',
        active: false,
      })),
    });

    render(<ModelSelector onOpenModelsSettings={onOpenModelsSettings} />);

    const trigger = screen.getByTestId('composer-model-selector');
    await waitFor(() => {
      expect(trigger).toHaveTextContent('Local Echo');
    });

    fireEvent.click(trigger);

    await waitFor(() => {
      expect(screen.getByTestId('model-option-auto')).toBeDisabled();
      expect(screen.getByTestId('model-option-local')).toHaveAttribute('aria-selected', 'true');
    });

    fireEvent.click(screen.getByTestId('composer-manage-models-btn'));
    expect(onOpenModelsSettings).toHaveBeenCalledTimes(1);
    expect(screen.queryByTestId('composer-model-popover')).not.toBeInTheDocument();
  });

  it('degrades gracefully when llm-router status endpoint is unavailable and closes on Escape', async () => {
    vi.spyOn(apiClient, 'getLlmStatus').mockRejectedValue(new Error('plugin disabled'));
    vi.spyOn(apiClient, 'getLlmCatalog').mockRejectedValue(new Error('plugin disabled'));

    render(<ModelSelector />);

    const trigger = screen.getByTestId('composer-model-selector');
    await waitFor(() => {
      expect(trigger).toHaveTextContent('Select model');
    });

    fireEvent.click(trigger);
    expect(screen.getByTestId('composer-model-popover')).toBeInTheDocument();
    await waitFor(() => {
      expect(screen.getByTestId('model-option-local')).toBeInTheDocument();
      expect(screen.queryByText('Loading models...')).not.toBeInTheDocument();
    });

    fireEvent.keyDown(document, { key: 'Escape' });
    expect(screen.queryByTestId('composer-model-popover')).not.toBeInTheDocument();
  });
});
