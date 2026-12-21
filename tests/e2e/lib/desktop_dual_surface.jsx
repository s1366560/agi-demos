// Compiled only for dual-mount tests in Electron or Chrome. All panels are
// children of the original document with its existing authentication context.
import { useEffect, useMemo, useState } from 'react';
import { PluginSdkProvider } from '@agistack/plugin-ui-sdk';
import { useClientModule } from '@/host/useClientModule';
import { LeasedSurface } from '@/host/LeasedSurface';
import { PluginSurface } from '@/host/PluginSurface';
import { useHostPluginSdk } from '@/host/useHostPluginSdk';
import { usePackageBindings } from '@/plugins/packages/composition';
import { PackageRecovery } from '@/plugins/packages/RecoveryProvider';
import { catalog } from '@/host/rightbar/assembly';

const exportsByPlugin = {
  'skills-rules': 'SkillsPanel', workflows: 'WorkflowPanel',
  'plan-todo': 'PlanReviewCard', rightbar: 'Rightbar',
};
const providers = {
  'plan-todo': 'PlanProvider', workflows: 'WorkflowProvider', 'skills-rules': 'SkillsProvider',
  deliverables: 'DeliverablesProvider', mcp: 'McpProvider', bot: 'RecoveryProvider',
};

// Each layout owns its own dock destination. Use the actual tab catalog
// assembled by the Host, and open its guide through the public dock model.
function Dock({ Component, sessionId, assembly, sdk, target, lease }) {
  const props = useMemo(() => {
    const {entries} = catalog(assembly.slots, assembly.active_plugins, sessionId, sdk.ui.translate);
    if (!entries.length) throw Error('Empty rightbar catalog');
    return {
      storageKey: 'test-' + lease.lease_id, sessionId, entries,
      compact: false, right: target, overlay: target, bottom: null,
      bind(model) { model.guide('right'); return () => {}; },
      present() {}, renderTab: () => null,
    };
  }, [sessionId, assembly, sdk, target, lease]);
  return <Component sdk={sdk} props={props}/>;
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
  const loaded = useClientModule(id, lease.entry, exportsByPlugin[name] ?? 'default',
    undefined, undefined, lease.generation, lease);
  const dictionaries = usePackageBindings().messages;
  const messages = useMemo(() => ({...dictionaries, [id]:loaded?.messages}), [id, loaded?.messages, dictionaries]);
  const makeSdk = useHostPluginSdk(assembly.active_plugins, host.principal, host.onNavigateView,
    host.onNotify, host.onAssemblyChanged, assembly.plugin_generations, scope, undefined, pages, messages);
  const sdk = makeSdk(id);
  if (loaded?.error) return <output role="alert">{loaded.error.message}</output>;
  if (!loaded?.component) return null;
  const Component = loaded.component;
  const Provider = loaded.exports[providers[name]];
  if (providers[name] && !Provider) throw Error('Missing provider for ' + name);
  const render = target => {
    const surface = name === 'rightbar'
      ? <Dock {...{ Component, sessionId, assembly, sdk, target, lease }}/>
      : <Component sdk={sdk} host={host} config={loaded.config} />;
    if (name === 'bot') return <PackageRecovery sdk={sdk} Provider={Provider}>{surface}</PackageRecovery>;
    return Provider
      ? <Provider sdk={sdk} hostRuntime={runtime}>{surface}</Provider> : surface;
  };
  return <PluginSdkProvider sdk={sdk} sessionId={sessionId}>
    <PluginSurface messages={loaded.messages}>
      <LeasedSurface id={id} styles={[
        ...Array.from(document.querySelectorAll('link[rel="stylesheet"][href^="/assets/"]'), link=>link.href),
        ...(loaded.styles ?? []),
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
      style={{ flex:'1 1 0', minWidth:0, position:'relative', overflow:'auto', contain:'strict', background:'var(--bg-surface)' }}>
      <header style={{ background:'#17263a', color:'white', padding:'10px 14px', fontSize:14 }}>
        {item.lease.plugin_id} · {item.lease.graph.plugins.find(p=>p.plugin_id===item.lease.plugin_id).version}
        {item.stage === 'rollback' ? ' (rollback)' : ''}
      </header>
      <SignedSurface item={item} host={host} sources={sources} runtime={runtimes.get(item.lease.plugin_id)}/>
    </section>)}
  </aside>;
}
