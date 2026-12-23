import { act, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';

import { PanelFeedback } from '@/host/notifications/panels';
import { NotificationStore } from '@/host/notifications/store';
import { PluginsPanel } from '@/components/PluginsPanel';
import { localeRuntime } from '@/i18n/localeRuntime';
import { HttpError } from '@/services/httpBase';
import { hostApiClient } from '@/services/hostApiClient';
import { SlotHost, SlotRegistry, SlotRegistryProvider } from '@/slots/SlotRegistry';

import type { PluginTaskDto } from '@/generated/PluginTaskDto';
import { admin, mockPluginPanel, sampleDiag, sampleInspection, sampleMarket, sampleOverview } from './PluginsPanel.fixtures';

describe('PluginsPanel (Zero-Privilege Schema v2 Plugin Hub)', () => {
  beforeEach(mockPluginPanel);

  it('keeps an unconfirmed publisher removal after an empty index form and a successful log clear', async () => {
    vi.mocked(hostApiClient.listTrustedPublishers).mockResolvedValue([{key_id:'one', public_key_ed25519:'public'}]);
    const remove = vi.spyOn(hostApiClient,'removeTrustedPublisher').mockRejectedValue(Error('private'));
    const clear = vi.spyOn(hostApiClient,'clearPluginLogs').mockResolvedValue({ cleared:true });
    render(<PluginsPanel access={admin} />);
    fireEvent.click(screen.getByRole('tab',{name:'Indexes, Logs & Diagnostics'}));
    fireEvent.click(await screen.findByRole('button',{name:'Remove publisher one'}));
    expect(await screen.findByRole('alert')).toHaveTextContent('Change unconfirmed');
    await act(async () => { fireEvent.click(screen.getByRole('button',{name:'Add Index'})); });
    expect(screen.getByRole('alert')).toHaveTextContent('Change unconfirmed');
    await act(async () => { fireEvent.click(screen.getByRole('button',{name:'Clear'})); });
    expect(clear).toHaveBeenCalledOnce();
    expect(screen.getByRole('alert')).toHaveTextContent('Change unconfirmed');
    expect(document.body.textContent).not.toContain('private');
    expect(remove).toHaveBeenCalledOnce();
  });

  it('updates the selected tab and existing notices without reloading plugin data on locale changes', async () => {
    vi.spyOn(hostApiClient, 'listTrustedPublishers').mockResolvedValue([]);
    const sync = vi.spyOn(hostApiClient, 'refreshMarketIndexes').mockResolvedValue([]);
    const panel = render(<PluginsPanel access={admin} />);
    try {
      fireEvent.click(screen.getByRole('tab', { name: 'Indexes, Logs & Diagnostics' }));
      await screen.findByText('Plugin Runtime Diagnostics');
      vi.mocked(hostApiClient.listPluginLogs).mockResolvedValue([{
        timestamp_ms: 2000, level: 'info', category: 'market', plugin_id: null,
        task_id: null, message: 'Refreshed market indexes (0/0 succeeded)', details: {},
      }]);
      fireEvent.click(screen.getByRole('button', { name: 'Refresh All' }));
      await screen.findByText('Synced 0/0 market indexes.');
      await screen.findByText(/Refreshed market indexes/);
      const calls = vi.mocked(hostApiClient.getPluginsOverview).mock.calls.length;
      act(() => localeRuntime.setLocale('zh-CN'));
      expect(screen.getByRole('tab', { name: '索引、日志与诊断', selected: true })).toBeVisible();
      expect(screen.getByRole('tab', { name: '任务（1）' })).toBeVisible();
      expect(screen.getByRole('button', { name: '刷新' })).toBeVisible();
      expect(screen.getByText('已同步 0/0 个市场索引。')).toBeVisible();
      expect(screen.getByText(/已刷新市场索引/)).toBeVisible();
      expect(screen.getByText('插件运行时诊断')).toBeVisible();
      expect(hostApiClient.getPluginsOverview).toHaveBeenCalledTimes(calls);
      expect(sync).toHaveBeenCalledOnce();
    } finally {
      panel.unmount();
      localeRuntime.setLocale('en');
    }
  });

  it('refreshes dependencies without repeating a conflicted toggle', async () => {
    const toggle = vi.spyOn(hostApiClient, 'togglePlugin').mockRejectedValue(new HttpError(409, ''));
    const refresh = vi.fn().mockResolvedValue(undefined);
    render(<PluginsPanel access={admin} onAssemblyChanged={refresh} />);
    const button = await screen.findByTestId('toggle-plugin-agistack.llm-router');
    vi.mocked(hostApiClient.getPluginsOverview).mockResolvedValue({ ...sampleOverview, patchRevision: undefined });
    fireEvent.click(button);
    const dialog = screen.getByRole('dialog', { name: /Disable/i });
    const confirmBtn = Array.from(dialog.querySelectorAll('button')).find(
      (b) => b.textContent?.trim() === 'Disable',
    )!;
    fireEvent.click(confirmBtn);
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
        <PluginsPanel access={admin} profile="desktop" />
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
    const cascadeDialog = screen.getByRole('dialog', { name: /Cascade disable/i });
    const cascadeConfirm = Array.from(cascadeDialog.querySelectorAll('button')).find(
      (b) => /Cascade Disable/i.test(b.textContent ?? ''),
    )!;
    fireEvent.click(cascadeConfirm);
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

  it('keeps an unverified permission change when its editor closes without resubmitting', async () => {
    const plugin = sampleOverview.plugins[1]!;
    const write = vi.spyOn(hostApiClient,'updatePluginPermissions').mockRejectedValue(new Error('private diagnostic'));
    const store = new NotificationStore();
    const {container, unmount}=render(<PanelFeedback store={store}
      assembly={{settings_sections:[],views:[],commands:[],slots:[],active_plugins:[],host_access:{
        ...admin, can_admin_tenants:false,can_create_tenants:false,can_manage_users:false,
        can_inspect_events:false,can_publish_events:false,can_inspect_routes:false,can_manage_network_policy:false,
      }}} openSettings={vi.fn()} select={vi.fn()}>
      <PluginsPanel access={admin}/>
    </PanelFeedback>);
    fireEvent.click(await screen.findByTestId('details-'+plugin.id));
    fireEvent.click(screen.getByTestId('edit-perms-'+plugin.id));
    fireEvent.click(screen.getByText('Save Permissions'));
    await screen.findByText('Merge my edits with latest');
    fireEvent.click(screen.getByText('Cancel'));
    expect(await screen.findByText(/Change unconfirmed/)).toBeVisible();
    expect(container.textContent).not.toContain('private diagnostic');
    fireEvent.click(screen.getByText('Mark as checked'));
    expect(write).toHaveBeenCalledOnce();
    expect(store.read().recent).toHaveLength(1);
    await act(async () => unmount());
    expect(store.read().recent).toHaveLength(0);
  });

  const pack = {
    id: 'core-agent', name: 'Core Agent Essentials', description: 'Core plugins', category: 'runtime',
    plugin_ids: ['demo.agent', 'demo.router'], installed_count: 1, total_count: 2,
  };

  it('keeps filters when clearing the market query and resets an empty search in one step', async () => {
    vi.mocked(hostApiClient.listMarketPacks).mockResolvedValue([pack]);
    const search = vi.mocked(hostApiClient.searchPluginMarket).mockImplementation(async (options) =>
      options?.updates_only ? { ...sampleMarket, items: [], total: 0 } : sampleMarket,
    );
    render(<PluginsPanel access={admin} />);
    fireEvent.click(screen.getByRole('tab', { name: 'Market' }));
    await screen.findByTestId('market-starter-packs');
    const input = screen.getByRole('searchbox', { name: 'Search plugin market' });
    expect(screen.queryByLabelText('Filter market index')).toBeNull();
    fireEvent.change(input, { target: { value: '  文本  ' } });
    expect(search).toHaveBeenLastCalledWith(expect.objectContaining({ q: '文本', page: 1 }));
    expect(screen.queryByTestId('market-starter-packs')).toBeNull();
    fireEvent.change(screen.getByLabelText('Filter category'), { target: { value: 'productivity' } });
    fireEvent.change(screen.getByLabelText('Filter plugin kind'), { target: { value: 'wasm_js' } });
    fireEvent.change(screen.getByLabelText('Sort plugins'), { target: { value: 'stars' } });
    fireEvent.click(screen.getByRole('button', { name: 'Clear search' }));
    expect(input).toHaveFocus();
    expect(input).toHaveValue('');
    expect(search).toHaveBeenLastCalledWith(expect.objectContaining({
      q: undefined, category: 'productivity', kind: 'wasm_js', sort: 'stars',
    }));
    fireEvent.click(screen.getByLabelText('Updates only'));
    await screen.findByText('No matching plugins');
    expect(screen.queryByTestId('market-starter-packs')).toBeNull();
    const reset = screen.getByRole('button', { name: 'Reset' });
    reset.focus();
    fireEvent.click(reset);
    expect(input).toHaveFocus();
    expect(search).toHaveBeenLastCalledWith(expect.objectContaining({
      category: undefined, kind: undefined, updates_only: undefined, sort: 'relevance', page: 1,
    }));
    await screen.findByTestId('market-starter-packs');
    expect(screen.queryByText('No matching plugins')).toBeNull();
  });

  it('submits the chosen market index independently of index sync', async () => {
    const index = { name: 'Local', id: 'local', url: 'builtin://local', kind: 'builtin', enabled: true, priority: 0 };
    vi.mocked(hostApiClient.listMarketIndexes).mockResolvedValue([
      index, { ...index, id: 'second', name: 'Second' }, { ...index, id: 'other', name: 'Other', enabled: false },
    ]);
    let finishSync!: () => void;
    const sync = vi.spyOn(globalThis, 'fetch').mockReturnValue(
      new Promise(resolve => { finishSync = () => resolve(Response.json([])); }),
    );
    const search = vi.mocked(hostApiClient.searchPluginMarket);
    render(<PluginsPanel access={admin} />);
    fireEvent.click(screen.getByRole('tab', { name: 'Market' }));
    const select = await screen.findByLabelText('Filter market index');
    expect(screen.queryByRole('option', { name: 'Other' })).toBeNull();
    fireEvent.change(select, { target: { value: 'local' } });
    await waitFor(() => expect(screen.getByRole('button', { name: 'Search' })).toBeEnabled());
    search.mockClear();
    fireEvent.submit(screen.getByRole('search'));
    expect(search).toHaveBeenCalledExactlyOnceWith(expect.objectContaining({ index_id: 'local' }));
    expect(sync).not.toHaveBeenCalled();
    const syncButton = screen.getByRole('button', { name: 'Sync Indexes' });
    await waitFor(() => expect(syncButton).toBeEnabled());
    fireEvent.click(syncButton);
    expect(screen.getByRole('button', { name: /Syncing/ })).toBeDisabled();
    fireEvent.change(screen.getByRole('searchbox'), { target: { value: 'new query' } });
    await act(async () => finishSync());
    expect(search).toHaveBeenCalledTimes(3);
    expect(search).toHaveBeenLastCalledWith(expect.objectContaining({ q: 'new query', index_id: 'local' }));
    expect(sync).toHaveBeenCalledExactlyOnceWith(
      '/api/v1/plugins/market/indexes/refresh',
      expect.objectContaining({ method: 'POST', body: JSON.stringify({ index_id: 'local' }) }),
    );
  });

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
    await screen.findByText(/Could not check this operation/);
    expect(screen.queryByText(/index offline/)).toBeNull();
    expect(screen.queryByTestId('pack-install-plan-preview')).toBeNull();
    expect(install).not.toHaveBeenCalled();
  });

  it('routes Update All through server preview review instead of calling applyPluginUpdates directly', async () => {
    vi.spyOn(hostApiClient, 'checkPluginUpdates').mockResolvedValue([
      {
        plugin_id: 'agistack-plugin-json-tools',
        name: 'JSON Tools',
        current_version: '1.0.0',
        latest_version: '1.1.0',
        index_id: 'official',
        source: 'market:official',
        is_major_update: false,
        signer_matches_installed: true,
        compatibility: sampleOverview.plugins[1]!.compatibility,
        available_versions: ['1.1.0'],
      },
    ]);
    const previewSpy = vi.spyOn(hostApiClient, 'previewPluginUpdates').mockResolvedValue([]);
    const applyAllSpy = vi.spyOn(hostApiClient, 'applyPluginUpdates');
    render(<PluginsPanel access={admin} />);
    fireEvent.click(await screen.findByRole('button', { name: 'Check Updates' }));
    fireEvent.click(await screen.findByRole('button', { name: /Update All/ }));
    await waitFor(() => {
      expect(previewSpy).toHaveBeenCalledTimes(1);
    });
    expect(applyAllSpy).not.toHaveBeenCalled();
  });

  it('aborts destructive disable when the user cancels ConfirmDialog', async () => {
    const toggleSpy = vi.spyOn(hostApiClient, 'togglePlugin');
    render(<PluginsPanel access={admin} />);
    fireEvent.click(await screen.findByTestId('toggle-plugin-agistack.llm-router'));
    expect(screen.getByRole('dialog', { name: /Disable/i })).toBeInTheDocument();
    fireEvent.click(screen.getByRole('button', { name: 'Cancel' }));
    expect(screen.queryByRole('dialog')).toBeNull();
    expect(toggleSpy).not.toHaveBeenCalled();
  });

  it('discloses required and optional permissions, verified package SHA-256 semantics, and clear denial prompts on first install', async () => {
    const firstInstallReport = {
      ...sampleInspection,
      id: 'agistack-plugin-text-metrics',
      name: '@agistack/plugin-text-metrics',
      version: '1.1.0',
      trusted: true,
      signer_key_id: 'official-key-1',
      permissions_required: ['desktop:input', 'desktop:capture', 'route:register:/status'],
      permissions_optional: ['ui:notify'],
      added_permissions: [],
      removed_permissions: [],
    };
    vi.spyOn(hostApiClient, 'inspectPlugin')
      .mockResolvedValueOnce(firstInstallReport)
      .mockResolvedValueOnce({ ...firstInstallReport, entries_valid: false, entry_error: 'bad manifest' });
    vi.spyOn(hostApiClient, 'installPlugin').mockRejectedValueOnce(new HttpError(403, '{"error":"FORBIDDEN"}'));

    render(<PluginsPanel access={admin} profile="desktop" />);
    fireEvent.click(await screen.findByRole('tab', { name: /Market/ }));
    const card = await screen.findByTestId('market-card-agistack-plugin-text-metrics');
    fireEvent.click(card.querySelector('button.primary')!);

    const reviewCard = await screen.findByTestId('plugin-install-review-card');
    const permsSummary = await screen.findByTestId('install-permissions-summary');
    expect(permsSummary).toHaveTextContent('desktop:input');
    expect(permsSummary).toHaveTextContent('desktop:capture');
    expect(permsSummary).toHaveTextContent('route:register:/status');
    expect(permsSummary).toHaveTextContent('ui:notify');
    expect(reviewCard).toHaveTextContent(`Verified package SHA-256 ${firstInstallReport.package_sha256}`);

    act(() => localeRuntime.setLocale('zh-CN'));
    expect(reviewCard).toHaveTextContent(`已校验插件包 SHA-256 ${firstInstallReport.package_sha256}`);
    act(() => localeRuntime.setLocale('en'));

    // Synchronous HTTP 403 denial reports permission denied rather than "check the task feed".
    fireEvent.click(screen.getByTestId('plugin-confirm-install'));
    const denialAlert = await screen.findByRole('alert');
    expect(denialAlert).toHaveTextContent(/permission denied|not authorized|denied/i);
    expect(denialAlert).not.toHaveTextContent(/check the task feed/i);

    // Invalid archive entries explain why installation is blocked.
    fireEvent.click(card.querySelector('button.primary')!);
    const invalidAlert = await screen.findByTestId('plugin-entry-invalid-alert');
    expect(invalidAlert).toHaveTextContent(/validation failed|cannot be installed/i);
    expect(screen.getByTestId('plugin-confirm-install')).toBeDisabled();
  });
});
