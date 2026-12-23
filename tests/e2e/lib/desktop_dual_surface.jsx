// Compiled only for dual-mount tests in Electron or Chrome. All panels are
// children of the original document with its existing authentication context.
import { useEffect, useMemo, useState } from 'react';
import { PluginSdkProvider } from '@agistack/plugin-ui-sdk';
import { useClientModule } from '@/host/useClientModule';
import { LeasedSurface } from '@/host/LeasedSurface';
import { PluginSurface } from '@/host/PluginSurface';
import { useHostPluginSdk } from '@/host/useHostPluginSdk';
import { usePackageBindings } from '@/plugins/packages/composition';
import { pageServices } from '@/host/frame/hostPage';
import { LayoutFrame } from '@/host/rightbar/LayoutFrame';
import { catalog } from '@/host/rightbar/assembly';

const exportsByPlugin = {
  'skills-rules': 'SkillsPanel', workflows: 'WorkflowPanel',
  'plan-todo': 'PlanReviewCard', rightbar: 'Rightbar',
};

// Each layout owns its own dock destination. Use the actual tab catalog
// assembled by the Host, and open its guide through the public dock model.
function Dock({ Component, sessionId, assembly, sdk, target, lease }) {
  const props = useMemo(() => {
    const {entries} = catalog(assembly.slots, assembly.active_plugins, sessionId, sdk.ui.translate);
    if (!entries.length) throw Error('Empty rightbar catalog');
    return {
      storageKey: 'test-' + lease.lease_id, sessionId, entries,
      // Three stages share the page. Reserve the compact dock from the first
      // mount so adding a stage never switches the existing portal target.
      compact: true, right: target?.getRootNode()?.host?.closest('[data-test-dock]'),
      overlay: target?.getRootNode()?.host?.closest('[data-test-dock]'), bottom: null,
      bind(model) { model.toggleRightbar(); return () => {}; },
      present() {}, renderTab: () => null,
    };
  }, [sessionId, assembly, sdk, target, lease]);
  return <LayoutFrame Frame={Component} sdk={sdk} props={props} local/>;
}

function SignedSurface({ item, host, sources, runtime }) {
  const { sessionId, lease, assembly, snapshot } = item;
  const id = lease.plugin_id;
  const name = id.slice('agistack.'.length);
  const pages = useMemo(() => new Map([[id, lease]]), [id, lease]);
  // The composer continues using its own live session. Each newly mounted
  // panel is scoped to the real session created for that release.
  const scope = useMemo(() => {
    const value = { sessionId, projections: snapshot.plugin_projections, teamTasks: snapshot.team_tasks };
    return { workspace: sources?.workspace, session: {
      subscribe: () => () => {},
      getSnapshot: () => value,
    }};
  }, [sources?.workspace, snapshot, sessionId]);
  const bindings = usePackageBindings();
  // Each test surface owns a pinned lease. A change to the main composer's
  // active provider must not remount this independent panel mid-upgrade.
  const guestProvider = {'plan-todo':'PlanProvider',bot:'StandaloneProvider','skills-rules':'SkillsProvider',orchestration:'SchedulesProvider',workflows:'WorkflowProvider'}[name];
  const loaded = useClientModule(id, lease.entry, name === 'bot' ? 'workspace' : exportsByPlugin[name] ?? 'default',
    undefined, name === 'bot' ? 'views' : undefined, lease.generation, lease, name === 'rightbar' ? 'workspace.rightbar' : undefined,
    name === 'deliverables' ? 'DeliverablesProvider' : guestProvider);
  const dictionaries = bindings.messages;
  const messages = useMemo(() => ({...dictionaries, [id]:loaded?.messages}), [id, loaded?.messages, dictionaries]);
  const makeSdk = useHostPluginSdk(assembly.active_plugins, host.principal, host.onNavigateView,
    host.onNotify, host.onAssemblyChanged, assembly.plugin_generations, scope, undefined, pages, messages);
  const sdk = makeSdk(id);
  const page = useMemo(()=>name === 'bot' && pageServices(sdk,()=>true,()=>{}),[name,sdk]);
  if (loaded?.error) return <output role="alert">{loaded.error.message}</output>;
  if (!loaded?.component) return null;
  const Component = loaded.component;
  const render = target => {
    const surface = name === 'rightbar'
      ? <Dock {...{ Component, sessionId, assembly, sdk, target, lease }}/>
      : <Component sdk={sdk} host={host} config={loaded.config} pageServices={page} />;
    return surface;
  };
  return <PluginSdkProvider sdk={sdk} sessionId={sessionId}>
    <PluginSurface messages={loaded.messages}>
      <LeasedSurface id={id} styles={[
        ...Array.from(document.querySelectorAll('link[rel="stylesheet"][href^="/assets/"]'), link=>link.href),
      ]}>{render}</LeasedSurface>
    </PluginSurface>
  </PluginSdkProvider>;
}

export function DesktopSurfaces({ host, sources, runtimes }) {
  const [items, setItems] = useState([]);
  useEffect(() => {
    const mount = ({detail}) => setItems(previous => detail ? [...previous, detail] : []);
    window.addEventListener('test-desktop-mount', mount);
    return () => window.removeEventListener('test-desktop-mount', mount);
  }, []);
  if (!items.length) return null;
  return <aside data-testid="desktop-surfaces" style={{ position:'fixed', inset:'0 0 22% 0', zIndex:10000,
    display:'flex', gap:6, background:'var(--bg-canvas)' }}>
    {items.map(item => <section key={item.lease.lease_id} data-test-stage={item.stage}
      style={{ flex:'1 1 0', minWidth:0, position:'relative', overflow:'auto', contain:'strict', background:'var(--bg-surface)',
        ...(item.lease.plugin_id==='agistack.rightbar' && {display:'flex',flexDirection:'column'}) }}>
      <header style={{ background:'#17263a', color:'white', padding:'10px 14px', fontSize:14 }}>
        {item.lease.plugin_id} · {item.lease.graph.plugins.find(p=>p.plugin_id===item.lease.plugin_id).version}
        {item.stage === 'rollback' ? ' (rollback)' : ''}
      </header>
      <div data-test-dock="" style={item.lease.plugin_id==='agistack.rightbar'
        ? {position:'relative',flex:1,minHeight:0} : {display:'contents'}}>
        <SignedSurface item={item} host={host} sources={sources} runtime={runtimes.get(item.lease.plugin_id)}/>
      </div>
    </section>)}
  </aside>;
}
