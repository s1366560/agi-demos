import { describe, expect, it } from 'vitest';
import {
  formatHostRoute,
  parseHostRoute,
  resolveRouteToViewId,
} from '@/host/layout/urlRouter';
import type { UiAssemblyViewDto } from '@/generated/UiAssemblyViewDto';

function view(pluginId: string, id: string, title: string): UiAssemblyViewDto {
  return {
    plugin_id: pluginId,
    plugin_name: title,
    full_view_id: `${pluginId}:${id}`,
    view: {
      id,
      title,
      icon: 'box',
      renderer: 'client_module',
      entry: 'ui/client.mjs',
      order: 1,
    } as UiAssemblyViewDto['view'],
    module_url: null,
    asset_url: null,
  };
}

describe('Host URL router', () => {
  it('parses all Mission Control routes including hash prefixes and encoded segments', () => {
    expect(parseHostRoute('#/chat/sess-42')).toEqual({
      kind: 'view',
      group: 'work',
      tab: 'chat',
      sessionId: 'sess-42',
    });
    expect(parseHostRoute('/automations/schedules')).toEqual({
      kind: 'view',
      group: 'automations',
      tab: 'schedules',
    });
    expect(parseHostRoute('#/environment/mcp')).toEqual({
      kind: 'view',
      group: 'environment',
      tab: 'mcp',
    });
    expect(parseHostRoute('#/insights/memory')).toEqual({
      kind: 'view',
      group: 'insights',
      tab: 'memory',
    });
    expect(parseHostRoute('#/plugins/market')).toEqual({
      kind: 'plugins',
      tab: 'market',
    });
    expect(parseHostRoute('#/settings/workspace')).toEqual({
      kind: 'settings',
      category: 'workspace',
    });
    expect(parseHostRoute('#/unknown/route')).toBeNull();
  });

  it('formats active shell states and resolves view routes back to full view IDs', () => {
    const views = [
      view('agistack.agent-runtime', 'chat', 'Chat'),
      view('agistack.orchestration', 'schedules', 'Schedules'),
      view('agistack.mcp', 'mcp', 'MCP'),
      view('agistack.memory-graph', 'memory', 'Memory'),
    ];

    expect(
      formatHostRoute({
        activeViewId: 'agistack.agent-runtime:chat',
        activePluginView: views[0],
        activeSessionId: 's-1',
        pluginTab: 'installed',
        settingsOpen: false,
        settingsCategory: 'general',
      }),
    ).toBe('/chat/s-1');

    expect(
      formatHostRoute({
        activeViewId: 'agistack.orchestration:schedules',
        activePluginView: views[1],
        pluginTab: 'installed',
        settingsOpen: false,
        settingsCategory: 'general',
      }),
    ).toBe('/automations/schedules');

    expect(
      formatHostRoute({
        activeViewId: 'host:plugins',
        pluginTab: 'diagnostics',
        settingsOpen: false,
        settingsCategory: 'general',
      }),
    ).toBe('/plugins/diagnostics');

    expect(
      formatHostRoute({
        activeViewId: 'agistack.agent-runtime:chat',
        pluginTab: 'installed',
        settingsOpen: true,
        settingsCategory: 'workspace',
      }),
    ).toBe('/settings/workspace');

    expect(
      resolveRouteToViewId({ kind: 'view', group: 'environment', tab: 'mcp' }, views),
    ).toBe('agistack.mcp:mcp');
    expect(
      resolveRouteToViewId({ kind: 'view', group: 'insights' }, views),
    ).toBe('agistack.memory-graph:memory');
  });
});
