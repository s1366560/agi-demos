import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';

import { PluginsPanel } from '@/components/PluginsPanel';
import { hostApiClient } from '@/services/hostApiClient';
import { admin, mockPluginPanel, sampleInspection, sampleMarket, sampleOverview } from './PluginsPanel.fixtures';

describe('host-configured local market', () => {
  const local = { id: 'agistack-local', name: 'Development', kind: 'local_dir',
    url: 'local://hidden', enabled: true, priority: 0 };
  const online = { id: 'test-online', name: 'Online test', kind: 'dsh_v1',
    url: 'https://example.org/index.json', enabled: true, priority: 1 };
  const version = { version: '0.1.0', sha256: 'b'.repeat(64), install_spec: `local-market:local-demo@0.1.0#${'b'.repeat(64)}`,
    signer_key_id: 'test-publisher', published_at: '2026-12-16T00:00:00Z',
    prerelease: false, engine_range: null, download_url: null };
  const item = { ...sampleMarket.items[0], index_id: local.id, id: sampleInspection.id,
    install_spec: version.install_spec, version: version.version, updated_at: version.published_at,
    icon_url: 'https://example.org/icon.svg', versions: [version] };
  const result = { ...sampleMarket, items: [item], total: 1, warnings: ['Skipped broken package'] };

  beforeEach(() => {
    mockPluginPanel();
    vi.mocked(hostApiClient.listMarketIndexes).mockResolvedValue([local, online]);
    vi.mocked(hostApiClient.searchPluginMarket).mockResolvedValue(result);
    vi.spyOn(hostApiClient, 'inspectPlugin').mockResolvedValue(sampleInspection);
  });

  async function openMarket() {
    render(<PluginsPanel access={admin} profile="desktop" />);
    fireEvent.click(screen.getByRole('tab', { name: 'Market' }));
    return screen.findByTestId(`market-card-${item.id}`);
  }

  it('requests the reviewed session document migration only after explicit approval', async () => {
    const installed = { installed: true, installed_version: '0.0.9', update_available: true };
    vi.mocked(hostApiClient.searchPluginMarket).mockResolvedValue({ ...result, items: [{ ...item, ...installed }] });
    const migration = 'd'.repeat(64);
    vi.mocked(hostApiClient.inspectPlugin).mockResolvedValue({
      ...sampleInspection, ...installed, trusted: true, signer_key_id: 'test-publisher',
      session_document_migration: migration,
      added_permissions: ['event:request:host.session.document'],
    });
    const update = vi.spyOn(hostApiClient, 'updatePlugin').mockResolvedValue(sampleOverview.tasks[0]);
    const card = within(await openMarket());
    fireEvent.click(card.getByText(/Update to v0.1.0/));
    const consent = await screen.findByRole('checkbox', { name: /session documents/i });
    const confirm = screen.getByTestId('plugin-confirm-install');
    expect(consent).not.toBeChecked();
    expect(confirm).toBeDisabled();
    fireEvent.click(consent);
    fireEvent.click(confirm);
    await screen.findByTestId('plugin-task-ptask-1234');
    expect(update).toHaveBeenCalledWith(item.id, expect.objectContaining({
      expected_sha256: sampleInspection.package_sha256, session_document_migration: migration,
      local_spec: item.install_spec, accept_risk: false,
    }));
  });

  it.each(['workspace.resources','orchestration.workflows'])('requests signed UI permission for %s only after explicit approval', async slot => {
    const installed = { installed: true, installed_version: '0.0.9', update_available: true };
    vi.mocked(hostApiClient.searchPluginMarket).mockResolvedValue({ ...result, items: [{ ...item, ...installed }] });
    const migration = 'd'.repeat(64);
    vi.mocked(hostApiClient.inspectPlugin).mockResolvedValue({
      ...sampleInspection, ...installed, trusted: true, signer_key_id: 'test-publisher',
      ui_module_migration: migration,
      added_permissions: ['ui:client_module', 'ui:slot:' + slot],
    });
    const update = vi.spyOn(hostApiClient, 'updatePlugin').mockResolvedValue(sampleOverview.tasks[0]);
    const card = within(await openMarket());
    fireEvent.click(card.getByText(/Update to v0.1.0/));
    const consent = await screen.findByRole('checkbox', { name: new RegExp('ui:slot:' + slot.replace('.', '\\.')) });
    const confirm = screen.getByTestId('plugin-confirm-install');
    expect(consent).not.toBeChecked();
    expect(confirm).toBeDisabled();
    fireEvent.click(consent);
    fireEvent.click(confirm);
    await screen.findByTestId('plugin-task-ptask-1234');
    expect(update).toHaveBeenCalledWith(item.id, expect.objectContaining({
      expected_sha256: sampleInspection.package_sha256, ui_module_migration: migration,
      local_spec: item.install_spec, accept_risk: false,
    }));
  });

  it('waits for index discovery, stays offline, and installs the inspected local build', async () => {
    let resolve!: (indexes: typeof local[]) => void;
    vi.mocked(hostApiClient.listMarketIndexes).mockReturnValueOnce(new Promise(r => { resolve = r; }));
    const install = vi.spyOn(hostApiClient, 'installPlugin').mockResolvedValue(sampleOverview.tasks[0]);
    const pending = openMarket();
    await waitFor(() => expect(hostApiClient.listMarketIndexes).toHaveBeenCalled());
    expect(hostApiClient.searchPluginMarket).not.toHaveBeenCalled();
    await act(async () => resolve([local, online]));
    const element = await pending;
    const card = within(element);
    expect(hostApiClient.searchPluginMarket).toHaveBeenCalledWith(expect.objectContaining({ index_id: local.id }));
    expect(hostApiClient.getPluginDiagnostics).not.toHaveBeenCalled();
    expect(hostApiClient.listMarketPacks).not.toHaveBeenCalled();
    expect(element.querySelector('img')).toBeNull();
    expect(element.querySelector('time')).toHaveAttribute('datetime', version.published_at);
    expect(card.getByText(/test-publisher/)).toBeInTheDocument();
    expect(card.getByText(/bbbbbbbbbbbb/)).toBeInTheDocument();
    expect(screen.getByText(/Skipped broken package/)).toBeInTheDocument();
    fireEvent.click(card.getByText('Install'));
    fireEvent.click(await screen.findByLabelText(/Accept development risk/));
    fireEvent.click(screen.getByTestId('plugin-confirm-install'));
    await screen.findByTestId('plugin-task-ptask-1234');
    expect(install).toHaveBeenCalledWith(expect.objectContaining({
      spec: item.install_spec, expected_sha256: sampleInspection.package_sha256, accept_risk: true,
    }));
  });

  it('does not fall back to online search when discovery fails', async () => {
    vi.mocked(hostApiClient.listMarketIndexes).mockRejectedValueOnce(new Error('No index information'));
    render(<PluginsPanel access={admin} />);
    fireEvent.click(screen.getByRole('tab', { name: 'Market' }));
    await screen.findByText(/Could not load the plugin market/);
    expect(screen.queryByText(/No index information/)).toBeNull();
    expect(hostApiClient.searchPluginMarket).not.toHaveBeenCalled();
    expect(hostApiClient.listMarketPacks).not.toHaveBeenCalled();
  });

  it('keeps a local filter reset offline and prevents searches during a local rescan', async () => {
    let reject!: (reason: Error) => void;
    vi.spyOn(hostApiClient, 'refreshMarketIndexes').mockReturnValueOnce(new Promise((_, fail) => { reject = fail; }));
    await openMarket();
    const input = screen.getByRole('searchbox');
    fireEvent.change(input, { target: { value: 'local' } });
    fireEvent.click(await screen.findByRole('button', { name: 'Reset' }));
    await waitFor(() => expect(screen.getByTestId('local-market-refresh')).toBeEnabled());
    expect(hostApiClient.searchPluginMarket).toHaveBeenLastCalledWith(expect.objectContaining({ index_id: local.id }));
    fireEvent.click(screen.getByTestId('local-market-refresh'));
    expect(input).toBeDisabled();
    await act(async () => reject(new Error('Rescan failed')));
    expect(screen.queryByTestId(`market-card-${item.id}`)).toBeNull();
    expect(input).toBeEnabled();
    expect(hostApiClient.listMarketPacks).not.toHaveBeenCalled();
  });

  it('removes stale local actions when a rescan fails and allows retry', async () => {
    vi.spyOn(hostApiClient, 'refreshMarketIndexes').mockRejectedValueOnce(new Error('Local rescan failed'))
      .mockResolvedValue([{ id: local.id, name: local.name, item_count: 1, ok: true,
        signature_verified: false, fetched_at_ms: 1000 }]);
    await openMarket();
    fireEvent.click(screen.getByTestId('local-market-refresh'));
    await screen.findByText(/Could not refresh the local index/);
    expect(screen.queryByTestId(`market-card-${item.id}`)).toBeNull();
    fireEvent.click(screen.getByTestId('local-market-refresh'));
    await screen.findByTestId(`market-card-${item.id}`);
    expect(screen.queryByText(/Could not refresh the local index/)).toBeNull();
  });

  it('labels older builds and keeps only their details available on the local card', async () => {
    const older = { ...item, installed: true, installed_version: '1.2.0', update_available: false,
      versions: [{ ...version, install_spec: undefined }] };
    vi.mocked(hostApiClient.searchPluginMarket).mockResolvedValue({ ...result, items: [older] });
    const card = within(await openMarket());
    expect(card.getByRole('button', { name: 'Older than installed' })).toBeDisabled();
    expect(card.getByRole('button', { name: 'Details' })).toBeEnabled();
    fireEvent.click(card.getByRole('button', { name: 'Details' }));
    const list = await screen.findByTestId('market-versions-list');
    expect(within(list).getByRole('button', { name: 'Older than installed' })).toBeDisabled();
  });

  it('keeps a same-version reinstall pinned to the selected local artifact', async () => {
    const installed = { installed: true, installed_version: item.version };
    vi.mocked(hostApiClient.searchPluginMarket).mockResolvedValue({ ...result, items: [{ ...item, ...installed }] });
    vi.mocked(hostApiClient.inspectPlugin).mockResolvedValue({ ...sampleInspection, ...installed });
    const update = vi.spyOn(hostApiClient, 'updatePlugin').mockResolvedValue(sampleOverview.tasks[0]);
    const card = within(await openMarket());
    fireEvent.click(card.getByText('Reinstall'));
    expect(hostApiClient.inspectPlugin).toHaveBeenCalledWith({ spec: item.install_spec });
    fireEvent.click(await screen.findByLabelText(/Accept development risk/));
    fireEvent.click(screen.getByTestId('plugin-confirm-install'));
    await screen.findByTestId('plugin-task-ptask-1234');
    expect(update).toHaveBeenCalledWith(item.id, expect.objectContaining({
      target_version: item.version, local_spec: item.install_spec, expected_sha256: sampleInspection.package_sha256,
      force: true, allow_downgrade: false,
    }));
  });

  it('uses local versions, clears stale reviews on rescan, and separates online results', async () => {
    const versions = vi.spyOn(hostApiClient, 'listMarketVersions');
    const refresh = vi.spyOn(hostApiClient, 'refreshMarketIndexes').mockResolvedValue([
      { id: local.id, name: local.name, item_count: 0, signature_verified: false, ok: true, fetched_at_ms: 1000 },
    ]);
    const card = within(await openMarket());
    fireEvent.click(card.getByText('Details'));
    const list = await screen.findByTestId('market-versions-list');
    expect(versions).not.toHaveBeenCalled();
    fireEvent.click(within(list).getByRole('button'));
    await screen.findByTestId('plugin-install-review-card');
    expect(hostApiClient.inspectPlugin).toHaveBeenLastCalledWith({ spec: version.install_spec });
    vi.mocked(hostApiClient.searchPluginMarket).mockResolvedValueOnce({ ...result, items: [], total: 0 });
    fireEvent.click(screen.getByTestId('local-market-refresh'));
    await screen.findByText(/make plugin-local PLUGIN=agistack.plan-todo/);
    expect(refresh).toHaveBeenCalledWith(local.id);
    expect(screen.queryByTestId('plugin-install-review-card')).toBeNull();
    vi.mocked(hostApiClient.searchPluginMarket).mockResolvedValueOnce(sampleMarket);
    fireEvent.click(screen.getByTestId('market-source-online'));
    await screen.findByTestId(`market-card-${sampleMarket.items[0].id}`);
    expect(hostApiClient.searchPluginMarket).toHaveBeenLastCalledWith(expect.objectContaining({ index_id: undefined }));
    expect(hostApiClient.listMarketPacks).toHaveBeenCalled();
    fireEvent.click(screen.getByTestId('market-source-local'));
    await screen.findByTestId(`market-card-${item.id}`);
    expect(screen.queryByTestId(`market-card-${sampleMarket.items[0].id}`)).toBeNull();
  });

  it('keeps the local index read-only and out of the remote configuration payload', async () => {
    const save = vi.spyOn(hostApiClient, 'replaceMarketIndexes').mockResolvedValue([local]);
    render(<PluginsPanel access={admin} />);
    fireEvent.click(screen.getByText('Indexes, Logs & Diagnostics'));
    const remove = await screen.findByLabelText('Remove index Online test');
    expect(screen.queryByLabelText('Remove index Development')).toBeNull();
    expect(screen.getAllByRole('checkbox')).toHaveLength(1);
    expect(screen.queryByText(local.url)).toBeNull();
    fireEvent.click(remove);
    await waitFor(() => expect(save).toHaveBeenCalledWith([]));
  });
});

it('does not leak a failed plugin search into the installed plugins tab', async () => {
  mockPluginPanel();
  vi.mocked(hostApiClient.searchPluginMarket).mockRejectedValueOnce(new Error('private backend diagnostic'));
  render(<PluginsPanel access={admin} />);
  fireEvent.click(screen.getByRole('tab', { name:'Market' }));
  const alert = await screen.findByRole('alert');
  expect(alert).toHaveTextContent('Could not load the plugin market');
  expect(alert).not.toHaveTextContent('private backend diagnostic');
  await act(async () => { fireEvent.click(screen.getByRole('tab', { name: /Installed/ })); });
  expect(screen.queryByRole('alert')).toBeNull();
});
