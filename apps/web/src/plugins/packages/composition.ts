import { createContext, useContext, useMemo } from 'react';
import { settingsModuleUrl } from '@/host/settings/catalog';
import { useClientModule } from '@/host/useClientModule';
import type { UiAssemblyDto } from '@/generated/UiAssemblyDto';
import type { ClientPluginProviderEntry, RightbarTabRegistration } from '@agistack/plugin-ui-sdk';

type Bindings = {
  agent?: typeof import('@agistack/agent-runtime-ui');
  workspace?: typeof import('@agistack/dev-workspace-ui');
  llm?: typeof import('@agistack/llm-router-ui');
  deliverables?: typeof import('@agistack/deliverables-ui');
  mcp?: typeof import('@agistack/mcp-ui');
};

const Context = createContext<Bindings>({});
export const PackageBindings = Context.Provider;
export const usePackageBindings = () => useContext(Context);

// Provider adapters consume the same ESM namespace as the view. A second copy
// would create unrelated React contexts, Zustand stores and recovery channels.
function useEntry(assembly: UiAssemblyDto, name: string, key: string, settings = false) {
  const id = 'agistack.' + name;
  const view = settings ? undefined : assembly.views.find(row => row.full_view_id === id + ':' + key);
  const section = settings ? assembly.settings_sections.find(row =>
    row.plugin_id === id && row.settings_view?.id === key) : undefined;
  const url = view?.module_url ?? settingsModuleUrl(section);
  const entry = view?.view.entry ?? section?.settings_view?.entry ?? url;
  const loaded = useClientModule(id, entry && assembly.active_plugins.includes(id) ? url : undefined,
    undefined, undefined, 'adapter', assembly.plugin_generations?.[id]);
  return { id, entry, loaded, denied: !!entry && !url };
}

function compatible<T extends object>(entry: ReturnType<typeof useEntry>, fields: (keyof T)[]): T | undefined {
  const exports = entry.loaded?.exports;
  if (!exports) return undefined;
  const complete = fields.every(key => {
    if (!Object.hasOwn(exports, key)) return false;
    const value: unknown = (exports as T)[key];
    if (key === 'activeSession' || key === 'workspaceScope') {
      return !!value && typeof value === 'object' &&
        'subscribe' in value && typeof value.subscribe === 'function' &&
        'getSnapshot' in value && typeof value.getSnapshot === 'function';
    }
    return typeof value === 'function' ||
      (!!value && typeof value === 'object' && '$$typeof' in value);
  });
  return complete ? exports as T : undefined;
}

export function usePackageComposition(assembly: UiAssemblyDto) {
  const a = useEntry(assembly, 'agent-runtime', 'chat');
  const w = useEntry(assembly, 'dev-workspace', 'terminal');
  const l = useEntry(assembly, 'llm-router', 'models-config', true);
  const d = useEntry(assembly, 'deliverables', 'changes');
  const m = useEntry(assembly, 'mcp', 'mcp');
  const agent = compatible<NonNullable<Bindings['agent']>>(a, [
    'AgentPortsProvider', 'AgentRuntimeProvider', 'SessionNavigator', 'useSessionNavigation',
    'activeSession', 'TimelineSettings', 'RecoveryProvider',
  ]);
  const workspace = compatible<NonNullable<Bindings['workspace']>>(w, [
    'WorkspacePortsProvider', 'MountedWorkspaceProvider', 'workspaceScope', 'createFileClient',
    'useWorkspaceRuntime', 'useAgentWorkspace', 'useWorkspaceRescan', 'WorkspaceTreeSidebar',
    'FilesExplorerTab', 'TerminalDockTab',
  ]);
  const llm = compatible<NonNullable<Bindings['llm']>>(l, ['LlmProvider', 'ActiveModelSelector']);
  const deliverables = compatible<NonNullable<Bindings['deliverables']>>(d,
    ['DeliverablesProvider', 'useDeliverablesHydration', 'ChangesReviewTab']);
  const mcp = compatible<NonNullable<Bindings['mcp']>>(m, ['McpProvider', 'useMcpCommands']);
  const bindings = useMemo(() => ({ agent, workspace, llm, deliverables, mcp }),
    [agent, workspace, llm, deliverables, mcp]);
  const sources = useMemo(() => ({ session: agent?.activeSession, workspace: workspace?.workspaceScope }),
    [agent, workspace]);
  const status = [a, w, l, d, m].map((entry, index) => ({
    ...entry, bound: [agent, workspace, llm, deliverables, mcp][index] !== undefined,
  }));
  const unavailable = status.filter(({ entry, bound }) => entry && !bound);
  const blocked = unavailable.map(item => item.id).join(',');
  const visible = useMemo(() => {
    const hidden = new Set(blocked.split(','));
    return assembly.active_plugins.filter(id => !hidden.has(id));
  }, [assembly.active_plugins, blocked]);
  return { bindings, visible, sources, unavailable };
}

export function resolveProvider(entry: ClientPluginProviderEntry, bindings: Bindings) {
  switch (entry.pluginId) {
    case 'agistack.mcp': return bindings.mcp?.McpProvider ?? entry.provider;
    case 'agistack.llm-router': return bindings.llm?.LlmProvider ?? entry.provider;
    case 'agistack.deliverables': return bindings.deliverables?.DeliverablesProvider ?? entry.provider;
    // Workspace and Agent need the transport adapters in their registered wrappers.
    default: return entry.provider;
  }
}

export function resolveTab(entry: RightbarTabRegistration, bindings: Bindings) {
  if (entry.pluginId === 'agistack.dev-workspace') {
    if (entry.kind === 'files') return bindings.workspace?.FilesExplorerTab ?? entry.component;
    if (entry.kind === 'terminal') return bindings.workspace?.TerminalDockTab ?? entry.component;
  }
  if (entry.pluginId === 'agistack.deliverables' && entry.kind === 'changes') {
    return bindings.deliverables?.ChangesReviewTab ?? entry.component;
  }
  return entry.component;
}
