import { MarkdownBody as Markdown } from '@agistack/ui-primitives';
import type { PluginScope, PluginUiSdk } from '@agistack/plugin-ui-sdk';
import type { PrincipalDto } from '@/generated/PrincipalDto';
import type { activeSession } from '@agistack/agent-runtime-ui/scope';
import type { workspaceScope } from '@agistack/dev-workspace-ui/runtime';
import type { NavigationReader } from '@/host/rightbar/assembly';
import { translateForPage, type PackageMessages } from './translations';
import { fileResource } from './navigation';
import { localeRuntime } from '@/i18n/localeRuntime';
import { PLUGIN_IDS, pluginFetch } from '@/services/httpBase';
import { fetchCapabilitiesStatus } from './capabilities';

export interface ScopeSources {
  session?: typeof activeSession;
  workspace?: typeof workspaceScope;
}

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
  readNavigation?: NavigationReader;
  sources?: ScopeSources;
  getActivePlugins?: () => readonly string[];
  getMessages?: () => PackageMessages | undefined;
  getPrincipal: () => PrincipalDto | null;
}, lifetime: AbortSignal) {
  const sessionSource = opts.sources?.session;
  const workspaceSource = opts.sources?.workspace;
  let previous: PluginScope | undefined;
  let previousSource: unknown;
  let previousTeam: unknown;
  let previousWorkspace: unknown;
  let workspaceGeneration = 0;
  const active = (id: string) => opts.getActivePlugins?.().includes(id) === true;
  const reportsCapabilities = pluginId === PLUGIN_IDS.MCP || pluginId === PLUGIN_IDS.OBSERVABILITY;
  let capabilityGeneration = 0;
  let providerState = '';
  const scope: PluginUiSdk['scope'] = {
    subscribe: (listener) => {
      if (lifetime.aborted) return () => {};
      const subscriptions = [
        sessionSource?.subscribe(listener), workspaceSource?.subscribe(listener), localeRuntime.subscribe(listener),
      ];
      const stop = () => {
        lifetime.removeEventListener('abort', stop);
        subscriptions.forEach(dispose => dispose?.());
      };
      lifetime.addEventListener('abort', stop, { once: true });
      return stop;
    },
    getSnapshot: () => {
      if (lifetime.aborted) return inactiveScope;
      const { sessionId, projections: source, teamTasks } = sessionSource?.getSnapshot() ?? { sessionId: null };
      const team = pluginId === 'agistack.subagent-team' ? teamTasks : undefined;
      const workspace = workspaceSource?.getSnapshot();
      const workspaceRevision = workspace?.revision;
      const summary = sessionSource?.getWorkspaceSummary?.();
      const folderCount = summary?.workspace_binding?.folders.length ?? (summary?.workspace_root ? 1 : workspace?.folderCount ?? 0);
      const locale = localeRuntime.getSnapshot().active;
      if (reportsCapabilities) {
        const next = [PLUGIN_IDS.LSP, PLUGIN_IDS.TOOLS_WORKSPACE, PLUGIN_IDS.BROWSER,
          PLUGIN_IDS.CUA, PLUGIN_IDS.MEMORY_GRAPH].map(active).join(',');
        if (next !== providerState) {
          providerState = next;
          capabilityGeneration++;
        }
      }
      if (previous && previous.capabilityGeneration === capabilityGeneration && previous.sessionId === sessionId && previousWorkspace === workspace && previous.folderCount === folderCount
        && previous.locale === locale && source === previousSource && previousTeam === team) return previous;
      const prefix = pluginId + ':';
      const owned = source ? Object.freeze(Object.fromEntries(Object.entries(source)
        .filter(([key]) => key.startsWith(prefix))
        .map(([key, data]) => [key.slice(prefix.length), freeze(structuredClone(data))]))) : empty;
      const projections = team ? Object.freeze({ ...owned, team_tasks: freeze(structuredClone(team)) }) : owned;
      previousTeam = team;
      previousSource = source;
      if (workspace !== previousWorkspace) {
        previousWorkspace = workspace;
        // A successful workspace rescan refreshes metadata without switching
        // roots. Keep the Skills request owner alive to receive its result.
        const sameSkillsRoot = pluginId === PLUGIN_IDS.SKILLS_RULES && workspaceRevision != null &&
          previous?.workspaceRevision === workspaceRevision;
        if (!sameSkillsRoot) workspaceGeneration++;
      }
      previous = Object.freeze({
        sessionId, locale, projections, workspaceRevision, workspaceGeneration, capabilityGeneration, folderCount,
      });
      return previous;
    },
  };

  // Handlers expose fixed operations only. The providing route still checks RBAC and session access.
  const available = (name: string) => {
    if (lifetime.aborted || !active(pluginId)) return false;
    if (pluginId === PLUGIN_IDS.PLAN_TODO && name === 'plan.open') return !!opts.readNavigation?.();
    if ((pluginId === PLUGIN_IDS.DELIVERABLES || pluginId === PLUGIN_IDS.PLAN_TODO || pluginId === PLUGIN_IDS.DEV_WORKSPACE)
      && name === 'workspace.openFile') return !!workspaceSource?.fileResource && active(PLUGIN_IDS.DEV_WORKSPACE) && !!opts.readNavigation?.();
    if (name === 'capabilities.status') return reportsCapabilities;
    if (pluginId !== PLUGIN_IDS.OBSERVABILITY) return false;
    const permissions = opts.getPrincipal()?.permissions ?? [];
    return name === 'memory.distill' && active(PLUGIN_IDS.MEMORY_GRAPH)
      && (permissions.includes('*') || permissions.includes(PLUGIN_IDS.MEMORY_GRAPH + ':write'));
  };
  const commands: PluginUiSdk['commands'] = {
    available,
    async execute<T>(name: string, args?: Record<string, unknown>): Promise<T> {
      if (!available(name)) throw new Error('Command unavailable');
      const { sessionId } = scope.getSnapshot();
      if (name === 'capabilities.status') return await fetchCapabilitiesStatus(active, lifetime) as T;
      if (name === 'memory.distill' && sessionId) {
        const result = await pluginFetch<T>(PLUGIN_IDS.MEMORY_GRAPH, '/distill/' + encodeURIComponent(sessionId), {
          method: 'POST', signal: lifetime,
        });
        lifetime.throwIfAborted();
        if (!available(name) || scope.getSnapshot().sessionId !== sessionId) throw new Error('Command unavailable');
        return result;
      }
      const binding = opts.readNavigation?.();
      if (!binding || binding.sessionId !== sessionId) throw new Error('Inactive navigation scope');
      if (name === 'plan.open') {
        if (!binding.nav.openTab({ entryId: pluginId + ':plan' })) throw new Error('Plan unavailable');
        return undefined as T;
      }
      if (name === 'workspace.openFile' && typeof args?.path === 'string') {
        const spec = fileResource(workspaceSource, args.path, typeof args.line === 'number' ? args.line : undefined,
          typeof args.folderRoot === 'string' ? args.folderRoot : undefined, sessionSource);
        if (!spec || !binding.nav.openResource(spec)) throw new Error('File preview unavailable');
        return undefined as T;
      }
      throw new Error('Command unavailable');
    },
  };
  const translate: PluginUiSdk['ui']['translate'] = (key, params) => {
    const common = localeRuntime.translate(key, params);
    if (lifetime.aborted || common !== key) return common;
    return translateForPage(opts.getMessages?.(), localeRuntime.getSnapshot().active, key, params) ?? common;
  };
  return { scope, commands, ui: { Markdown, translate } };
}
