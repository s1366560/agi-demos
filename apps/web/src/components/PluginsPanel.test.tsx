import { act, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';

import { PluginsPanel } from '@/components/PluginsPanel';
import { HttpError } from '@/services/httpBase';
import { hostApiClient } from '@/services/hostApiClient';
import { SlotHost, SlotRegistry, SlotRegistryProvider } from '@/slots/SlotRegistry';

import type { MarketSearchResponseDto } from '@/generated/MarketSearchResponseDto';
import type { PluginDiagnosticsDto } from '@/generated/PluginDiagnosticsDto';
import type { PluginInspectDto } from '@/generated/PluginInspectDto';
import type { PluginOverviewDto } from '@/generated/PluginOverviewDto';
import type { PluginTaskDto } from '@/generated/PluginTaskDto';

const admin = { can_manage_plugins: true, can_manage_grants: true, can_inspect_plugins: true };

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

  const sampleInspection = {
    id: 'local-demo',
    signer_key_id: null,
    trusted: false,
    requires_publisher_trust: true,
    package_sha256: 'a'.repeat(64),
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
    added_permissions: [],
    removed_permissions: [],
    readme_markdown: '# Demo',
    config_schema: null,
  } satisfies PluginInspectDto;

  beforeEach(() => {
    vi.restoreAllMocks();
    vi.spyOn(hostApiClient, 'getPluginsOverview').mockResolvedValue({ ...sampleOverview, patchRevision: 6 });
    vi.spyOn(hostApiClient, 'getBootstrapStatus').mockResolvedValue({
      completed: true, status: 'completed', requested_plugins: [], installed_plugins: [],
      failed_plugins: {}, updated_at_ms: 1,
    });
    vi.spyOn(hostApiClient, 'listMarketPacks').mockResolvedValue([]);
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

  it('refreshes dependencies without repeating a conflicted toggle', async () => {
    const toggle = vi.spyOn(hostApiClient, 'togglePlugin').mockRejectedValue(new HttpError(409, ''));
    const refresh = vi.fn().mockResolvedValue(undefined);
    render(<PluginsPanel access={admin} onAssemblyChanged={refresh} />);
    const button = await screen.findByTestId('toggle-plugin-agistack.llm-router');
    vi.mocked(hostApiClient.getPluginsOverview).mockResolvedValue({ ...sampleOverview, patchRevision: undefined });
    fireEvent.click(button);
    await screen.findByText(/Review the current dependencies/);
    expect(refresh).toHaveBeenCalledOnce();
    expect(toggle).toHaveBeenCalledOnce();
    expect(button).toBeDisabled();
  });

  it('ignores outdated plugin inventory after changing tabs', async () => {
    let resolve!: (value: Awaited<ReturnType<typeof hostApiClient.getPluginsOverview>>) => void;
    vi.mocked(hostApiClient.getPluginsOverview).mockReturnValueOnce(new Promise(r => { resolve = r; }));
    render(<PluginsPanel access={admin} />);
    fireEvent.click(screen.getByText('Custom Install'));
    fireEvent.click(await screen.findByText('Installed (2)'));
    await act(async () => resolve({ ...sampleOverview, patchRevision: 5, plugins: [] }));
    expect(screen.getByText('Installed (2)')).toBeInTheDocument();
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
        <PluginsPanel access={admin} />
      </SlotRegistryProvider>,
    );

    fireEvent.click(await screen.findByRole('tab', { name: /Market/ }));
    await waitFor(() => {
      expect(screen.getByTestId('market-card-agistack-plugin-text-metrics')).toBeInTheDocument();
      expect(screen.getByTestId('plugin-slot-json-tools-card')).toBeInTheDocument();
    });

    const item = sampleMarket.items[1]!;
    vi.spyOn(hostApiClient, 'inspectPlugin').mockResolvedValue({
      ...sampleInspection,
      id: item.id,
      version: item.version,
      signer_key_id: 'key-42',
      compatibility: item.compatibility!,
    });
    const nextgenCard = screen.getByTestId('market-card-agistack-plugin-nextgen-preview');
    fireEvent.click(nextgenCard.querySelector('button.primary')!);
    expect(await screen.findByTestId('compat-risk-confirm')).toBeInTheDocument();
    expect(screen.getByText(/Untrusted publisher/)).toBeInTheDocument();
    expect(screen.getByText(/key-42/)).toBeInTheDocument();
    const confirm = screen.getByText('Accept Risk & Install');
    expect(confirm).toBeDisabled();
    fireEvent.click(screen.getByLabelText(/Accept compatibility risk/));
    expect(confirm).toBeDisabled();
    expect(installSpy).not.toHaveBeenCalled();
    fireEvent.click(screen.getByLabelText(/Accept development risk/));
    fireEvent.click(confirm);
    await waitFor(() => {
      expect(installSpy).toHaveBeenCalledWith(
        expect.objectContaining({
          spec: 'agistack-plugin-nextgen-preview',
          expected_sha256: sampleInspection.package_sha256,
          allow_incompatible: true,
          accept_risk: true,
        }),
      );
    });
  });

  it('clears risk approval when the spec changes and checks signatures before installation', async () => {
    const spy = vi.spyOn(hostApiClient, 'inspectPlugin')
      .mockResolvedValueOnce(sampleInspection)
      .mockResolvedValueOnce({ ...sampleInspection, signer_key_id: 'trusted-42', trusted: true });
    const install = vi.spyOn(hostApiClient, 'installPlugin').mockResolvedValue(sampleOverview.tasks[0]!);
    render(<PluginsPanel access={admin} />);
    fireEvent.click(await screen.findByText('Custom Install'));
    const path = screen.getByLabelText('Custom plugin spec or local path');
    fireEvent.change(path, { target: { value: '/tmp/unsigned.agipkg' } });
    fireEvent.click(screen.getByText('Preflight Inspect'));
    expect(await screen.findByText('Unsigned package')).toBeInTheDocument();
    expect(screen.getByText('Accept Risk & Install')).toBeDisabled();
    fireEvent.click(screen.getByLabelText(/Accept development risk/));
    expect(screen.getByText('Accept Risk & Install')).toBeEnabled();
    fireEvent.change(path, { target: { value: '/tmp/signed.agipkg' } });
    expect(screen.queryByTestId('custom-inspect-preview')).toBeNull();
    expect(install).not.toHaveBeenCalled();
    fireEvent.click(screen.getByText('Preflight Inspect'));
    expect(await screen.findByText('Trusted publisher')).toBeInTheDocument();
    expect(screen.getByText('trusted-42')).toBeInTheDocument();
    expect(screen.queryByLabelText(/Accept development risk/)).toBeNull();
    fireEvent.click(screen.getByRole('button', { name: 'Install' }));
    await waitFor(() => expect(install).toHaveBeenCalledWith({
      spec: '/tmp/signed.agipkg',
      expected_sha256: sampleInspection.package_sha256,
      accept_risk: false,
      allow_incompatible: false,
      risk_reason: null,
    }));
    expect(spy).toHaveBeenCalledTimes(2);
  });

  it('blocks installation when the host omits a required approval digest', async () => {
    vi.spyOn(hostApiClient, 'inspectPlugin').mockResolvedValue({
      ...sampleInspection, trusted: true, signer_key_id: 'known-key', package_sha256: null,
    });
    const install = vi.spyOn(hostApiClient, 'installPlugin');
    render(<PluginsPanel access={admin} />);
    fireEvent.click(await screen.findByText('Custom Install'));
    fireEvent.change(screen.getByLabelText('Custom plugin spec or local path'), {
      target: { value: '/tmp/signed.agipkg' },
    });
    fireEvent.click(screen.getByText('Preflight Inspect'));
    expect(await screen.findByRole('alert')).toHaveTextContent('inspection digest');
    expect(screen.getByRole('button', { name: 'Install' })).toBeDisabled();
    expect(install).not.toHaveBeenCalled();
  });

  it('keeps development exceptions unavailable on cloud and preserves unsigned builtin installs', async () => {
    vi.mocked(hostApiClient.getPluginDiagnostics).mockResolvedValue({ ...sampleDiag, profile: 'cloud' });
    vi.spyOn(hostApiClient, 'inspectPlugin')
      .mockResolvedValueOnce({ ...sampleInspection, trusted: true, signer_key_id: null })
      .mockResolvedValueOnce({ ...sampleInspection, package_sha256: null, requires_publisher_trust: false });
    const install = vi.spyOn(hostApiClient, 'installPlugin').mockResolvedValue(sampleOverview.tasks[0]!);
    render(<PluginsPanel access={admin} />);
    fireEvent.click(await screen.findByText('Custom Install'));
    const path = screen.getByLabelText('Custom plugin spec or local path');
    fireEvent.change(path, { target: { value: '/tmp/unsigned.agipkg' } });
    fireEvent.click(screen.getByText('Preflight Inspect'));
    expect(await screen.findByRole('alert')).toHaveTextContent('requires a trusted publisher');
    expect(screen.queryByText('Trusted publisher')).toBeNull();
    expect(screen.queryByLabelText(/Accept development risk/)).toBeNull();
    expect(screen.getByText('Accept Risk & Install')).toBeDisabled();
    fireEvent.change(path, { target: { value: 'builtin' } });
    fireEvent.click(screen.getByText('Preflight Inspect'));
    fireEvent.click(await screen.findByRole('button', { name: 'Install' }));
    await waitFor(() => expect(install).toHaveBeenCalledWith({
      spec: 'builtin', accept_risk: false, allow_incompatible: false, risk_reason: null,
    }));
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
    const inspectSpy = vi.spyOn(hostApiClient, 'inspectPlugin').mockResolvedValue(sampleInspection);

    render(<PluginsPanel access={admin} onAssemblyChanged={onAssemblyChanged} />);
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
    expect(screen.queryByTestId('cascade-disable-agistack.llm-router')).toBeNull();
    fireEvent.click(screen.getByTestId('details-agistack.llm-router'));
    fireEvent.click(screen.getByTestId('cascade-disable-agistack.llm-router'));
    await waitFor(() => {
      expect(toggleSpy).toHaveBeenCalledWith('agistack.llm-router', {
        enabled: false,
        cascade: true,
        expected_patch_revision: 6,
      });
      expect(onAssemblyChanged).toHaveBeenCalled();
    });

    // Inline capability grants editor
    fireEvent.click(screen.getByTestId('details-agistack-plugin-json-tools'));
    fireEvent.click(screen.getByTestId('edit-perms-agistack-plugin-json-tools'));
    const permsEditor = screen.getByTestId('perms-editor-agistack-plugin-json-tools');
    const checkboxes = permsEditor.querySelectorAll('input[type="checkbox"]');
    fireEvent.click(checkboxes[1]); // revoke routes.register:/format
    fireEvent.click(screen.getByText('Save Permissions'));
    await waitFor(() => {
      expect(permsSpy).toHaveBeenCalledWith('agistack-plugin-json-tools', {
        granted_permissions: ['tools.register'], expected_patch_revision: 6,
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
    expect(await screen.findByText(/Installed and hot-mounted/)).toBeInTheDocument();
  });

  it('opens a single instance and hides actions when management is revoked', async () => {
    const onConfigure = vi.fn();
    const p = { ...sampleOverview.plugins[0]!, enabled: false, config_revision: 4 };
    vi.mocked(hostApiClient.getPluginsOverview).mockResolvedValue({ ...sampleOverview, patchRevision: 6, plugins: [p] });
    const ui = (manage: boolean) => <PluginsPanel access={{ can_inspect_plugins: true, can_manage_plugins: manage }}
      onConfigure={onConfigure} />;
    const view = render(ui(true));
    fireEvent.click(await screen.findByTestId('details-' + p.id));
    fireEvent.click(screen.getByTestId('edit-config-' + p.id));
    expect(onConfigure).toHaveBeenCalledWith(p);
    view.rerender(ui(false));
    expect(screen.queryByTestId('toggle-plugin-' + p.id)).toBeNull();
    expect(screen.queryByTestId('edit-config-' + p.id)).toBeNull();
    expect(screen.queryByText('Custom Install')).toBeNull();
  });

  it('keeps a conflicted grant draft without restoring permissions revoked elsewhere', async () => {
    const plugin = sampleOverview.plugins[1]!;
    const write = vi.spyOn(hostApiClient, 'updatePluginPermissions')
      .mockRejectedValueOnce(new Error('conflict'))
      .mockResolvedValue({plugin_id:plugin.id,granted_permissions:[],reloaded:true});
    render(<PluginsPanel access={admin}/>);
    fireEvent.click(await screen.findByTestId('details-' + plugin.id));
    fireEvent.click(screen.getByTestId('edit-perms-' + plugin.id));
    const editor = screen.getByTestId('perms-editor-' + plugin.id);
    fireEvent.click(editor.querySelectorAll('input[type=checkbox]')[1]);
    vi.mocked(hostApiClient.getPluginsOverview).mockResolvedValue({ ...sampleOverview, patchRevision: 9,
      plugins: [{ ...plugin, permissions_granted: plugin.permissions_granted.slice(1) }] });
    fireEvent.click(screen.getByText('Save Permissions'));
    await screen.findByText('Merge my edits with latest');
    expect(screen.getByText('Save Permissions').closest('button')).toBeDisabled();
    expect(write).toHaveBeenCalledTimes(1);
    fireEvent.click(screen.getByText('Merge my edits with latest'));
    await screen.findByText(/Review the merged/);
    fireEvent.click(screen.getByText('Save Permissions'));
    await waitFor(() => expect(write).toHaveBeenLastCalledWith(plugin.id, {
      granted_permissions:[], expected_patch_revision:9,
    }));
  });

  const pack = {
    id: 'core-agent', name: 'Core Agent Essentials', description: 'Core plugins', category: 'runtime',
    plugin_ids: ['demo.agent', 'demo.router'], installed_count: 1, total_count: 2,
  };
  const plan = {
    requested: ['pack:core-agent'], plan_sha256: 'a'.repeat(64), unresolved: [], to_install_count: 1,
    steps: [{
      plugin_id: 'demo.agent', name: 'Demo Agent', version: '1.0.0', runtime_kind: 'wasm_module',
      already_installed: false, required_by: [], permissions: ['events.handle:agent.*'], official: true,
    }],
  };

  it('confirms only the reviewed plan and surfaces its scheduled tasks without authorizing risks', async () => {
    vi.mocked(hostApiClient.listMarketPacks).mockResolvedValue([pack]);
    const preview = vi.spyOn(hostApiClient, 'planMarketInstall').mockResolvedValue(plan);
    const install = vi.spyOn(hostApiClient, 'installPluginBatch').mockResolvedValue({
      requested: plan.requested, enqueued_tasks: sampleOverview.tasks, skipped_already_installed: ['demo.router'],
      unresolved: [],
    });
    const refresh = vi.fn().mockResolvedValue(undefined);
    render(<PluginsPanel access={admin} onAssemblyChanged={refresh} />);
    fireEvent.click(screen.getByRole('tab', { name: 'Market' }));
    fireEvent.click(await screen.findByText('Install Pack'));
    await screen.findByText(/events.handle:agent/);
    expect(preview).toHaveBeenCalledWith(plan.requested);
    expect(install).not.toHaveBeenCalled();
    fireEvent.click(screen.getByRole('button', { name: /Confirm & Install/ }));
    await screen.findByTestId('plugin-task-ptask-1234');
    expect(install).toHaveBeenCalledWith({
      specs: plan.requested, plan_sha256: plan.plan_sha256, accept_risk: false, accept_compat_exception: false,
    });
    expect(refresh).toHaveBeenCalled();
    vi.mocked(hostApiClient.listMarketPacks).mockResolvedValue([{ ...pack, installed_count: 2 }]);
    fireEvent.click(screen.getByRole('tab', { name: 'Market' }));
    await screen.findByText('2/2');
    expect(screen.queryByText('Install Pack')).toBeNull();
  });

  it('blocks incomplete plans and clears a previous review if a subsequent preview fails', async () => {
    vi.mocked(hostApiClient.listMarketPacks).mockResolvedValue([pack]);
    vi.spyOn(hostApiClient, 'planMarketInstall')
      .mockResolvedValueOnce({ ...plan, unresolved: ['missing.router'] })
      .mockRejectedValueOnce(new Error('index offline'));
    const install = vi.spyOn(hostApiClient, 'installPluginBatch');
    render(<PluginsPanel access={admin} />);
    fireEvent.click(screen.getByRole('tab', { name: 'Market' }));
    fireEvent.click(await screen.findByText('Install Pack'));
    await screen.findByText(/missing.router/);
    expect(screen.getByRole('button', { name: /Confirm & Install/ })).toBeDisabled();
    fireEvent.click(screen.getByText('Install Pack'));
    await screen.findByText(/index offline/);
    expect(screen.queryByTestId('pack-install-plan-preview')).toBeNull();
    expect(install).not.toHaveBeenCalled();
  });
});
