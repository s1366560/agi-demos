import { render } from '@/integration/render';
import { createPluginUiSdk } from '../../host/PluginUiSdk';
import { act, cleanup, fireEvent, screen, waitFor } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { LlmModelsSettingsPanel } from '@agistack/llm-router-ui';
import { SettingsModal } from '../../host/SettingsModal';
import { localeRuntime } from '../../i18n/localeRuntime';
import * as graph from '@/host/clientBootGraph';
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
      if (path === '/status') return { can_configure:true };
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
        return { ok: true, connection_verified: false, available_models:['discovered'], message: 'Catalog only', latency_ms: 8 };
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
    const providers = await screen.findByTestId('llm-provider-select');
    fireEvent.change(providers, {target:{value:'openrouter'}});
    expect(screen.queryByTestId('llm-tab-runtime')).toBeNull();

    await waitFor(() => {
      expect(screen.getByTestId('llm-model-row-anthropic/claude-sonnet-4.6')).toBeInTheDocument();
    });

    fireEvent.click(screen.getByTestId('llm-test-btn'));
    const catalogOnly = await screen.findByTestId('llm-test-result');
    expect(catalogOnly).toHaveTextContent('Connection unverified');
    expect(catalogOnly).not.toHaveClass('ok');

    fireEvent.click(screen.getByRole('button',{name:'discovered'}));
    const model = screen.getByTestId('llm-model-input');
    expect(model).toHaveValue('discovered');
    fireEvent.change(model, { target: { value: sampleCatalog.providers[1].default_model_id } });

    // 2. Enter only an API key. The catalog supplies the default model.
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
    expect(screen.queryByTestId('llm-api-key-input')).toBeNull();
    expect(screen.getByTestId('llm-provider-item-openrouter')).toBeVisible();

    // 3. Sync models.dev catalog live.
    fireEvent.click(screen.getByTestId('llm-advanced'));
    fireEvent.click(screen.getByTestId('llm-tab-runtime'));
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

  it('loads a single provider on demand, ignores stale detail and probe responses and protects a key draft', async () => {
    let older!: (r: unknown) => void;
    let probe!: (r: unknown) => void;
    const mock = vi.fn(async (path:string) => {
      if (path === '/status') return { can_configure:true };
      if (path === '/catalog') return {...sampleCatalog, llm_intelligence:true, providers:[
        {...sampleCatalog.providers[0], configured:true}, sampleCatalog.providers[1],
      ]};
      if (path === '/catalog/providers/anthropic') return new Promise(r => { older = r; });
      if (path === '/catalog/providers/openrouter') return openRouterDetail;
      if (path === '/test') return new Promise(r => { probe = r; });
      throw new Error('Unexpected route');
    });
    let guard!: () => boolean | string;
    render(<LlmModelsSettingsPanel sdk={createMockSdk(mock)} section={llmSettingsSection}
      onRefreshAssembly={vi.fn()} onSave={vi.fn()} registerCloseGuard={fn => {guard=fn; return () => {};}}/>);
    const configured = await screen.findByTestId('llm-provider-item-anthropic');
    expect(screen.queryByTestId('llm-provider-select')).toBeNull();
    expect(mock.mock.calls.filter(([p]) => p.startsWith('/catalog/providers/'))).toHaveLength(0);
    fireEvent.click(configured);
    fireEvent.change(screen.getByTestId('llm-api-key-input'), {target:{value:'transient'}});
    expect(typeof guard()).toBe('string');
    fireEvent.click(screen.getByTestId('llm-test-btn'));
    const choose = () => fireEvent.change(screen.getByTestId('llm-provider-select'), {target:{value:'openrouter'}});
    choose();
    const cancelDlg = screen.getByRole('dialog');
    fireEvent.click(Array.from(cancelDlg.querySelectorAll('button'))[0]);
    expect(screen.getByTestId('llm-api-key-input')).toHaveValue('transient');
    choose();
    const confirmDlg = screen.getByRole('dialog');
    const confirmBtns = Array.from(confirmDlg.querySelectorAll('button'));
    fireEvent.click(confirmBtns[confirmBtns.length - 1]);
    await screen.findByTestId('llm-model-row-anthropic/claude-sonnet-4.6');
    await act(async () => {
      older(anthropicDetail);
      probe({ok:true, connection_verified:true, available_models:['superseded']});
    });
    expect(screen.getByTestId('llm-provider-select')).toHaveValue('openrouter');
    expect(screen.getByTestId('llm-api-key-input')).toHaveValue('');
    expect(screen.queryByText('superseded')).toBeNull();
    expect(screen.queryByTestId('llm-model-row-claude-sonnet-4-6')).toBeNull();
  });

  it('patches catalog fields only, preserving edits on conflict and merging the latest untouched fields', async () => {
    const onPatch = vi.fn().mockRejectedValueOnce({status:409}).mockResolvedValue(undefined);
    const onReloadConfig = vi.fn().mockResolvedValue({catalog_url:'https://current.example', auto_sync_catalog:false,
      provider:'changed', model:'new', api_key:'[REDACTED]'});
    const onSave = vi.fn();
    const sdk = createMockSdk(async path => {
      if (path === '/status') return {can_configure:true};
      if (path === '/catalog') return {...sampleCatalog,llm_intelligence:true};
      throw new Error('Unexpected route ' + path);
    });
    render(<LlmModelsSettingsPanel sdk={sdk} section={llmSettingsSection} canManageConfig
      onPatch={onPatch} onReloadConfig={onReloadConfig} onRefreshAssembly={vi.fn()} onSave={onSave} />);
    fireEvent.click(await screen.findByTestId('llm-advanced'));
    fireEvent.click(screen.getByTestId('llm-tab-runtime'));
    const url = await screen.findByTestId('models-dev-url-input');
    fireEvent.change(url,{target:{value:'https://pending.example'}});
    const save = screen.getByTestId('llm-catalog-save');
    fireEvent.click(save);
    await screen.findByTestId('llm-catalog-merge');
    expect(url).toHaveValue('https://pending.example');
    expect(onPatch).toHaveBeenCalledTimes(1);
    expect(save).toBeDisabled();
    fireEvent.click(screen.getByTestId('llm-catalog-merge'));
    expect(screen.getByTestId('llm-auto-sync')).not.toBeChecked();
    fireEvent.click(save);
    await waitFor(() => expect(onPatch).toHaveBeenCalledTimes(2));
    expect(onPatch.mock.calls).toEqual([[{catalog_url:'https://pending.example'}],[{catalog_url:'https://pending.example'}]]);
    expect(onSave).not.toHaveBeenCalled();
  });

  it('preserves a pending catalog edit while switching the runtime and checks the newer profile before patching', async () => {
    const onReloadConfig = vi.fn().mockResolvedValue({provider:'auto', model:'auto', catalog_url:'https://models.dev', auto_sync_catalog:true});
    let finish!: () => void;
    const onPatch = vi.fn(() => new Promise<void>(resolve => {finish=resolve;}));
    const configure = vi.fn();
    const sdk = createMockSdk(async (path,init) => {
      if (path === '/status') return {can_configure:true};
      if (path === '/catalog') return {...sampleCatalog,llm_intelligence:true};
      if (path === '/configure') {
        configure(JSON.parse(String(init?.body)));
        return {ok:true, provider_id:'auto',model_id:'auto'};
      }
      throw new Error('Unexpected route ' + path);
    });
    render(<LlmModelsSettingsPanel sdk={sdk} section={llmSettingsSection} canManageConfig
      onPatch={onPatch} onReloadConfig={onReloadConfig} onRefreshAssembly={vi.fn()} onSave={vi.fn()}/>);
    fireEvent.click(await screen.findByTestId('llm-advanced'));
    fireEvent.click(screen.getByTestId('llm-tab-runtime'));
    const toggle = screen.getByTestId('llm-auto-sync');
    fireEvent.click(toggle);
    const activate = screen.getAllByRole('button',{name:'Activate'})[0];
    fireEvent.click(activate);
    const save = screen.getByTestId('llm-catalog-save');
    await waitFor(() => expect(save).toBeEnabled());
    expect(toggle).not.toBeChecked();
    expect(onReloadConfig).toHaveBeenCalledTimes(1);
    expect(configure).toHaveBeenCalledWith({provider_id:'auto', model:null, api_key:null, base_url:null,activate:true});
    fireEvent.click(save);
    expect(onPatch).toHaveBeenCalledWith({auto_sync_catalog:false});
    expect(activate).toBeDisabled();
    expect(configure).toHaveBeenCalledTimes(1);
    await act(async () => finish());
    expect(activate).toBeEnabled();
  });

  it('hides provider controls when provider configuration is unavailable and omits legacy model network tab', async () => {
    render(<LlmModelsSettingsPanel sdk={createMockSdk(async path => path === '/status' ? {can_configure:false} : sampleCatalog)}
      section={llmSettingsSection} onRefreshAssembly={vi.fn()} onSave={vi.fn()} />);
    await screen.findByTestId('llm-active-model');
    expect(screen.queryByTestId('llm-provider-select')).toBeNull();
    expect(screen.queryByTestId('llm-add-provider')).toBeNull();
    fireEvent.click(screen.getByTestId('llm-advanced'));
    expect(screen.queryByTestId('llm-tab-network')).toBeNull();
  });

  it('drops the private draft and cached catalog when read access is revoked in model search', async () => {
    const sdk = createMockSdk(async path => {
      if (path === '/status') return {can_configure:true};
      if (path === '/catalog') return sampleCatalog;
      if (path === '/catalog/providers/anthropic') return anthropicDetail;
      if (path.startsWith('/catalog/models')) throw {status:403};
      throw new Error('Unexpected route ' + path);
    });
    render(<LlmModelsSettingsPanel sdk={sdk} section={llmSettingsSection} onSave={vi.fn()} onRefreshAssembly={vi.fn()}/>);
    fireEvent.change(await screen.findByTestId('llm-api-key-input'),{target:{value:'ephemeral'}});
    fireEvent.click(screen.getByTestId('llm-advanced'));
    fireEvent.click(screen.getByTestId('llm-tab-models'));
    await screen.findByText('Could not load models.');
    expect(screen.queryByTestId('llm-active-model')).toBeNull();
    fireEvent.click(screen.getByTestId('llm-tab-providers'));
    fireEvent.click(screen.getByRole('button',{name:'Refresh'}));
    expect(await screen.findByTestId('llm-api-key-input')).toHaveValue('');
  });

  it('requires a key for a different endpoint and does not forward a typed key there without consent', async () => {
    const sends = vi.fn();
    const sdk = createMockSdk(async path => {
      if (path === '/status') return {can_configure:true};
      if (path === '/catalog') return {
        ...sampleCatalog, llm_intelligence:true, active_provider:'anthropic', active_model:'active',
        providers:[{...sampleCatalog.providers[0],active:true,configured:true,key_source:'vault'}],
      };
      if (path === '/catalog/providers/anthropic') return anthropicDetail;
      if (path === '/configure' || path === '/test') {
        sends(path);
        return {ok:false};
      }
      throw new Error('Unexpected route ' + path);
    });
    render(<LlmModelsSettingsPanel sdk={sdk} section={llmSettingsSection} onSave={vi.fn()} onRefreshAssembly={vi.fn()}/>);
    fireEvent.click(await screen.findByTestId('llm-provider-item-anthropic'));
    const save = screen.getByTestId('llm-save-use-btn');
    const url = screen.getByTestId('llm-base-url');
    expect(save).toBeEnabled();
    fireEvent.change(url,{target:{value:'https://first.example.org/v1'}});
    expect(save).toBeDisabled();
    fireEvent.change(screen.getByTestId('llm-api-key-input'),{target:{value:'ephemeral'}});
    expect(save).toBeEnabled();
    fireEvent.change(url,{target:{value:'https://second.example.org/v1'}});
    fireEvent.click(screen.getByTestId('llm-test-btn'));
    const testDlg = screen.getByRole('dialog');
    expect(testDlg.textContent).toContain('https://second.example.org');
    expect(testDlg.textContent).not.toContain('ephemeral');
    fireEvent.click(Array.from(testDlg.querySelectorAll('button'))[0]);
    fireEvent.click(save);
    const saveCancelDlg = screen.getByRole('dialog');
    expect(saveCancelDlg.textContent).toContain('https://second.example.org');
    expect(saveCancelDlg.textContent).not.toContain('ephemeral');
    fireEvent.click(Array.from(saveCancelDlg.querySelectorAll('button'))[0]);
    expect(sends).not.toHaveBeenCalled();
    fireEvent.click(save);
    const saveConfirmDlg = screen.getByRole('dialog');
    const saveBtns = Array.from(saveConfirmDlg.querySelectorAll('button'));
    fireEvent.click(saveBtns[saveBtns.length - 1]);
    await waitFor(() => expect(sends).toHaveBeenCalledExactlyOnceWith('/configure'));
  });

  it('can revoke an active compatible gateway key even without a catalog entry', async () => {
    const remove = vi.fn();
    const sdk = createMockSdk(async (path, init) => {
      if (path === '/status') return {can_configure:true, configured_providers:['openai_compatible']};
      if (path === '/catalog') return {
        ...sampleCatalog, llm_intelligence:true, active_provider:'openai_compatible',
        active_model:'active', active_base_url:'https://gateway.example.org/v1',
      };
      if (path === '/providers/openai_compatible/key' && init?.method === 'DELETE') {
        remove();
        return {removed:true};
      }
      throw new Error('Unexpected route ' + path);
    });
    render(<LlmModelsSettingsPanel sdk={sdk} section={llmSettingsSection} onSave={vi.fn()} onRefreshAssembly={vi.fn()}/>);
    fireEvent.click(await screen.findByTestId('llm-provider-item-openai_compatible'));
    const forget = screen.getByTestId('llm-remove-key-btn');
    fireEvent.click(forget);
    const cancelDlg = screen.getByRole('dialog');
    expect(cancelDlg.textContent).toContain('all saved keys');
    fireEvent.click(Array.from(cancelDlg.querySelectorAll('button'))[0]);
    expect(remove).not.toHaveBeenCalled();
    fireEvent.click(forget);
    const confirmDlg = screen.getByRole('dialog');
    const btns = Array.from(confirmDlg.querySelectorAll('button'));
    fireEvent.click(btns[btns.length - 1]);
    await waitFor(() => expect(remove).toHaveBeenCalledOnce());
  });

  it.each(['anthropic', 'openai_compatible'])(
    'can remove a custom key for inactive %s without treating it as a default endpoint key', async id => {
      const remove = vi.fn();
      const sdk = createMockSdk(async (path, init) => {
        if (path === '/status') return {
          can_configure:true, configured_providers:[], vault_providers:remove.mock.calls.length ? [] : [id],
        };
        if (path === '/catalog') return {...sampleCatalog, llm_intelligence:true, active_provider:'openrouter'};
        if (path === '/catalog/providers/anthropic') return anthropicDetail;
        if (path === '/providers/' + id + '/key' && init?.method === 'DELETE') {
          remove();
          return {removed:true};
        }
        throw new Error('Unexpected route ' + path);
      });
      render(<LlmModelsSettingsPanel sdk={sdk} section={llmSettingsSection} onSave={vi.fn()} onRefreshAssembly={vi.fn()}/>);
      const row = await screen.findByTestId('llm-provider-item-' + id);
      expect(row).toHaveTextContent(id === 'anthropic' ? 'Anthropic' : 'Custom OpenAI-Compatible Gateway');
      fireEvent.click(row);
      expect(screen.getByTestId('llm-api-key-input')).not.toHaveAttribute('placeholder', 'Saved in Vault');
      expect(screen.getByTestId('llm-save-use-btn')).toBeDisabled();
      fireEvent.click(screen.getByTestId('llm-remove-key-btn'));
      const dlg = screen.getByRole('dialog');
      const btns = Array.from(dlg.querySelectorAll('button'));
      fireEvent.click(btns[btns.length - 1]);
      await waitFor(() => expect(row).not.toBeInTheDocument());
      expect(remove).toHaveBeenCalledOnce();
    },
  );

  it('does not offer to delete an environment-only key for the active compatible gateway', async () => {
    const sdk = createMockSdk(async path => {
      if (path === '/status') return {
        can_configure:true, configured_providers:['openai_compatible'], vault_providers:[],
      };
      if (path === '/catalog') return {
        ...sampleCatalog, llm_intelligence:true, active_provider:'openai_compatible',
        active_model:'active', active_base_url:'https://gateway.example.org/v1',
      };
      throw new Error('Unexpected route ' + path);
    });
    render(<LlmModelsSettingsPanel sdk={sdk} section={llmSettingsSection} onSave={vi.fn()} onRefreshAssembly={vi.fn()}/>);
    fireEvent.click(await screen.findByTestId('llm-provider-item-openai_compatible'));
    expect(screen.getByTestId('llm-api-key-input')).toHaveAttribute('placeholder', 'Configured for this endpoint');
    expect(screen.queryByTestId('llm-remove-key-btn')).toBeNull();
  });

  it('does not offer a stale model after a successful write and failed refresh, or replay the write', async () => {
    let reads = 0;
    let writes = 0;
    const sdk = createMockSdk(async path => {
      if (path === '/status') return {can_configure:true};
      if (path === '/catalog') {
        if (++reads === 1) return sampleCatalog;
        if (reads === 2) throw new Error('offline');
        return {...sampleCatalog, active_provider:'anthropic', active_model:'updated', llm_intelligence:true};
      }
      if (path === '/catalog/providers/anthropic') return anthropicDetail;
      if (path === '/configure') {
        writes++;
        return {ok:true, provider_id:'anthropic', model_id:'updated'};
      }
      throw new Error('Unexpected route ' + path);
    });
    render(<LlmModelsSettingsPanel sdk={sdk} section={llmSettingsSection} onSave={vi.fn()} onRefreshAssembly={vi.fn()}/>);
    fireEvent.change(await screen.findByTestId('llm-api-key-input'),{target:{value:'ephemeral'}});
    fireEvent.click(screen.getByTestId('llm-save-use-btn'));
    const retry = await screen.findByRole('button',{name:'Refresh'});
    expect(screen.queryByTestId('llm-active-model')).toBeNull();
    expect(screen.queryByTestId('llm-add-provider')).toBeNull();
    fireEvent.click(retry);
    expect(await screen.findByTestId('llm-active-model')).toHaveTextContent('updated');
    expect(writes).toBe(1);
    expect(reads).toBe(3);
  });

  it('uses the same editor for Ollama and compatible endpoints without accepting late or private probe errors', async () => {
    const posts:unknown[] = [];
    const sdk = createMockSdk(async (path,init) => {
      if (path === '/status') return {can_configure:true};
      if (path === '/catalog') return sampleCatalog;
      if (path === '/catalog/providers/anthropic') return anthropicDetail;
      if (path === '/test') {
        posts.push(JSON.parse(String(init?.body)));
        if (posts.length === 1) throw new Error('Private probe payload');
        return {ok:true, connection_verified:true, available_models:['detected'], latency_ms:12};
      }
      throw new Error('Unexpected route');
    });
    render(<LlmModelsSettingsPanel sdk={sdk} section={llmSettingsSection} onSave={vi.fn()} onRefreshAssembly={vi.fn()}/>);
    const select = await screen.findByTestId('llm-provider-select');
    fireEvent.change(select,{target:{value:'ollama'}});
    expect(screen.queryByTestId('llm-api-key-input')).toBeNull();
    fireEvent.click(screen.getByTestId('llm-test-btn'));
    expect(await screen.findByTestId('llm-test-result')).toHaveTextContent(/Connection failed/);
    expect(screen.queryByText(/Private probe payload/)).toBeNull();
    fireEvent.change(screen.getByTestId('llm-provider-select'),{target:{value:'openai_compatible'}});
    const save = screen.getByTestId('llm-save-use-btn');
    expect(save).toBeDisabled();
    fireEvent.change(screen.getByTestId('llm-base-url'),{target:{value:'https://example.org/v1'}});
    fireEvent.click(screen.getByTestId('llm-test-btn'));
    expect(await screen.findByTestId('llm-test-result')).toHaveTextContent(/Connection verified/);
    fireEvent.click(screen.getByRole('button',{name:'detected'}));
    expect(screen.getByTestId('llm-model-input')).toHaveValue('detected');
    expect(save).toBeEnabled();
    expect(posts).toEqual([
      {provider:'ollama', model:'llama3.2', api_key:null, base_url:'http://127.0.0.1:11434/v1'},
      {provider:'openai_compatible', model:null, api_key:null, base_url:'https://example.org/v1'},
    ]);
  });

  it('reads back an ambiguous save, redacts errors and clears credentials after a revoked write', async () => {
    let writes = 0;
    let checks = 0;
    const sdk = createMockSdk(async path => {
      if (path === '/status') return {can_configure:true};
      if (path === '/catalog') { checks++; return sampleCatalog; }
      if (path === '/catalog/providers/anthropic') return anthropicDetail;
      if (path === '/configure') {
        writes++;
        if (writes === 1) throw new Error('Private save payload');
        throw {status:403};
      }
      throw new Error('Unexpected route');
    });
    render(<LlmModelsSettingsPanel sdk={sdk} section={llmSettingsSection} onSave={vi.fn()} onRefreshAssembly={vi.fn()}/>);
    fireEvent.change(await screen.findByTestId('llm-api-key-input'),{target:{value:'transient'}});
    const submit = screen.getByTestId('llm-save-use-btn');
    fireEvent.click(submit);
    const merge = await screen.findByRole('button',{name:'Review my changes'});
    expect(checks).toBe(2);
    expect(writes).toBe(1);
    expect(submit).toBeDisabled();
    expect(screen.queryByText(/Private save payload/)).toBeNull();
    fireEvent.click(merge);
    expect(screen.getByTestId('llm-api-key-input')).toHaveValue('transient');
    fireEvent.click(submit);
    await waitFor(() => expect(screen.queryByTestId('llm-api-key-input')).toBeNull());
    expect(writes).toBe(2);
  });

  it('mounts authorized agistack.llm-router:models-config settings_view inside SettingsModal', async () => {
    const moduleUrl = '/api/v1/plugins/agistack.llm-router/assets/ui/client.mjs';
    const entry = vi.spyOn(graph, 'loadClientEntry').mockResolvedValue({
      exports: await import('@agistack/llm-router-ui'), config: {}, moduleUrl, version: '0.3.0',
    });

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
        sections={[{ ...llmSettingsSection, settings_module_url: moduleUrl,
          settings_view: { ...llmSettingsSection.settings_view!, entry: 'ui/client.mjs' } }]}
        principal={null}
        profile="desktop"
        onClose={vi.fn()}
        onNavigateView={vi.fn()}
        onNotify={vi.fn()}
        onRefreshAssembly={vi.fn().mockResolvedValue(undefined)}
      />,
    );

    expect(await screen.findByTestId('llm-models-settings-panel')).toBeInTheDocument();
    expect(entry.mock.calls[0].slice(0, 2)).toEqual(['agistack.llm-router', moduleUrl]);
  });
});
