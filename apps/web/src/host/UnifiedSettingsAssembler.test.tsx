import { cleanup, fireEvent, render, screen } from '@testing-library/react';
import { afterEach, expect, it, vi } from 'vitest';

import { usePluginSdk, type HostViewContext, type PluginSettingsViewProps } from '@agistack/plugin-ui-sdk';
import type { UiAssemblySettingsSectionDto } from '@/generated/UiAssemblySettingsSectionDto';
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

it('mounts sandboxed settings client modules in a stretchable host with usable iframe minHeight', async () => {
  vi.spyOn(graph, 'loadClientEntry').mockResolvedValue({
    moduleUrl,
    config: {},
    version: '0.1.0',
    exports: undefined,
    resources: { modules: { [moduleUrl]: 'export default () => null;' }, styles: [] },
  });
  render(editor({}));
  const assembler = screen.getByTestId('unified-settings-assembler');
  expect(assembler).toHaveClass('settings-assembler-host');
  const iframe = await screen.findByTitle('config');
  expect(iframe.tagName).toBe('IFRAME');
  expect(iframe).toHaveAttribute('data-plugin-frame', id);
  expect(iframe).toHaveStyle({ height: '100%', flex: '1 1 auto' });
  const minHeight = Number.parseInt(iframe.style.minHeight, 10);
  expect(Number.isFinite(minHeight) && minHeight >= 360).toBe(true);
});
