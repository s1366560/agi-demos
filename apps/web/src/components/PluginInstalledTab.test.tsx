import { act, fireEvent, render, screen } from '@testing-library/react';
import { afterEach, expect, it, vi } from 'vitest';

import { PluginInstalledTab } from './PluginInstalledTab';
import type { InstalledPluginDto } from '@/generated/InstalledPluginDto';
import { localeRuntime } from '@/i18n/localeRuntime';

const plugin: InstalledPluginDto = {
  id: 'demo.metrics', name: 'Metrics', description: 'Text metrics', version: '1.0.0',
  kind: 'wasm_module', source: 'local:/tmp/demo.agipkg', state: 'active',
  enabled: true, listed_by_default: true, can_uninstall: true, last_error: null,
  provides: [], dependencies: [], dependents: ['demo.client'], tools: [],
  permissions_required: [], permissions_granted: [], declared_permissions: [],
  routes: [], ui_views: [], ui_slots: [], ui_commands: [],
  settings_scope: 'tenant', config_schema: null, ui_schema: {}, secret_fields: [], config: {},
  compatibility: {
    state: 'compatible', host_api_version: '0.2.0', required_engine: null,
    current_platform: 'macos', reason: null,
  },
};

afterEach(() => {
  act(() => localeRuntime.setLocale('en'));
});

it('drops completed updates from the batch count when the installed versions refresh', () => {
  const other = { ...plugin, id: 'demo.other' };
  const props = {
    access: { can_manage_plugins: true, can_manage_grants: true },
    onToggle: vi.fn(), onUpdatePermissions: vi.fn(), onUpdate: vi.fn(),
    onUpdateAll: vi.fn(), onUninstall: vi.fn(),
    updates: [plugin, other].map(p => ({
      plugin_id: p.id, name: p.name, current_version: p.version, latest_version: '1.1.0',
      index_id: 'official', source: p.source, is_major_update: false,
      signer_matches_installed: true, compatibility: p.compatibility, available_versions: ['1.1.0'],
    })),
  };
  const { rerender } = render(<PluginInstalledTab {...props} plugins={[plugin, other]} />);
  expect(screen.getByText('Update All (2)')).toBeVisible();
  rerender(<PluginInstalledTab {...props} plugins={[{ ...plugin, version: '1.1.0' }, other]} />);
  expect(screen.getByText('Update All (1)')).toBeVisible();
  expect(screen.queryByTestId('update-available-' + plugin.id)).toBeNull();
});

it('translates installed plugin controls without losing a pending permission grant', async () => {
  const save = vi.fn().mockResolvedValue(undefined);
  render(
    <PluginInstalledTab
      plugins={[plugin]}
      access={{ can_manage_plugins: true, can_manage_grants: true }}
      patchRevision={9}
      onToggle={vi.fn()}
      onUpdatePermissions={save}
      onUpdate={vi.fn()}
      onCheckUpdates={vi.fn()}
      onUninstall={vi.fn()}
    />,
  );
  fireEvent.click(screen.getByText('Compiled WASM (1)'));
  fireEvent.click(screen.getByText('Metrics'));
  fireEvent.click(screen.getByText('Advanced'));
  fireEvent.click(screen.getByText('Permissions'));
  const grant = 'events.publish:demo.*';
  fireEvent.change(screen.getByLabelText('Add capability grant for demo.metrics'), { target: { value: grant } });
  act(() => localeRuntime.setLocale('zh-CN'));

  expect(screen.getByText('编译型 WASM（1）')).toBeVisible();
  expect(screen.getByText('检查更新')).toBeVisible();
  expect(screen.getByText('运行中')).toBeVisible();
  expect(screen.getByText('级联停用（1）')).toHaveAttribute('title', '停用此插件及依赖它的 1 个插件');
  expect(screen.getByText(/本地：\/tmp\/demo\.agipkg/)).toBeVisible();
  expect(screen.getByText('卸载')).toBeVisible();
  expect(screen.getByLabelText('为 demo.metrics 添加权限')).toHaveValue(grant);
  fireEvent.click(screen.getByText('添加'));
  await act(async () => { fireEvent.click(screen.getByText('保存权限')); });
  expect(save).toHaveBeenCalledWith(plugin.id, [grant], 9);
});

it('includes optional notification grants in the installed permission count', () => {
  render(<PluginInstalledTab
    plugins={[{ ...plugin, permissions_required: ['ui:view'], permissions_optional: ['ui:notify'],
      permissions_granted: ['ui:view', 'ui:notify'] }]}
    access={{ can_manage_grants: true }}
    onToggle={vi.fn()} onUpdatePermissions={vi.fn()} onUpdate={vi.fn()} onUninstall={vi.fn()} />);
  fireEvent.click(screen.getByText('Metrics'));
  expect(screen.getByText('2/2')).toBeVisible();
});
