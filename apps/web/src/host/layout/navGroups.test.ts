import { describe, expect, it } from 'vitest';
import { groupCanvasViews, NAV_GROUPS, resolveNavGroup } from '@/host/layout/navGroups';
import type { UiAssemblyViewDto } from '@/generated/UiAssemblyViewDto';

function makeView(
  pluginId: string,
  viewId: string,
  title: string,
  navGroup?: string,
): UiAssemblyViewDto {
  return {
    plugin_id: pluginId,
    plugin_name: title,
    full_view_id: `${pluginId}:${viewId}`,
    view: {
      id: viewId,
      title,
      icon: 'box',
      renderer: 'client_module',
      entry: 'ui/client.mjs',
      order: 10,
      ...(navGroup ? { nav_group: navGroup } : {}),
    } as UiAssemblyViewDto['view'],
    module_url: `/api/v1/plugins/${pluginId}/assets/ui/client.mjs`,
    asset_url: null,
  };
}

describe('Mission Control 4-group navigation', () => {
  it('maps built-in plugins into Work, Automations, Environment, and Insights in canonical order', () => {
    const views = [
      makeView('agistack.observability', 'observability', 'Observability'),
      makeView('agistack.mcp', 'mcp', 'MCP'),
      makeView('agistack.orchestration', 'schedules', 'Schedules'),
      makeView('agistack.agent-runtime', 'chat', 'Chat'),
      makeView('agistack.memory-graph', 'memory', 'Memory'),
      makeView('thirdparty.custom', 'widget', 'Custom Tool'),
    ];

    const grouped = groupCanvasViews(views);
    expect(grouped.map((g) => g.id)).toEqual([...NAV_GROUPS]);
    expect(grouped[0]!.views.map((v) => v.plugin_id)).toEqual(['agistack.agent-runtime']);
    expect(grouped[1]!.views.map((v) => v.plugin_id)).toEqual(['agistack.orchestration']);
    expect(grouped[2]!.views.map((v) => v.plugin_id)).toEqual(['agistack.mcp', 'thirdparty.custom']);
    expect(grouped[3]!.views.map((v) => v.plugin_id)).toEqual(['agistack.observability', 'agistack.memory-graph']);
  });

  it('honors explicit manifest nav_group overrides and omits empty groups', () => {
    const view = makeView('thirdparty.planner', 'board', 'Planner', 'automations');
    expect(resolveNavGroup(view)).toBe('automations');
    const grouped = groupCanvasViews([view]);
    expect(grouped).toHaveLength(1);
    expect(grouped[0]!.id).toBe('automations');
  });
});
