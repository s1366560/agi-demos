import { act, cleanup, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';

import type { BootstrapStateDto } from '@/generated/BootstrapStateDto';
import type { UiAssemblyDto } from '@/generated/UiAssemblyDto';
import { FirstBootSetup } from '@/components/FirstBootSetupOverlay';
import { HostAppShell } from '@/host/HostAppShell';
import { clientPluginRegistry } from '@/host/PluginUiSdk';
import { hostApiClient } from '@/services/hostApiClient';
import { SlotRegistry, SlotRegistryProvider } from '@/slots/SlotRegistry';

const empty: UiAssemblyDto = {
  host_access: {
    can_inspect_plugins: true, can_manage_plugins: true, can_manage_grants: true, can_manage_users: false,
    can_admin_tenants: false, can_create_tenants: false, can_inspect_events: false,
    can_publish_events: false, can_inspect_routes: false, can_manage_network_policy: true,
  },
  views: [], active_plugins: [], slots: [], settings_sections: [], commands: [],
};
const mounted: UiAssemblyDto = {
  ...empty, active_plugins: ['demo.first'], views: [{
    plugin_id: 'demo.first', plugin_name: 'First', full_view_id: 'demo.first:home',
    asset_url: null, module_url: null, view: {
      id: 'home', title: 'Home', description: '', icon: '', nav_group: 'workspace',
      order: 1, chrome: 'standard', renderer: 'client_module', entry: null, declarative_spec: null,
    },
  }],
};
const failed: BootstrapStateDto = {
  requested_plugins: ['demo.first', 'demo.second'], installed_plugins: ['demo.first'],
  failed_plugins: { 'demo.second': 'No signed package' }, status: 'failed', completed: false, updated_at_ms: 1,
};
const running = { ...failed, status: 'running', failed_plugins: {} };
const ready = { ...running, status: 'completed', completed: true, installed_plugins: [] };
function mount() {
  return render(<SlotRegistryProvider registry={new SlotRegistry()}><HostAppShell /></SlotRegistryProvider>);
}

beforeEach(() => {
  vi.spyOn(hostApiClient, 'getHealth').mockResolvedValue({
    status: 'ok', profile: 'cloud', version: '0.2.0', active_capabilities: [], active_plugins: [],
  });
  vi.spyOn(hostApiClient, 'getPrincipal').mockResolvedValue({
    user_id: 'admin', email: 'admin@example.test', tenant_id: 'default', role: 'owner',
    permissions: ['*'], auth_method: 'local',
  });
  vi.spyOn(hostApiClient, 'getUiAssembly').mockResolvedValue(empty);
  vi.spyOn(hostApiClient, 'getBootstrapStatus').mockResolvedValue(failed);
  vi.spyOn(hostApiClient, 'getPluginsOverview').mockResolvedValue({
    plugins: [], tasks: [], active_ui_slots: [], pending_restarts: [], dependency_edges: [], patchRevision: 1,
  });
  vi.spyOn(hostApiClient, 'getPluginDiagnostics').mockRejectedValue(new Error('offline'));
  vi.spyOn(hostApiClient, 'listMarketIndexes').mockResolvedValue([]);
  vi.spyOn(hostApiClient, 'listMarketPacks').mockResolvedValue([]);
  vi.spyOn(hostApiClient, 'searchPluginMarket').mockResolvedValue({
    items: [], categories: [], page: 1, page_size: 10, total: 0, warnings: [],
  });
  return clientPluginRegistry.registerView('demo.first:home', () => <div>First view loaded</div>);
});
afterEach(() => { cleanup(); vi.restoreAllMocks(); });

it('keeps partial setup off a mounted view and follows the badge to the selected recovery tab', async () => {
  vi.mocked(hostApiClient.getUiAssembly).mockResolvedValue(mounted);
  mount();
  await screen.findByText('First view loaded');
  const bell = await screen.findByRole('button', { name: /Notifications, items/ });
  expect(screen.queryByTestId('first-boot-setup-overlay')).toBeNull();
  fireEvent.click(bell);
  fireEvent.click(await screen.findByRole('button', { name: 'View details' }));
  const banner = await screen.findByTestId('first-boot-setup-overlay');
  expect(banner.closest('[data-testid="plugins-panel"]')).not.toBeNull();
  expect(screen.getByRole('tab', {selected:true})).toHaveTextContent('Tasks');
  // The market panel is lazy. Wait for the real import to settle before
  // checking the selected tab, independently of cold transform latency.
  await act(async () => {
    fireEvent.click(within(banner).getByText('Browse Market'));
    await vi.dynamicImportSettled();
  });
  await screen.findByLabelText('Search plugin market');
  expect(screen.queryByTestId('first-boot-setup-overlay')).toBeNull();
  fireEvent.click(screen.getByRole('tab', {name:/Tasks/}));
  fireEvent.click(await screen.findByText('Import Local .agipkg'));
  await screen.findByLabelText('Custom plugin spec or local path');
});

it('refreshes the assembly and opens the first canvas after retry, without an SSE event', async () => {
  const retry = vi.spyOn(hostApiClient, 'retryBootstrap').mockResolvedValue(running);
  mount();
  const button = await screen.findByText('Retry Core Setup');
  vi.mocked(hostApiClient.getBootstrapStatus).mockResolvedValue(ready);
  vi.mocked(hostApiClient.getUiAssembly).mockResolvedValue(mounted);
  fireEvent.click(button);
  await screen.findByText('First view loaded', {}, { timeout: 3000 });
  expect(retry).toHaveBeenCalledTimes(1);
  expect(screen.queryByTestId('first-boot-setup-overlay')).toBeNull();
});

it('rechecks an initially empty assembly if setup already completed before the first poll', async () => {
  vi.mocked(hostApiClient.getUiAssembly).mockResolvedValueOnce(empty).mockResolvedValue(mounted);
  vi.mocked(hostApiClient.getBootstrapStatus).mockResolvedValue(ready);
  mount();
  await screen.findByText('First view loaded');
  expect(screen.queryByTestId('first-boot-setup-overlay')).toBeNull();
});

it('keeps a manually selected market open when provisioning finishes', async () => {
  vi.mocked(hostApiClient.getBootstrapStatus).mockResolvedValue(running);
  mount();
  await screen.findByTestId('first-boot-setup-overlay');
  fireEvent.click(await screen.findByRole('tab', { name: 'Market' }));
  await screen.findByLabelText('Search plugin market');
  vi.mocked(hostApiClient.getBootstrapStatus).mockResolvedValue(ready);
  vi.mocked(hostApiClient.getUiAssembly).mockResolvedValue(mounted);
  await screen.findByTestId('nav-view-demo.first:home', {}, { timeout: 3000 });
  expect(screen.getByLabelText('Search plugin market')).toBeVisible();
});

it('hides setup actions from read-only inspectors and skips the endpoint without inspect access', async () => {
  vi.mocked(hostApiClient.getUiAssembly).mockResolvedValue({
    ...empty, host_access: { ...empty.host_access!, can_manage_plugins: false },
  });
  const app = mount();
  const banner = await screen.findByTestId('first-boot-setup-overlay');
  expect(within(banner).queryByRole('button')).toBeNull();
  app.unmount();
  vi.mocked(hostApiClient.getBootstrapStatus).mockClear();
  vi.mocked(hostApiClient.getUiAssembly).mockResolvedValue({ ...empty, host_access: undefined });
  mount();
  await waitFor(() => expect(screen.getByTestId('host-app-shell')).toBeVisible());
  expect(hostApiClient.getBootstrapStatus).not.toHaveBeenCalled();
});

it('keeps ongoing provisioning in the bell when a view is already usable', async () => {
  vi.mocked(hostApiClient.getUiAssembly).mockResolvedValue(mounted);
  vi.mocked(hostApiClient.getBootstrapStatus).mockResolvedValue(running);
  mount();
  await screen.findByText('First view loaded');
  expect(screen.queryByTestId('first-boot-setup-overlay')).toBeNull();
  fireEvent.click(await screen.findByRole('button', { name: /Notifications, items/ }));
  expect(screen.getByRole('dialog')).toHaveTextContent('1/2');
  vi.mocked(hostApiClient.getBootstrapStatus).mockResolvedValue(ready);
  await waitFor(() => expect(screen.getByRole('dialog')).toHaveTextContent('No current issues'));
  expect(screen.getByRole('dialog')).toHaveTextContent('Core plugins installed');
  expect(screen.getByRole('dialog')).not.toHaveTextContent('Installing core plugins');
});

it('clears an obsolete setup failure when a repaired plugin joins the assembly', async () => {
  const status = (count: number) => (
    <FirstBootSetup activePluginCount={count} manage onRefresh={vi.fn()} onOpen={vi.fn()} />
  );
  const view = render(status(1));
  expect(await screen.findByText('Retry Core Setup')).toBeVisible();
  vi.mocked(hostApiClient.getBootstrapStatus).mockResolvedValue(ready);
  view.rerender(status(2));
  await waitFor(() => expect(screen.queryByText('Retry Core Setup')).toBeNull());
});
