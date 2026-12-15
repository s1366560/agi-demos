import { render } from '@/integration/render';
import { createPluginUiSdk } from '../../host/PluginUiSdk';
import { cleanup, fireEvent, screen, waitFor } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { LlmModelsSettingsPanel } from '@agistack/llm-router-ui';
import { SettingsModal } from '../../host/SettingsModal';
import { localeRuntime } from '../../i18n/localeRuntime';
import { registerPackagedClientPlugins } from '@/plugins/packages';
import type { PluginUiSdk } from '../../host/PluginUiSdk';

import type { ConfigureLlmProviderResponse } from '@agistack/llm-router-contracts/generated/ConfigureLlmProviderResponse';
import type { ModelsDevCanonicalModelDto } from '@agistack/llm-router-contracts/generated/ModelsDevCanonicalModelDto';
import type { ModelsDevCatalogResponseDto } from '@agistack/llm-router-contracts/generated/ModelsDevCatalogResponseDto';
import type { ModelsDevCatalogStatusDto } from '@agistack/llm-router-contracts/generated/ModelsDevCatalogStatusDto';
import type { ModelsDevProviderDetailDto } from '@agistack/llm-router-contracts/generated/ModelsDevProviderDetailDto';
import type { UiAssemblySettingsSectionDto } from '@/generated/UiAssemblySettingsSectionDto';

const sampleCatalog: ModelsDevCatalogResponseDto = {
  status: {
    source: 'builtin',
    base_url: 'https://models.dev',
    synced_at_ms: null,
    provider_count: 20,
    model_count: 42,
    canonical_model_count: 14,
    last_error: null,
  },
  active_provider: 'local',
  active_model: 'echo',
  active_base_url: '',
  llm_intelligence: false,
  providers: [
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
      model_count: 4,
      default_model_id: 'claude-sonnet-4-6',
      configured: false,
      key_source: 'none',
      env_var_matched: null,
      active: false,
    },
    {
      id: 'openrouter',
      name: 'OpenRouter',
      logo_url: 'https://models.dev/logos/openrouter.svg',
      doc: 'https://openrouter.ai/models',
      api: 'https://openrouter.ai/api/v1',
      npm: '@openrouter/ai-sdk-provider',
      env: ['OPENROUTER_API_KEY'],
      protocol: 'openai_compatible',
      supported: true,
      needs_api_key: true,
      needs_base_url: false,
      model_count: 4,
      default_model_id: 'anthropic/claude-sonnet-4.6',
      configured: false,
      key_source: 'none',
      env_var_matched: null,
      active: false,
    },
  ],
};

const openRouterDetail: ModelsDevProviderDetailDto = {
  provider: sampleCatalog.providers[1],
  models: [
    {
      id: 'anthropic/claude-sonnet-4.6',
      provider_id: 'openrouter',
      name: 'Claude Sonnet 4.6',
      description: 'Claude Sonnet 4.6 routed via OpenRouter',
      family: 'claude-sonnet',
      canonical_model_id: 'anthropic/claude-sonnet-4-6',
      lab: 'anthropic',
      lab_logo_url: 'https://models.dev/logos/labs/anthropic.svg',
      model_type: null,
      status: null,
      attachment: true,
      reasoning: true,
      tool_call: true,
      structured_output: true,
      temperature: true,
      open_weights: false,
      knowledge: '2025-11',
      release_date: '2026-02-17',
      last_updated: '2026-02-17',
      context_limit: 200000,
      input_limit: null,
      output_limit: 64000,
      input_modalities: ['text', 'image', 'pdf'],
      output_modalities: ['text'],
      cost_input: 3.0,
      cost_output: 15.0,
      cost_cache_read: 0.3,
      cost_cache_write: null,
      cost_reasoning: null,
    },
  ],
};

const anthropicDetail: ModelsDevProviderDetailDto = {
  provider: sampleCatalog.providers[0],
  models: [
    {
      id: 'claude-sonnet-4-6',
      provider_id: 'anthropic',
      name: 'Claude Sonnet 4.6',
      description: 'Balanced intelligence and coding',
      family: 'claude-sonnet',
      canonical_model_id: 'anthropic/claude-sonnet-4-6',
      lab: 'anthropic',
      lab_logo_url: 'https://models.dev/logos/labs/anthropic.svg',
      model_type: null,
      status: null,
      attachment: true,
      reasoning: true,
      tool_call: true,
      structured_output: true,
      temperature: true,
      open_weights: false,
      knowledge: '2025-11',
      release_date: '2026-02-17',
      last_updated: '2026-02-17',
      context_limit: 200000,
      input_limit: null,
      output_limit: 64000,
      input_modalities: ['text', 'image', 'pdf'],
      output_modalities: ['text'],
      cost_input: 3.0,
      cost_output: 15.0,
      cost_cache_read: 0.3,
      cost_cache_write: 3.75,
      cost_reasoning: null,
    },
  ],
};

