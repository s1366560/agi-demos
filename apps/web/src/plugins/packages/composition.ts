import { createContext, useContext, useMemo, useRef, useState, type ComponentType } from 'react';
import { agentSurface } from '@/host/frame/agentSurface';
import { composerSlot } from '@/host/frame/composerPopup';
import { workspacePorts } from './WorkspaceProvider';
import { planSurfaces } from './PlanSurfaces';
import { tabMessages, retainedView, type RetainedView, useChangesView } from './retainedViews';
import type { PackageMessages } from './translations';
import { settingsModuleUrl } from '@/host/settings/catalog';
import { useSessionLease } from '@/host/sessionLease';
import { IncompatibleUi, pageNeedsReload } from '@/host/clientBootGraph';
import { useClientModule } from '@/host/useClientModule';
import type { UiAssemblyDto } from '@/generated/UiAssemblyDto';
import type { UiLeaseDto } from '@/generated/UiLeaseDto';
import type { ClientPluginProviderProps } from '@agistack/plugin-ui-sdk';

export type Bindings = {
  messages?: PackageMessages;
  runtimes?: ReadonlyMap<string,ClientPluginProviderProps['hostRuntime']>;
  pages?: ReadonlyMap<string,UiLeaseDto>;
  pageOwners?: ReadonlySet<string>;
  embedded?: Pick<ClientPluginProviderProps,'sdk'>;
  chat?: ReturnType<typeof agentSurface>;
  agent?: typeof import('@agistack/agent-runtime-ui').agistackUi.ports.bindings;
  plan?: ReturnType<typeof planSurfaces> | typeof import('@agistack/plan-todo-ui').agistackUi.ports.bindings;
  workspace?: ReturnType<typeof workspacePorts> | typeof import('@agistack/dev-workspace-ui').agistackUi.ports.bindings;
  modelSelector?: ComponentType<{sdk:ClientPluginProviderProps['sdk'];onOpenModelsSettings?:()=>void}>;
  deliverables?: Pick<typeof import('@agistack/deliverables-ui').agistackUi.ports.bindings, 'useDeliverablesHydration'>;
  workflowSdk?: ClientPluginProviderProps['sdk'];
  skillsSdk?: ClientPluginProviderProps['sdk'];
  mcpSdk?: ClientPluginProviderProps['sdk'];
};

const Context = createContext<Bindings>({});
export const PackageBindings = Context.Provider;
export const usePackageBindings = () => useContext(Context);

