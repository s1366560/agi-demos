import { createContext, useContext, useMemo, useRef } from 'react';
import type { PackageMessages } from './translations';
import { settingsModuleUrl } from '@/host/settings/catalog';
import { pageNeedsReload } from '@/host/clientBootGraph';
import { useSessionLease } from '@/host/sessionLease';
import { useClientModule } from '@/host/useClientModule';
import type { UiAssemblyDto } from '@/generated/UiAssemblyDto';
import type { UiLeaseDto } from '@/generated/UiLeaseDto';
import type { ClientPluginProviderProps, ClientUiContributions, ClientPluginProviderEntry } from '@agistack/plugin-ui-sdk';

export type Bindings = {
  messages?: PackageMessages;
  runtimes?: ReadonlyMap<string,ClientPluginProviderProps['hostRuntime']>;
  pages?: ReadonlyMap<string,UiLeaseDto>;
  pageOwners?: ReadonlySet<string>;
  embedded?: Omit<ClientPluginProviderProps,'children'>;
  agent?: typeof import('@agistack/agent-runtime-ui').agistackUi.ports.bindings;
  plan?: typeof import('@agistack/plan-todo-ui').agistackUi.ports.bindings;
  workspace?: typeof import('@agistack/dev-workspace-ui').agistackUi.ports.bindings;
  llm?: typeof import('@agistack/llm-router-ui').agistackUi.ports.bindings;
  deliverables?: typeof import('@agistack/deliverables-ui').agistackUi.ports.bindings;
  bot?: typeof import('@agistack/bot-ui').agistackUi.ports.bindings;
  schedules?: { SchedulesProvider: ClientPluginProviderEntry['provider'] };
  team?: { TeamProvider: ClientPluginProviderEntry['provider'] };
  workflows?: typeof import('@agistack/workflows-ui').agistackUi.ports.bindings;
  skills?: typeof import('@agistack/skills-rules-ui').agistackUi.ports.bindings;
  mcp?: typeof import('@agistack/mcp-ui').agistackUi.ports.bindings;
};

const Context = createContext<Bindings>({});
export const PackageBindings = Context.Provider;
export const usePackageBindings = () => useContext(Context);

// Provider adapters consume the same ESM namespace as the view. A second copy
// would create unrelated React contexts, Zustand stores and recovery channels.
function useEntry(assembly: UiAssemblyDto, session:string|null, authority:string|undefined, name: string, key: string,
  options?:{settings?:boolean; page?:boolean; slot?:string; viewOnly?:boolean; enabled?:boolean}) {
  const id = 'agistack.' + name;
  const settings = options?.settings;
  const view = settings ? undefined : assembly.views.find(row => row.plugin_id === id && row.full_view_id === id + ':' + key);
  const section = settings ? assembly.settings_sections.find(row =>
    row.plugin_id === id && row.settings_view?.id === key) : undefined;
  const slot = !view && !settings && assembly.slots.find(row =>
    row.plugin_id === id && row.slot === (options?.slot ?? 'rightbar.tab.body') && (options?.slot || row.tab) && row.id === key);
  const url = view?.module_url ?? settingsModuleUrl(section) ?? (slot ? slot.module_url ?? undefined : undefined);
  const entry = view?.view.entry ?? section?.settings_view?.entry ?? (slot ? slot.entry : url);
  // A non-parallel view has no provider to preload. Let its own view host
  // resolve the public export and own errors, retries and style lifetime.
  const viewOnly = options?.viewOnly;
  const enabled = options?.enabled ?? true;
  const active = enabled && assembly.active_plugins.includes(id) && (!viewOnly || !!assembly.parallel_plugins?.includes(id));
  const current = entry && active ? url : undefined;
  const scoped = !!assembly.session_plugins?.includes(id);
  const page = !scoped && !!options?.page && active && !!assembly.parallel_plugins?.includes(id);
  // Skills and workflows shipped without UI before their first slot. Keep
  // absent slots unmounted, but report denied or broken declared entries.
  const backendOnly = !!options?.slot && !page && !scoped && !view && !assembly.slots.some(row => row.plugin_id === id);
  const ticket = useSessionLease(id,scoped || page ? current : undefined,session,authority,page);
  const lease = ticket.lease;
  const loaded = useClientModule(id, page || (scoped && session) ? lease?.entry : current,
    viewOnly ? key : undefined, undefined, viewOnly ? 'views' : 'adapter', lease?.generation ?? assembly.plugin_generations?.[id],lease,false);
  const pageUpdate = page && !!lease && !!current && pageNeedsReload(lease, current);
  return { id, active, entry, scoped, page, pageUpdate, lease, backendOnly, viaSlot: !!slot, loaded: ticket.error ? { ...loaded, error:ticket.error, retry:ticket.retry } : loaded,
    denied: active && !current };
}