const canonicalEntries: ModelsDevCanonicalModelDto[] = [
  {
    id: 'anthropic/claude-sonnet-4-6',
    name: 'Claude Sonnet 4.6',
    description: 'Balanced intelligence and coding',
    lab: 'anthropic',
    lab_logo_url: 'https://models.dev/logos/labs/anthropic.svg',
    family: 'claude-sonnet',
    reasoning: true,
    tool_call: true,
    attachment: true,
    open_weights: false,
    context_limit: 200000,
    output_limit: 64000,
    providers: [
      {
        provider_id: 'openrouter',
        provider_name: 'OpenRouter',
        provider_logo_url: 'https://models.dev/logos/openrouter.svg',
        model_id: 'anthropic/claude-sonnet-4.6',
        configured: false,
        supported: true,
        cost_input: 3.0,
        cost_output: 15.0,
        context_limit: 200000,
        output_limit: 64000,
      },
    ],
  },
];

const llmSettingsSection: UiAssemblySettingsSectionDto = {
  plugin_id: 'agistack.llm-router',
  plugin_name: 'LLM Providers & Models.dev Catalog',
  description: 'Configure any models.dev provider with just an API key.',
  scope: 'tenant',
  category: 'models',
  schema: { type: 'object', properties: {} },
  ui_schema: {},
  secret_fields: ['api_key'],
  value: { provider: 'local', model: 'echo' },
  settings_view: {
    id: 'models-config',
    title: 'Models & Providers',
    description: 'Browse models.dev providers and models',
    icon: 'cpu',
    nav_group: 'settings',
    order: 10,
    chrome: 'standard',
    renderer: 'client_module',
    entry: null,
    declarative_spec: null,
  },
  settings_asset_url: null,
};

function createMockSdk(fetchImpl: (path: string, init?: RequestInit) => Promise<unknown>): PluginUiSdk {
  const base = createPluginUiSdk('demo.plugin', { getPrincipal: () => null, navigate: vi.fn(), notify: vi.fn() });
  return {
    ...base,
    pluginId: 'agistack.llm-router',
    routes: {
      ...base.routes,
      url: (p) => `/api/v1/p/agistack.llm-router${p}`,
      fetch: <T,>(p: string, init?: RequestInit) => fetchImpl(p, init) as Promise<T>,
    },
    assets: { url: (p) => p },
    events: {
      publish: vi.fn().mockResolvedValue({ delivered: 1 }),
      subscribe: vi.fn(() => () => {}),
    },
    settings: {
      get: vi.fn().mockResolvedValue({}),
      update: vi.fn().mockResolvedValue({}),
    },
    ui: { ...base.ui,
      navigate: vi.fn(),
      notify: vi.fn(),
    },
    auth: {
      getPrincipal: () => null,
    },
  };
}

