import { clientPluginRegistry, type ClientPluginProviderEntry } from '@/host/PluginUiSdk';
import { AgentProvider } from './AgentProvider';
import { WorkspaceProvider } from './WorkspaceProvider';
import { SessionSidebar } from './SessionSidebar';
import type { Bindings } from './composition';

type Mount = Pick<ClientPluginProviderEntry, 'pluginId' | 'order'> &
  Partial<Pick<ClientPluginProviderEntry, 'provider'>>;

/** The ordering is a host port dependency. Components come from this page's authorized ESM graph.
 * A session provider keeps its mount point during a lease change, even when no module is bound. */
export function activePackageProviders(active: string[], bindings: Bindings) {
  const providers: Mount[] = clientPluginRegistry.getActiveProviders(active);
  function bind(pluginId: string, order: number, provider: Mount['provider']) {
    if (active.includes(pluginId)) providers.push({ pluginId, order, provider });
  }
  bind('agistack.mcp', 4, bindings.mcp?.McpProvider);
  bind('agistack.dev-workspace', 5, bindings.workspace && WorkspaceProvider);
  bind('agistack.skills-rules', 7, bindings.skills?.SkillsProvider);
  bind('agistack.workflows', 8, bindings.workflows?.WorkflowProvider);
  if (bindings.schedules) bind('agistack.orchestration', 8, undefined);
  if (bindings.team) bind('agistack.subagent-team', 8, undefined);
  bind('agistack.plan-todo', 9, bindings.plan?.PlanProvider);
  bind('agistack.deliverables', 9, bindings.deliverables?.DeliverablesProvider);
  bind('agistack.llm-router', 9, bindings.llm?.LlmProvider);
  bind('agistack.agent-runtime', 10, bindings.agent && AgentProvider);
  return providers.sort((a, b) => a.order - b.order || a.pluginId.localeCompare(b.pluginId));
}

export function activePackageWidgets(active: string[]) {
  const widgets = clientPluginRegistry.getActiveSidebarWidgets(active);
  const pluginId = 'agistack.agent-runtime';
  if (active.includes(pluginId)) widgets.push({ pluginId, id: 'workspace-sessions', order: 10, component: SessionSidebar });
  return widgets.sort((a, b) => a.order - b.order || a.id.localeCompare(b.id));
}