function useEntry(assembly: UiAssemblyDto, session:string|null, authority:string|undefined, name: string, key: string,
  options?:{settings?:boolean; page?:boolean; slot?:string; viewOnly?:boolean; enabled?:boolean; providerPort?:string}) {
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
  const scoped = !!assembly.session_plugins?.includes(id);
  const standalone = options?.providerPort === 'StandaloneProvider';
  const active = enabled && assembly.active_plugins.includes(id) && (!viewOnly || name === 'agent-runtime' || standalone || !!assembly.parallel_plugins?.includes(id));
  const unsupported = active && standalone && !!view && (scoped || !assembly.parallel_plugins?.includes(id) ||
    view.view.nav_group !== 'standalone' || view.view.renderer !== 'client_module');
  const current = entry && active && !unsupported ? url : undefined;
  const page = !scoped && !!options?.page && active && !!assembly.parallel_plugins?.includes(id);
  // Skills and workflows shipped without UI before their first slot. Keep
  // absent slots unmounted, but report denied or broken declared entries.
  const backendOnly = !!options?.slot && !page && !scoped && !view && !assembly.slots.some(row => row.plugin_id === id);
  const ticket = useSessionLease(id,scoped || page ? current : undefined,session,authority,page);
  const lease = ticket.lease;
  const selector = settings && options?.providerPort === 'LlmProvider';
  const slotPort = options?.slot && options.providerPort;
  // The retained document may still refer to an earlier release. A newer
  // catalog cannot grant an export that the pinned assembly did not expose.
  const boundSlot = slotPort && lease ? lease.assembly.slots.find(row => row.plugin_id === id &&
    row.slot === options.slot && row.id === key && row.renderer === 'client_module' && row.module_url === lease.entry) : slot;
  const missingSlot = !!slotPort && !!lease && !boundSlot;
  const loaded = useClientModule(id, missingSlot ? undefined : page || (scoped && session) ? lease?.entry : current,
    selector ? 'ActiveModelSelector' : viewOnly || options?.providerPort === 'WorkspaceSurface' ? key : slotPort && boundSlot ? boundSlot.export_name ?? 'default' : undefined, undefined,
    viewOnly || options?.providerPort === 'WorkspaceSurface' ? 'views' : undefined, lease?.generation ?? assembly.plugin_generations?.[id],
    lease,selector ? composerSlot : slotPort ? options.slot : undefined,options?.providerPort);
  const error = unsupported ? new IncompatibleUi() : undefined;
  const pageUpdate = page && !!lease && !!current && pageNeedsReload(lease, current);
  return { id, active, entry, scoped, page, pageUpdate, lease, backendOnly, viaSlot: !!slot,
    loaded: error ? {...loaded,error} : ticket.error ? { ...loaded, error:ticket.error, retry:ticket.retry } : loaded,
    denied: active && (!current || missingSlot) };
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

  const a = useEntry(assembly, session, authority, 'agent-runtime', 'chat', {page:true,viewOnly:true});
  const w = useEntry(assembly, session, authority, 'dev-workspace', 'terminal', {page:true, providerPort:'WorkspaceSurface'});
  const l = useEntry(assembly, session, authority, 'llm-router', 'models-config', {settings:true,page:true,providerPort:'LlmProvider'});
  const d = useEntry(assembly, session, authority, 'deliverables', 'changes', {
    page:true, viewOnly:true, providerPort:'DeliverablesProvider',
  });
  const m = useEntry(assembly, session, authority, 'mcp', 'mcp', {page:true,viewOnly:true});
  const s = useEntry(assembly, session, authority, 'skills-rules', 'skills', {page:true,slot:'workspace.resources',providerPort:'SkillsProvider'});
  const flow = useEntry(assembly, session, authority, 'workflows', 'workflows', {page:true, slot:'orchestration.workflows',providerPort:'WorkflowProvider'});
  const schedule = useEntry(assembly, session, authority, 'orchestration', 'schedules', {
    page: true, viewOnly: true, providerPort:'SchedulesProvider',
  });
  const graph = useEntry(assembly, session, authority, 'memory-graph', 'memory', {
    page: true, viewOnly: true, enabled: shouldLoadView('agistack.memory-graph:memory'),
  });
  const cua = useEntry(assembly, session, authority, 'cua', 'computer-use', {
    page: true, viewOnly: true, enabled: shouldLoadView('agistack.cua:computer-use'),
  });
  const team = useEntry(assembly, session, authority, 'subagent-team', 'team', {
    page: true, viewOnly: true, providerPort: 'TeamProvider',
  });
  const assistant = useEntry(assembly, session, authority, 'bot', 'workspace', {
    page:true, viewOnly:true, providerPort:'StandaloneProvider',
  });
  const scheduleViews = {
    schedule:retainedView(schedule,'schedules'),
    flow:retainedView(flow,'workflows'),
  };
  const changes = useChangesView(d.loaded?.component ? d.lease : undefined);
  const retained = [
    retainedView(team,'team'),
    retainedView(d,'changes',{mountWhenVisible:true,props:changes.props}),
  ].filter((view):view is RetainedView => !!view);
  const bot = assistant.loaded?.component;
  const standalone = retainedView(assistant,'workspace');
  const audit = useEntry(assembly, session, authority, 'observability', 'observability', {
    page: true, viewOnly: true, enabled: shouldLoadView('agistack.observability:observability'),
  });
  const workflows = flow.loaded?.component;

  const p = useEntry(assembly, session, authority, 'plan-todo', 'plan', {
    slot:'rightbar.tab.body', providerPort:'PlanSurface',
  });
  const [planLabels,setPlanLabels] = useState<{entry:unknown;labels:ReturnType<typeof tabMessages>}>();
  const plan = useMemo(()=>{
    const entry = p.loaded?.component;
    const catalog = p.lease ?? {plugin_id:p.id,assembly};
    return planSurfaces(entry,input=>setPlanLabels({entry,labels:tabMessages(catalog,input)}));
  },[p.loaded?.component,p.lease]);
  const [workspaceLabels,setWorkspaceLabels] = useState<{entry:unknown;labels:ReturnType<typeof tabMessages>}>();
  const workspace = useMemo(()=>{
    const entry = w.loaded?.component;
    const catalog = w.lease ?? {plugin_id:w.id,assembly};
    return workspacePorts(entry,input=>setWorkspaceLabels({entry,labels:tabMessages(catalog,input)}));
  },[w.loaded?.component,w.lease]);
  if (workspace && w.lease) retained.push({id:w.id,view:w.id+':terminal',key:w.lease.lease_id,mountWhenVisible:true,Component:workspace.Terminal});
  // Agent boot creates a session immediately when it has no workspace port.
  // A pending authorized workspace owns the unsent draft, so wait for that
  // module before mounting Agent. Profiles without a workspace boot normally.
  const waitingForWorkspace = w.active && !workspace && (!w.denied || !!w.entry);
  const frame = useMemo(()=>agentSurface(a.loaded?.component),[a.loaded?.component]);
  const chat = waitingForWorkspace ? undefined : frame;
  const agentEntry = waitingForWorkspace && frame ? { ...a, loaded: undefined, blockedBy: w.id } : a;
  const llm = l.loaded?.component as Bindings['modelSelector'];
  const deliverables = changes.hydration;
  const skills = s.loaded?.component;
  // A lease carries the pinned module and slots. Settings authorization stays
  // in the live assembly. Do not introduce a newer editor into a pinned slot.
  const skillsSettings = useMemo(() => {
    if (!s.lease) return;
    const version = s.lease.graph.plugins.find(item => item.plugin_id === s.id)?.rev;
    const owner = assembly.settings_sections.find(item => item.plugin_id === s.id);
    const url = settingsModuleUrl(owner);
    if (!version || !url?.endsWith('?rev=' + version)) return;
    return owner?.settings_view;
  }, [s.lease]);
  const mcp = m.loaded?.component;
  const sources = useMemo(() => ({ session: chat?.activeSession, workspace: workspace?.workspaceScope }),
    [chat, workspace]);
  const status = ([
    [agentEntry,chat], [w,workspace], [l,llm], [d,deliverables], [m,mcp], [p,plan], [s,skills],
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
  }, [a.page,a.lease,chat,l.page,l.lease,llm,w.page,w.lease,workspace,d.page,d.lease,deliverables,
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
    chat, workspace, modelSelector:llm, deliverables, plan, pages, pageOwners,
    messages: {
      [w.id]: workspace && w.loaded?.messages,
      [p.id]: plan && p.loaded?.messages,
    },
  }), [chat, workspace, llm, deliverables, plan, pages, pageOwners,
    w.loaded?.messages, p.loaded?.messages]);
  const labels = planLabels && planLabels.entry === p.loaded?.component ? planLabels.labels : undefined;
  const tabWorkspace = workspaceLabels && workspaceLabels.entry === w.loaded?.component ? workspaceLabels.labels : undefined;
  const tabLabels = useMemo(()=>({...bindings.messages,[w.id]:tabWorkspace,[d.id]:changes.labels,[p.id]:labels}),
    [bindings.messages,d.id,changes.labels,p.id,labels,w.id,tabWorkspace]);
  const sections = assembly.settings_sections.filter(section => {
    const owner = status.find(row => row.id === section.plugin_id && row.page);
    if (!owner) return true;
    const view = section.settings_view;
    if (!pages.has(owner.id) || !view || view.entry !== owner.entry || !settingsModuleUrl(section)) return false;
    // A release may add Settings at the existing slot URL while an open
    // page still runs the previous module. Keep its slot and lease intact.
    if (!owner.viaSlot) return true;
    if (owner.id === s.id) return skillsSettings?.id === view.id && skillsSettings.entry === view.entry;
    return false;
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
  const embedded = llm ? l.id : undefined;
  return { bindings, tabLabels, visible, pages, retained, standalone, scheduleViews, embedded, generations, sections, sources, unavailable, status,
    pageUpdates:status.filter(item => item.bound && item.pageUpdate).map(item => item.id),
    sessionEntries:status.filter(item => item.scoped).map(item=>({...item,
      controller:item.id === p.id ? plan?.PlanProvider : undefined})) };
}