describe('LlmModelsSettingsPanel (models.dev zero-friction API key setup)', () => {
  afterEach(() => {
    cleanup();
    vi.restoreAllMocks();
    localeRuntime.setLocale('en');
  });

  it('loads models.dev providers, configures OpenRouter with API key only, refreshes catalog, and searches canonical models', async () => {
    let activeProvider = 'local';
    let activeModel = 'echo';
    let openRouterConfigured = false;
    let source: 'builtin' | 'live' = 'builtin';

    const fetchMock = vi.fn(async (path: string, init?: RequestInit): Promise<unknown> => {
      if (path === '/catalog') {
        return {
          ...sampleCatalog,
          status: { ...sampleCatalog.status, source },
          active_provider: activeProvider,
          active_model: activeModel,
          llm_intelligence: activeProvider !== 'local',
          providers: sampleCatalog.providers.map((p) =>
            p.id === 'openrouter'
              ? {
                  ...p,
                  configured: openRouterConfigured,
                  key_source: openRouterConfigured ? 'vault' : 'none',
                  active: activeProvider === 'openrouter',
                }
              : { ...p, active: activeProvider === p.id },
          ),
        } satisfies ModelsDevCatalogResponseDto;
      }
      if (path === '/catalog/providers/anthropic') {
        return anthropicDetail;
      }
      if (path === '/catalog/providers/openrouter') {
        return {
          ...openRouterDetail,
          provider: {
            ...openRouterDetail.provider,
            configured: openRouterConfigured,
            key_source: openRouterConfigured ? 'vault' : 'none',
            active: activeProvider === 'openrouter',
          },
        } satisfies ModelsDevProviderDetailDto;
      }
      if (path.startsWith('/catalog/models')) {
        return canonicalEntries;
      }
      if (path === '/test' && init?.method === 'POST') {
        return { ok: true, connection_verified: false, message: 'Catalog only', latency_ms: 8 };
      }
      if (path === '/configure' && init?.method === 'POST') {
        const body = JSON.parse(String(init.body)) as { provider_id: string; api_key: string | null };
        expect(body.provider_id).toBe('openrouter');
        expect(body.api_key).toBe('sk-or-only-key-123');
        activeProvider = 'openrouter';
        activeModel = 'anthropic/claude-sonnet-4.6';
        openRouterConfigured = true;
        return {
          ok: true,
          provider_id: 'openrouter',
          provider_name: 'OpenRouter',
          model_id: 'anthropic/claude-sonnet-4.6',
          model_name: 'Claude Sonnet 4.6',
          base_url: 'https://openrouter.ai/api/v1',
          llm_intelligence: true,
          key_saved: true,
          key_source: 'vault',
          message: 'Active model switched to OpenRouter (anthropic/claude-sonnet-4.6).',
        } satisfies ConfigureLlmProviderResponse;
      }
      if (path === '/catalog/refresh' && init?.method === 'POST') {
        source = 'live';
        return {
          ...sampleCatalog.status,
          source: 'live',
          synced_at_ms: 1_760_000_000_000,
          provider_count: 95,
          model_count: 1200,
        } satisfies ModelsDevCatalogStatusDto;
      }
      throw new Error(`Unexpected path: ${path}`);
    });

    const sdk = createMockSdk(fetchMock);
    const onRefreshAssembly = vi.fn().mockResolvedValue(undefined);

    render(
      <LlmModelsSettingsPanel
        sdk={sdk}
        section={llmSettingsSection}
        onSave={vi.fn().mockResolvedValue(undefined)}
        onRefreshAssembly={onRefreshAssembly}
      />,
    );

    // 1. Wait for catalog to render and select OpenRouter.
    const openRouterBtn = await screen.findByTestId('llm-provider-item-openrouter');
    fireEvent.click(openRouterBtn);

    await waitFor(() => {
      expect(screen.getByTestId('llm-model-row-anthropic/claude-sonnet-4.6')).toBeInTheDocument();
    });

    fireEvent.click(screen.getByTestId('llm-test-btn'));
    const catalogOnly = await screen.findByTestId('llm-test-result');
    expect(catalogOnly).toHaveTextContent('Connection unverified');
    expect(catalogOnly).not.toHaveClass('ok');

    // 2. Enter ONLY API key and click Save Key & Use Provider.
    const keyInput = screen.getByTestId('llm-api-key-input');
    fireEvent.change(keyInput, { target: { value: 'sk-or-only-key-123' } });
    fireEvent.click(screen.getByTestId('llm-save-use-btn'));

    await waitFor(() => {
      expect(screen.getByTestId('llm-active-model')).toHaveTextContent(
        'anthropic/claude-sonnet-4.6',
      );
      expect(onRefreshAssembly).toHaveBeenCalledTimes(1);
    });
    // Input is cleared after saving for secret hygiene.
    expect(screen.getByTestId('llm-api-key-input')).toHaveValue('');

    // 3. Sync models.dev catalog live.
    fireEvent.click(screen.getByTestId('models-dev-sync-btn'));
    await waitFor(() => {
      expect(screen.getByTestId('models-dev-source-badge')).toHaveTextContent(/Live/i);
    });

    // 4. Switch to All Models (provider-agnostic canonical catalog).
    fireEvent.click(screen.getByTestId('llm-tab-models'));
    await waitFor(() => {
      expect(screen.getByTestId('llm-canonical-models-pane')).toBeInTheDocument();
      expect(screen.getByText('anthropic/claude-sonnet-4-6')).toBeInTheDocument();
    });
  });

  it('mounts registered agistack.llm-router:models-config settings_view inside SettingsModal', async () => {
    registerPackagedClientPlugins();

    vi.spyOn(globalThis, 'fetch').mockImplementation(async (input) => {
      const url = typeof input === 'string' ? input : input.toString();
      if (url.includes('/catalog/providers/')) {
        return new Response(JSON.stringify(anthropicDetail), {
          status: 200,
          headers: { 'content-type': 'application/json' },
        });
      }
      return new Response(JSON.stringify(sampleCatalog), {
        status: 200,
        headers: { 'content-type': 'application/json' },
      });
    });

    render(
      <SettingsModal
        open
        initialCategory="models"
        sections={[llmSettingsSection]}
        principal={null}
        profile="desktop"
        onClose={vi.fn()}
        onNavigateView={vi.fn()}
        onNotify={vi.fn()}
        onRefreshAssembly={vi.fn().mockResolvedValue(undefined)}
      />,
    );

    expect(await screen.findByTestId('llm-models-settings-panel')).toBeInTheDocument();
  });
});
