import { cleanup, fireEvent, render, screen } from '@testing-library/react';
import { afterEach, expect, it, vi } from 'vitest';

import { usePluginSdk, type HostViewContext, type PluginSettingsViewProps } from '@agistack/plugin-ui-sdk';
import { PackageBindings } from '@/plugins/packages/composition';
import type { UiAssemblySettingsSectionDto } from '@/generated/UiAssemblySettingsSectionDto';
import type { UiLeaseDto } from '@/generated/UiLeaseDto';
import * as graph from './clientBootGraph';
import { clientPluginRegistry } from './PluginUiSdk';
import { UnifiedSettingsAssembler } from './UnifiedSettingsAssembler';

const id = 'demo.settings';
const moduleUrl = '/api/v1/plugins/' + id + '/modules/' + 'd'.repeat(64) + '/ui/client.mjs';
const assetUrl = '/api/v1/plugins/' + id + '/assets/ui/client.mjs';
const section: UiAssemblySettingsSectionDto = {
  plugin_id: id, plugin_name: 'Demo', description: '', scope: 'tenant', category: null,
  schema: null, ui_schema: {}, secret_fields: [], value: { language: 'en' },
  settings_view: {
    id: 'config', title: 'Configure', description: '', icon: '', nav_group: 'settings', order: 0,
    chrome: 'standard', renderer: 'client_module', entry: 'ui/client.mjs', declarative_spec: null,
  },
  settings_asset_url: null, settings_module_url: moduleUrl,
};

function editor(changes: Partial<UiAssemblySettingsSectionDto>, inactive = false, onNavigateView = vi.fn()) {
  return <UnifiedSettingsAssembler section={{ ...section, ...changes }} principal={null} inactive={inactive}
    onNavigateView={onNavigateView} onRefreshAssembly={vi.fn()} onNotify={vi.fn()} />;
}

afterEach(() => { cleanup(); vi.restoreAllMocks(); });

it.each([
  ['module', moduleUrl, { settings_asset_url: assetUrl }],
  ['legacy asset', assetUrl, { settings_module_url: undefined, settings_asset_url: assetUrl }],
] as const)('injects the settings SDK and section into an authorized %s without selecting its canvas', async (_, url, changes) => {
  const load = vi.spyOn(graph, 'loadClientEntry').mockResolvedValue({
    moduleUrl, config: {}, exports: {
      agistackUi: {
        sdkVersion: 1, views: { config: () => <div>Wrong surface</div> },
        settings: { config: (props: PluginSettingsViewProps) =>
          <div>{usePluginSdk().pluginId} / {String(props.section.value.language)}</div> },
      },
    },
  });
  const ui = render(editor(changes));
  await screen.findByText('demo.settings / en');
  expect(load.mock.calls[0].slice(0, 2)).toEqual([id, url]);
  expect(screen.queryByText('Wrong surface')).toBeNull();
  ui.rerender(editor(changes, true));
  expect(screen.queryByText('demo.settings / en')).toBeNull();
  expect(load).toHaveBeenCalledTimes(1);
});

it('preserves navigation for legacy settings modules exporting a View', async () => {
  const navigate = vi.fn();
  vi.spyOn(graph, 'loadClientEntry').mockResolvedValue({
    moduleUrl, config: {}, exports: {
      View: ({host}: {host: HostViewContext}) => <button onClick={() => host.onNavigateView('demo:home')}>Home</button>,
    },
  });
  render(editor({ settings_module_url: undefined, settings_asset_url: assetUrl }, false, navigate));
  fireEvent.click(await screen.findByText('Home'));
  expect(navigate).toHaveBeenCalledWith('demo:home');
});

it('keeps schema-only settings on the schema renderer even after visiting a leased view of the same plugin', () => {
  const load = vi.spyOn(graph, 'loadClientEntry');
  const viewEntry = '/api/v1/plugins/' + id + '/leases/00000000-0000-4000-8000-000000000001/modules/' + 'd'.repeat(64) + '/ui/client.mjs';
  const viewLease = {
    scope: 'page', plugin_id: id, lease_id: '00000000-0000-4000-8000-000000000001',
    entry: viewEntry, generation: 'g1', expires_at_ms: Date.now() + 60_000,
    graph: { plugins: [{ plugin_id: id, rev: 'd'.repeat(64), sandbox: true, config: {}, external_imports: [], entries: [viewEntry] }] },
    assembly: { active_plugins: [id], views: [], commands: [], slots: [], settings_sections: [] },
  } satisfies UiLeaseDto;
  render(
    <PackageBindings value={{ pages: new Map([[id, viewLease]]) }}>
      <UnifiedSettingsAssembler
        section={{
          ...section,
          settings_view: null,
          settings_module_url: undefined,
          settings_asset_url: null,
          schema: { type: 'object', properties: { mode: { type: 'string', title: 'Mode' } } },
          value: { mode: 'safe' },
        }}
        principal={null}
        onNavigateView={vi.fn()}
        onRefreshAssembly={vi.fn()}
        onNotify={vi.fn()}
      />
    </PackageBindings>,
  );
  expect(load).not.toHaveBeenCalled();
  expect(screen.getByText('Mode')).toBeVisible();
});

it('falls back to a static registration only when the manifest does not declare an entry', async () => {
  const unregister = clientPluginRegistry.registerSettingsView(id + ':config', () => <div>Local editor</div>);
  const load = vi.spyOn(graph, 'loadClientEntry').mockRejectedValue(new Error('not authorized'));
  try {
    const ui = render(editor({}));
    await screen.findByRole('alert');
    expect(screen.queryByText('Local editor')).toBeNull();
    ui.rerender(editor({ settings_module_url: undefined }));
    expect(screen.queryByText('Local editor')).toBeNull();
    ui.rerender(editor({ settings_module_url: undefined, settings_view: { ...section.settings_view!, entry: null } }));
    expect(screen.getByText('Local editor')).toBeVisible();
    expect(load).toHaveBeenCalledTimes(1);
  } finally { unregister(); }
});
