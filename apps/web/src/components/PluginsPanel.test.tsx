import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';

import { PluginsPanel } from '@/components/PluginsPanel';
import { hostApiClient } from '@/services/hostApiClient';
import { SlotHost, SlotRegistry, SlotRegistryProvider } from '@/slots/SlotRegistry';

import type { MarketSearchResponseDto } from '@/generated/MarketSearchResponseDto';
import type { PluginDiagnosticsDto } from '@/generated/PluginDiagnosticsDto';
import type { PluginInspectDto } from '@/generated/PluginInspectDto';
import type { PluginOverviewDto } from '@/generated/PluginOverviewDto';
import type { PluginTaskDto } from '@/generated/PluginTaskDto';

describe('PluginsPanel (Zero-Privilege Schema v2 Plugin Hub)', () => {
  const sampleOverview: PluginOverviewDto = {
    plugins: [
      {
        id: 'agistack.llm-router',
        name: 'LLM Router & Providers',
        version: '0.2.0',
        description: 'Zero-privilege native LLM routing plugin',
        kind: 'native_module',
        source: 'packaged',
        state: 'active',
        enabled: true,
        listed_by_default: true,
        provides: ['llm.complete', 'llm.router'],
        dependencies: [],
        dependents: ['agistack.agent-runtime'],
        tools: [],
        permissions_required: ['events.handle:llm.*', 'secrets.read'],
        permissions_granted: ['events.handle:llm.*', 'secrets.read'],
        declared_permissions: [
          { id: 'llm:invoke', description: 'Invoke LLM completion', default_roles: ['member'] },
        ],
        routes: [
          {
            response_mode: 'unary',
            method: 'POST',
            path: '/test',
            auth: 'authenticated',
            permission: null,
            description: 'Test provider connectivity',
          },
        ],
        ui_views: [],
        ui_slots: [],
        ui_commands: [],
        settings_scope: 'tenant',
        config_schema: {
          type: 'object',
          properties: {
            provider: { type: 'string', title: 'Provider' },
          },
        },
        ui_schema: {},
        secret_fields: ['api_key'],
        config: { provider: 'openai' },
        compatibility: {
          state: 'compatible',
          host_api_version: '0.2.0',
          required_engine: '^0.2.0',
          current_platform: 'linux',
          reason: null,
        },
        can_uninstall: false,
        last_error: null,
      },
      {
        id: 'agistack-plugin-json-tools',
        name: '@agistack/plugin-json-tools',
        version: '1.0.0',
        description: 'WASM JSON query & diff tools',
        kind: 'wasm_module',
        source: 'market:agistack-official',
        state: 'active',
        enabled: true,
        listed_by_default: true,
        provides: ['tool:json_query'],
        dependencies: ['agistack.ptc-wasm'],
        dependents: [],
        tools: ['json_query', 'json_diff'],
        permissions_required: ['tools.register', 'routes.register:/format'],
        permissions_granted: ['tools.register', 'routes.register:/format'],
        declared_permissions: [],
        routes: [
          {
            response_mode: 'unary',
            method: 'POST',
            path: '/format',
            auth: 'authenticated',
            permission: null,
            description: 'Format JSON payload',
          },
        ],
        ui_views: [],
        ui_slots: [
          {
            slot: 'settings.section',
            id: 'json-tools-card',
            title: 'JSON Tools Active',
            description: 'QuickJS-NG WASM json_query enabled',
            order: 10,
            badge: 'WASM',
            action_tab: null,
          },
        ],
        ui_commands: [],
        settings_scope: 'tenant',
        config_schema: { type: 'object' },
        ui_schema: {},
        secret_fields: [],
        config: { max_depth: 12 },
        compatibility: {
          state: 'compatible',
          host_api_version: '0.2.0',
          required_engine: '^0.2.0',
          current_platform: 'linux',
          reason: null,
        },
        can_uninstall: true,
        last_error: null,
      },
    ],
    tasks: [
      {
        id: 'ptask-1234',
        kind: 'install',
        plugin_id: 'agistack-plugin-json-tools',
        spec: 'agistack-plugin-json-tools',
        status: 'done',
        progress: 100,
        stage: 'done',
        lines: ['Hot-mounted agistack-plugin-json-tools v1.0.0'],
        error: null,
        needs_restart: false,
        needs_reload: true,
        created_at_ms: 1000,
        started_at_ms: 1010,
        finished_at_ms: 1100,
      },
    ],
    pending_restarts: [],
    active_ui_slots: [
      {
        slot: 'settings.section',
        id: 'json-tools-card',
        title: 'JSON Tools Active',
        description: 'QuickJS-NG WASM json_query enabled',
        order: 10,
        badge: 'WASM',
        action_tab: null,
      },
    ],
    dependency_edges: [['agistack.agent-runtime', 'agistack.llm-router']],
  };

  const sampleMarket: MarketSearchResponseDto = {
    items: [
      {
        id: 'agistack-plugin-text-metrics',
        name: '@agistack/plugin-text-metrics',
        version: '1.1.0',
        description: 'Fast WASM text & CJK metrics',
        author: 'AGI Stack Official',
        category: 'productivity',
        kind: 'wasm_js',
        keywords: ['text', 'cjk'],
        index_id: 'agistack-official',
        engine_range: '^0.2.0',
        platforms: ['linux'],
        stars: 285,
        forks: 22,
        homepage: null,
        repository: null,
        icon_url: null,
        updated_at: '2026-04-02T00:00:00Z',
        versions: [],
        install_spec: 'agistack-plugin-text-metrics',
        installed: false,
        installed_version: null,
        update_available: false,
        compatibility: {
          state: 'compatible',
          host_api_version: '0.2.0',
          required_engine: '^0.2.0',
          current_platform: 'linux',
          reason: null,
        },
      },
      {
        id: 'agistack-plugin-nextgen-preview',
        name: '@agistack/plugin-nextgen-preview',
        version: '2.0.0',
        description: 'Preview targeting >=9.0.0',
        author: 'AGI Stack Labs',
        category: 'experimental',
        kind: 'wasm_js',
        keywords: ['experimental'],
        index_id: 'agistack-official',
        engine_range: '>=9.0.0',
        platforms: ['linux'],
        stars: 42,
        forks: 5,
        homepage: null,
        repository: null,
        icon_url: null,
        updated_at: '2026-04-04T00:00:00Z',
        versions: [],
        install_spec: 'agistack-plugin-nextgen-preview',
        installed: false,
        installed_version: null,
        update_available: false,
        compatibility: {
          state: 'incompatible',
          host_api_version: '0.2.0',
          required_engine: '>=9.0.0',
          current_platform: 'linux',
          reason: "requires engine '>=9.0.0', current host API is '0.2.0'",
        },
      },
    ],
    total: 2,
    page: 1,
    page_size: 24,
    categories: ['productivity', 'experimental'],
    warnings: [],
  };

  const sampleDiag: PluginDiagnosticsDto = {
    host_api_version: '0.2.0',
    platform: 'linux',
    profile: 'desktop',
    profile_dir: '/tmp/agistack/profiles/desktop',
    profile_dir_writable: true,
    wasm_ptc_ready: true,
    active_fibers_count: 18,
    active_capabilities_count: 18,
    installed_packages_count: 2,
    enabled_indexes_count: 1,
    pending_restarts: [],
    index_checks: [],
  };

  beforeEach(() => {
    vi.restoreAllMocks();
    vi.spyOn(hostApiClient, 'getPluginsOverview').mockResolvedValue(sampleOverview);
    vi.spyOn(hostApiClient, 'searchPluginMarket').mockResolvedValue(sampleMarket);
    vi.spyOn(hostApiClient, 'listMarketIndexes').mockResolvedValue([
      {
        id: 'agistack-official',
        name: 'AGI Stack Official Curated',
        url: 'builtin://agistack-official',
        kind: 'builtin',
        enabled: true,
        priority: 0,
      },
    ]);
    vi.spyOn(hostApiClient, 'listPluginExemptions').mockResolvedValue([]);
    vi.spyOn(hostApiClient, 'listPluginLogs').mockResolvedValue([
      {
        timestamp_ms: 1000,
        level: 'info',
        category: 'install',
        plugin_id: 'agistack-plugin-json-tools',
        task_id: 'ptask-1234',
        message: 'Installed and hot-mounted',
        details: {},
      },
    ]);
    vi.spyOn(hostApiClient, 'getPluginDiagnostics').mockResolvedValue(sampleDiag);
  });

  it('renders Market, syncs server UI slots into SlotRegistry, and handles incompatible risk prompt', async () => {
    const reg = new SlotRegistry();
    reg.defineSlot('settings.section', 'list');
    const installSpy = vi.spyOn(hostApiClient, 'installPlugin').mockResolvedValue({
      id: 'ptask-999',
      kind: 'install',
      plugin_id: 'agistack-plugin-nextgen-preview',
      spec: 'agistack-plugin-nextgen-preview',
      status: 'running',
      progress: 10,
      stage: 'staging',
      lines: [],
      error: null,
      needs_restart: false,
      needs_reload: false,
      created_at_ms: 2000,
      started_at_ms: 2001,
      finished_at_ms: null,
    } satisfies PluginTaskDto);

    render(
      <SlotRegistryProvider registry={reg}>
        <SlotHost name="settings.section" props={{}} />
        <PluginsPanel />
      </SlotRegistryProvider>,
    );

    await waitFor(() => {
      expect(screen.getByTestId('market-card-agistack-plugin-text-metrics')).toBeInTheDocument();
      expect(screen.getByTestId('plugin-slot-json-tools-card')).toBeInTheDocument();
    });

    const nextgenCard = screen.getByTestId('market-card-agistack-plugin-nextgen-preview');
    fireEvent.click(nextgenCard.querySelector('button.primary')!);
    expect(screen.getByTestId('compat-risk-confirm')).toBeInTheDocument();

    fireEvent.click(screen.getByText('Accept Risk & Install'));
    await waitFor(() => {
      expect(installSpy).toHaveBeenCalledWith(
        expect.objectContaining({
          spec: 'agistack-plugin-nextgen-preview',
          allow_incompatible: true,
          accept_risk: true,
        }),
      );
    });
  });

  it('supports zero-privilege toggle, cascade disable, permission grants editing, preflight inspect, and diagnostics', async () => {
    const onAssemblyChanged = vi.fn().mockResolvedValue(undefined);
    const toggleSpy = vi.spyOn(hostApiClient, 'togglePlugin').mockResolvedValue({
      plugin_id: 'agistack.llm-router',
      enabled: false,
      state: 'disposed',
      needs_restart: false,
      needs_reload: true,
      affected_plugins: ['agistack.agent-runtime', 'agistack.llm-router'],
    });
    const permsSpy = vi.spyOn(hostApiClient, 'updatePluginPermissions').mockResolvedValue({
      plugin_id: 'agistack-plugin-json-tools',
      granted_permissions: ['tools.register'],
      reloaded: true,
    });
    const inspectSpy = vi.spyOn(hostApiClient, 'inspectPlugin').mockResolvedValue({
      id: 'local-demo',
      name: 'Local Demo',
      version: '0.1.0',
      description: 'Local custom package',
      kind: 'wasm_js',
      author: 'dev',
      category: 'tools',
      engine_range: '^0.2.0',
      platforms: ['linux'],
      provides: [],
      dependencies: [],
      permissions_required: ['tools.register'],
      declared_permissions: [],
      declared_tools: ['demo_tool'],
      declared_routes: [
        {
          response_mode: 'unary',
          method: 'GET',
          path: '/ping',
          auth: 'public',
          permission: null,
          description: 'Health ping',
        },
      ],
      declared_ui_views: [],
      declared_ui_slots: [],
      has_skills: true,
      has_workflows: false,
      has_rules: false,
      has_ui_assets: true,
      entries_valid: true,
      entry_error: null,
      compatibility: {
        state: 'compatible',
        host_api_version: '0.2.0',
        required_engine: '^0.2.0',
        current_platform: 'linux',
        reason: null,
      },
      installed: false,
      installed_version: null,
      readme_markdown: '# Demo',
      config_schema: null,
    } satisfies PluginInspectDto);

    render(<PluginsPanel onAssemblyChanged={onAssemblyChanged} />);
    await waitFor(() => {
      expect(screen.getByText('Installed (2)')).toBeInTheDocument();
    });

    // Installed tab: native_module has zero privilege lock and supports cascade disable
    fireEvent.click(screen.getByText('Installed (2)'));
    fireEvent.click(screen.getByText('Compiled WASM (1)'));
    expect(screen.queryByTestId('toggle-plugin-agistack.llm-router')).toBeNull();
    expect(screen.getByTestId('toggle-plugin-agistack-plugin-json-tools')).toBeInTheDocument();
    fireEvent.click(screen.getByText('All (2)'));
    const llmDisableBtn = screen.getByTestId('toggle-plugin-agistack.llm-router');
    expect(llmDisableBtn).not.toBeDisabled();
    fireEvent.click(screen.getByTestId('cascade-disable-agistack.llm-router'));
    await waitFor(() => {
      expect(toggleSpy).toHaveBeenCalledWith('agistack.llm-router', {
        enabled: false,
        cascade: true,
      });
      expect(onAssemblyChanged).toHaveBeenCalled();
    });

    // Inline capability grants editor
    fireEvent.click(screen.getByTestId('edit-perms-agistack-plugin-json-tools'));
    const permsEditor = screen.getByTestId('perms-editor-agistack-plugin-json-tools');
    const checkboxes = permsEditor.querySelectorAll('input[type="checkbox"]');
    fireEvent.click(checkboxes[1]); // revoke routes.register:/format
    fireEvent.click(screen.getByText('Save Permissions'));
    await waitFor(() => {
      expect(permsSpy).toHaveBeenCalledWith('agistack-plugin-json-tools', {
        granted_permissions: ['tools.register'],
      });
    });

    // Custom Install preflight inspect
    fireEvent.click(screen.getByText('Custom Install'));
    fireEvent.change(screen.getByLabelText('Custom plugin spec or local path'), {
      target: { value: '/tmp/local-demo' },
    });
    fireEvent.click(screen.getByText('Preflight Inspect'));
    await waitFor(() => {
      expect(inspectSpy).toHaveBeenCalledWith({ spec: '/tmp/local-demo' });
      expect(screen.getByTestId('custom-inspect-preview')).toBeInTheDocument();
    });

    // Diagnostics tab
    fireEvent.click(screen.getByText('Indexes, Logs & Diagnostics'));
    expect(screen.getByTestId('plugin-diagnostics-card')).toBeInTheDocument();
    expect(screen.getByText(/Installed and hot-mounted/)).toBeInTheDocument();
  });
});
