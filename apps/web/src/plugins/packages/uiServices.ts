import { lazy } from 'react';
import type { PluginScope, PluginUiSdk } from '@agistack/plugin-ui-sdk';
import type { PrincipalDto } from '@/generated/PrincipalDto';
import { useSessionStore } from '@/plugins/agent-runtime/sessionStore';
import { useWorkspaceStore } from '@/plugins/dev-workspace/workspaceStore';
import { getActiveWorkspaceFolders } from '@/components/workspace/workspaceUtils';
import { useRightbarStore } from '@/host/rightbar/dockStore';
import { localeRuntime } from '@/i18n/localeRuntime';
import { PLUGIN_IDS, pluginFetch } from '@/services/httpBase';
import { fetchCapabilitiesStatus } from '@/plugins/pluginRoutesFallback';

const Markdown = lazy(() => import('@/components/MarkdownBody').then(m => ({ default: m.MarkdownBody })));
const empty = Object.freeze({});
const inactiveScope: PluginScope = Object.freeze({ sessionId: null, folderCount: 0, locale: 'en', projections: empty });
function freeze(value: unknown): unknown {
  if (value && typeof value === 'object') {
    for (const item of Object.values(value)) freeze(item);
    Object.freeze(value);
  }
  return value;
}

/** Only publish detached, plugin-owned projections. Never hand the stores to client modules. */
export function createUiServices(pluginId: string, opts: {
  getActivePlugins?: () => readonly string[];
  getPrincipal: () => PrincipalDto | null;
}, lifetime: AbortSignal) {
  let previous: PluginScope | undefined;
  let previousSource: unknown;
  let previousWorkspace: unknown;
  let workspaceGeneration = 0;
  const scope: PluginUiSdk['scope'] = {
    subscribe: (listener) => {
      if (lifetime.aborted) return () => {};
      const subscriptions = [
        useSessionStore.subscribe(listener), useWorkspaceStore.subscribe(listener), localeRuntime.subscribe(listener),
      ];
      const stop = () => {
        lifetime.removeEventListener('abort', stop);
        subscriptions.forEach(dispose => dispose());
      };
      lifetime.addEventListener('abort', stop, { once: true });
      return stop;
    },
    getSnapshot: () => {
      if (lifetime.aborted) return inactiveScope;
      const session = useSessionStore.getState();
      const sessionId = session.activeSessionId;
      const snapshot = sessionId ? session.snapshotsBySession[sessionId] : undefined;
      const source = snapshot?.plugin_projections;
      const workspace = useWorkspaceStore.getState().workspaceInfo;
      const workspaceRevision = workspace?.revision;
      const locale = localeRuntime.getSnapshot().active;
      if (previous && previous.sessionId === sessionId && previousWorkspace === workspace
        && previous.locale === locale && source === previousSource) return previous;
      const prefix = pluginId + ':';
      const projections = source ? Object.freeze(Object.fromEntries(Object.entries(source)
        .filter(([key]) => key.startsWith(prefix))
        .map(([key, data]) => [key.slice(prefix.length), freeze(structuredClone(data))]))) : empty;
      previousSource = source;
      if (workspace !== previousWorkspace) {
        previousWorkspace = workspace;
        workspaceGeneration++;
      }
      previous = Object.freeze({
        sessionId, locale, projections, workspaceRevision, workspaceGeneration, folderCount: getActiveWorkspaceFolders(workspace).length,
      });
      return previous;
    },
  };

  // Handlers expose fixed operations only. The providing route still checks RBAC and session access.
  const active = (id: string) => opts.getActivePlugins?.().includes(id) === true;
  const available = (name: string) => {
    if (lifetime.aborted || !active(pluginId)) return false;
    if (pluginId === PLUGIN_IDS.PLAN_TODO && name === 'plan.open') return true;
    if (pluginId === PLUGIN_IDS.DELIVERABLES && name === 'workspace.openFile') return active(PLUGIN_IDS.DEV_WORKSPACE);
    if (pluginId !== PLUGIN_IDS.OBSERVABILITY) return false;
    if (name === 'capabilities.status') return true;
    const permissions = opts.getPrincipal()?.permissions ?? [];
    return name === 'memory.distill' && active(PLUGIN_IDS.MEMORY_GRAPH)
      && (permissions.includes('*') || permissions.includes(PLUGIN_IDS.MEMORY_GRAPH + ':write'));
  };
  const commands: PluginUiSdk['commands'] = {
    available,
    async execute<T>(name: string, args?: Record<string, unknown>): Promise<T> {
      if (!available(name)) throw new Error('Command unavailable');
      const { sessionId } = scope.getSnapshot();
      if (name === 'capabilities.status') return await fetchCapabilitiesStatus(active) as T;
      if (name === 'memory.distill' && sessionId) {
        return pluginFetch<T>(PLUGIN_IDS.MEMORY_GRAPH, '/distill/' + encodeURIComponent(sessionId), { method: 'POST' });
      }
      if (name === 'plan.open') {
        useRightbarStore.getState().openTab(sessionId ?? 'default', {
          id: 'tab:plan', kind: 'plan', title: 'Plan', closable: true,
        });
        return undefined as T;
      }
      if (name === 'workspace.openFile' && typeof args?.path === 'string' && typeof args.folderRoot === 'string') {
        useRightbarStore.getState().openTab(sessionId ?? 'default', {
          id: 'tab:files', kind: 'files', title: args.path.split(/[\\/]/).pop() || args.path,
          closable: false, params: { path: args.path, folderRoot: args.folderRoot },
        });
        return undefined as T;
      }
      throw new Error('Command unavailable');
    },
  };
  return { scope, commands, ui: { Markdown, translate: localeRuntime.translate.bind(localeRuntime) } };
}
