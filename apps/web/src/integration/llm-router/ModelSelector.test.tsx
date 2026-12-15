import { render, testSdk } from '@/integration/render';
import { act, fireEvent, screen, waitFor } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { ModelSelector } from '@agistack/llm-router-ui/selector';
import { localeRuntime } from '../../i18n/localeRuntime';
import { useLlmStore } from '@agistack/llm-router-ui/testing';

import type { ConfigureLlmProviderResponse } from '@agistack/llm-router-contracts/generated/ConfigureLlmProviderResponse';
import type { LlmRouterStatusDto } from '@agistack/llm-router-contracts/generated/LlmRouterStatusDto';
import type { ModelsDevCatalogResponseDto } from '@agistack/llm-router-contracts/generated/ModelsDevCatalogResponseDto';
import type { ModelsDevProviderDetailDto } from '@agistack/llm-router-contracts/generated/ModelsDevProviderDetailDto';

function jsonRes(body: unknown, status = 200): Response {
  return {
    ok: status >= 200 && status < 300,
    status,
    statusText: status === 200 ? 'OK' : 'Error',
    json: async () => body,
    text: async () => JSON.stringify(body),
  } as unknown as Response;
}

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
  const origFetch = globalThis.fetch;

  beforeEach(() => {
    localeRuntime.setLocale('en');
    act(() => {
      useLlmStore.getState().reset();
    });
  });

  afterEach(() => {
    globalThis.fetch = origFetch;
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
    const configureBodies: unknown[] = [];

    globalThis.fetch = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      const method = (init?.method ?? 'GET').toUpperCase();
      if (url === '/api/v1/p/agistack.llm-router/status' && method === 'GET') {
        return jsonRes(switched ? updatedStatus : activeDeepSeekStatus);
      }
      if (url === '/api/v1/p/agistack.llm-router/catalog?supported_only=true' && method === 'GET') {
        return jsonRes(configuredCatalog);
      }
      if (url === '/api/v1/p/agistack.llm-router/catalog/providers/deepseek' && method === 'GET') {
        return jsonRes(deepSeekDetail);
      }
      if (url === '/api/v1/p/agistack.llm-router/configure' && method === 'POST') {
        configureBodies.push(JSON.parse(String(init?.body ?? '{}')));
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
        return jsonRes(res);
      }
      return jsonRes({}, 404);
    }) as unknown as typeof fetch;

    render(<ModelSelector llmSdk={testSdk('llm-router')} onOpenModelsSettings={vi.fn()} />);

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
      expect(configureBodies).toEqual([
        {
          provider_id: 'deepseek',
          api_key: null,
          model: 'deepseek-reasoner',
          base_url: null,
          activate: true,
        },
      ]);
    });

    await waitFor(() => {
      expect(screen.queryByTestId('composer-model-popover')).not.toBeInTheDocument();
      expect(screen.getByTestId('composer-model-selector')).toHaveTextContent('DeepSeek Reasoner');
    });
  });

  it('shows suggested providers and disables AutoBroker when no cloud keys are configured', async () => {
    const onOpenModelsSettings = vi.fn();
    globalThis.fetch = vi.fn(async (input: RequestInfo | URL) => {
      const url = String(input);
      if (url === '/api/v1/p/agistack.llm-router/status') {
        return jsonRes(localEchoStatus);
      }
      if (url === '/api/v1/p/agistack.llm-router/catalog?supported_only=true') {
        return jsonRes({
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
      }
      return jsonRes({}, 404);
    }) as unknown as typeof fetch;

    render(<ModelSelector llmSdk={testSdk('llm-router')} onOpenModelsSettings={onOpenModelsSettings} />);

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
    globalThis.fetch = vi.fn(async () => jsonRes('plugin disabled', 503)) as unknown as typeof fetch;

    render(<ModelSelector llmSdk={testSdk('llm-router')} />);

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