type Entry = { scoped: boolean; loaded?: { exports?:object; version?:string } };
function loadedModule(entry: Entry) {
  return entry.loaded?.exports as {agistackUi?: ClientUiContributions} | undefined;
}

function compatible<T extends object>(entry: Entry, fields: (keyof T)[]): T | undefined {
  const module = loadedModule(entry);
  if (!module || (entry.scoped && !module.agistackUi?.sessionProvider)) return undefined;
  const ports = module.agistackUi?.ports;
  const version = entry.loaded?.version;
  // Only pre-contract packages or a pre-version Host can use the signed
  // module namespace. Never downgrade a malformed or newer port descriptor.
  const exports = ports === undefined
    ? (version === undefined || version.startsWith('0.2.') ? module : undefined)
    : ports?.version === 1 ? ports.bindings : undefined;
  if (!exports || typeof exports !== 'object') return undefined;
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

export function workspacePorts(entry: Entry) {
  return compatible<NonNullable<Bindings['workspace']>>(entry, [
    'WorkspacePortsProvider', 'MountedWorkspaceProvider', 'workspaceScope', 'createFileClient',
    'useWorkspaceRuntime', 'useAgentWorkspace', 'useWorkspaceRescan', 'WorkspaceTreeSidebar',
  ]);
}

export function deliverablesPorts(entry: Entry) {
  return compatible<NonNullable<Bindings['deliverables']>>(entry, ['DeliverablesProvider', 'useDeliverablesHydration']);
}

export function usePackageComposition(
  assembly: UiAssemblyDto,
  session: string | null = null,
  authority?: string,
  activeView?: string,
) {
  const activatedViewsRef = useRef<Set<string>>(new Set());
  if (activeView) {
    activatedViewsRef.current.add(activeView);
  }
  const shouldLoadView = (fullViewId: string): boolean =>
    !activeView || activeView === fullViewId || activatedViewsRef.current.has(fullViewId);

  const a = useEntry(assembly, session, authority, 'agent-runtime', 'chat', {page:true});
  const w = useEntry(assembly, session, authority, 'dev-workspace', 'terminal', {page:true});
  const l = useEntry(assembly, session, authority, 'llm-router', 'models-config', {settings:true,page:true});
  const d = useEntry(assembly, session, authority, 'deliverables', 'changes', {page:true});
  const m = useEntry(assembly, session, authority, 'mcp', 'mcp', {page:true});
  const s = useEntry(assembly, session, authority, 'skills-rules', 'skills', {page:true,slot:'workspace.resources'});
  const flow = useEntry(assembly, session, authority, 'workflows', 'workflows', {page:true, slot:'orchestration.workflows'});
  const schedule = useEntry(assembly, session, authority, 'orchestration', 'schedules', {
    page: true, viewOnly: true,
  });
  const graph = useEntry(assembly, session, authority, 'memory-graph', 'memory', {
    page: true, viewOnly: true, enabled: shouldLoadView('agistack.memory-graph:memory'),
  });
  const cua = useEntry(assembly, session, authority, 'cua', 'computer-use', {
    page: true, viewOnly: true, enabled: shouldLoadView('agistack.cua:computer-use'),
  });
  const team = useEntry(assembly, session, authority, 'subagent-team', 'team', {
    page: true, viewOnly: true,
  });
  const assistant = useEntry(assembly, session, authority, 'bot', 'workspace', {page:true});
  // Older signed views do not expose these optional ports. The view's own
  // authorization and compatibility remain independent from background reads.
  const schedules = !!schedule.loaded?.component ? compatible<NonNullable<Bindings['schedules']>>(schedule, ['SchedulesProvider']) : undefined;
  const teamPorts = !!team.loaded?.component ? compatible<NonNullable<Bindings['team']>>(team, ['TeamProvider']) : undefined;
  const bot = compatible<NonNullable<Bindings['bot']>>(assistant, ['RecoveryProvider']);
  const audit = useEntry(assembly, session, authority, 'observability', 'observability', {
    page: true, viewOnly: true, enabled: shouldLoadView('agistack.observability:observability'),
  });
  const workflows = compatible<NonNullable<Bindings['workflows']>>(flow, [
    'WorkflowPanel', 'WorkflowProvider', 'useWorkflowCount',
  ]);
  const p = useEntry(assembly, session, authority, 'plan-todo', 'plan');
  const plan = compatible<NonNullable<Bindings['plan']>>(p, [
    'PlanProvider', 'usePlan', 'usePlanHydration', 'PlanReviewCard', 'ModeToggle', 'TodoDock',
  ]);
  const agentModule = compatible<NonNullable<Bindings['agent']>>(a, [
    'AgentPortsProvider', 'AgentRuntimeProvider', 'SessionNavigator', 'useSessionNavigation',
    'activeSession', 'TimelineSettings', 'RecoveryProvider',
  ]);
  const workspace = workspacePorts(w);
  // Agent boot creates a session immediately when it has no workspace port.
  // A pending authorized workspace owns the unsent draft, so wait for that
  // module before mounting Agent. Profiles without a workspace boot normally.
  const waitingForWorkspace = w.active && !w.denied && !workspace;
  const agent = waitingForWorkspace ? undefined : agentModule;
  const agentEntry = waitingForWorkspace && agentModule ? { ...a, loaded: undefined, blockedBy: w.id } : a;
  const llm = compatible<NonNullable<Bindings['llm']>>(l, ['LlmProvider', 'ActiveModelSelector']);
  const deliverables = deliverablesPorts(d);
  const skills = compatible<NonNullable<Bindings['skills']>>(s, ['SkillsProvider','SkillsPanel','useListSkills']);
  const mcp = compatible<NonNullable<Bindings['mcp']>>(m, ['McpProvider', 'useMcpCommands']);
  const sources = useMemo(() => ({ session: agent?.activeSession, workspace: workspace?.workspaceScope }),
    [agent, workspace]);
  const status = ([
    [agentEntry,agent], [w,workspace], [l,llm], [d,deliverables], [m,mcp], [p,plan], [s,skills],
    [flow,workflows], [schedule,schedule.loaded?.component], [graph,graph.loaded?.component],
    [cua,cua.loaded?.component], [team,team.loaded?.component], [audit,audit.loaded?.component], [assistant,bot],
  ] as const).map(([entry, module]) => ({...entry, bound: !!module}));
  const unbound = status.filter(({ active, bound }) => active && !bound);
  const unavailable = unbound.filter(item => !item.backendOnly);
  const { pages, pageOwners } = useMemo(() => {
    const live = new Map<string,UiLeaseDto>();
    const pageOwners = new Set<string>();
    for (const { page, bound, id, lease } of status) {
      if (!page) continue;
      pageOwners.add(id);
      if (bound && lease) live.set(id,lease);
    }
    return { pages: live, pageOwners };
  }, [a.page,a.lease,agent,l.page,l.lease,llm,w.page,w.lease,workspace,d.page,d.lease,deliverables,
    m.page,m.lease,mcp,s.page,s.lease,skills,flow.page,flow.lease,workflows,schedule.page,schedule.lease,schedule.loaded?.component,
    graph.page,graph.lease,graph.loaded?.component,team.page,team.lease,team.loaded?.component,
    cua.page,cua.lease,cua.loaded?.component,audit.page,audit.lease,audit.loaded?.component,assistant.page,assistant.lease,bot]);
  const generations = useMemo(() => {
    if (!pages.size) return assembly.plugin_generations;
    const values = {...assembly.plugin_generations};
    pages.forEach((lease,id)=>{ values[id]=lease.generation; });
    return values;
  },[pages,assembly.plugin_generations]);
  const bindings = useMemo(() => ({
    agent, workspace, llm, deliverables, mcp, plan, skills, workflows, bot, pages, pageOwners, schedules, team: teamPorts,
    messages: {
      [a.id]: agent && a.loaded?.messages, [w.id]: workspace && w.loaded?.messages, [l.id]: llm && l.loaded?.messages,
      [d.id]: deliverables && d.loaded?.messages, [p.id]: plan && p.loaded?.messages,
    },
  }), [agent, workspace, llm, deliverables, mcp, plan, skills, workflows, bot, pages, pageOwners, schedules, teamPorts,
    a.loaded?.messages, w.loaded?.messages, l.loaded?.messages, d.loaded?.messages, p.loaded?.messages]);
  const sections = assembly.settings_sections.filter(section => {
    const owner = status.find(row => row.id === section.plugin_id && row.page);
    if (!owner) return true;
    const view = section.settings_view;
    if (!pages.has(owner.id) || !view || view.entry !== owner.entry || !settingsModuleUrl(section)) return false;
    // A release may add Settings at the existing slot URL while an open
    // page still runs the previous module. Keep its slot and lease intact.
    if (!owner.viaSlot) return true;
    const settings = loadedModule(owner)?.agistackUi?.settings;
    return !!settings && Object.hasOwn(settings, view.id);
  });
  // A session module can load, fail or change without rebuilding the shell's
  // provider tree. Its ports remain empty until the module is authorized.
  const blocked = unbound.filter(item => !item.scoped).map(item => item.id).join(',');
  const visible = useMemo(() => {
    const hidden = new Set(blocked.split(','));
    return assembly.active_plugins.filter(id => !hidden.has(id));
  }, [assembly.active_plugins, blocked]);
  // This optional provider wraps only its selector. Adding or losing the model
  // capability must not tear down the agent transport and the rest of the UI.
  const embedded = pages.has(l.id) ? l.id : undefined;
  return { bindings, visible, pages, embedded, generations, sections, sources, unavailable, status,
    pageUpdates: status.filter(item => item.bound && item.pageUpdate).map(item => item.id),
    sessionEntries:status.filter(item => item.scoped) };
}
