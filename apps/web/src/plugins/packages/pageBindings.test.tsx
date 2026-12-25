import { act, cleanup, renderHook, waitFor } from '@testing-library/react';
import { afterEach, expect, it, vi } from 'vitest';
import type { UiAssemblyDto } from '@/generated/UiAssemblyDto';
import { usePackageComposition } from './composition';

const modules = vi.hoisted(() => {
  const base = () => null;
  return {
    agistackUi:{sdkVersion:1}, AgentPortsProvider:base, AgentRuntimeProvider:base, SessionNavigator:base,
    useSessionNavigation:base, activeSession:{subscribe:base,getSnapshot:base}, TimelineSettings:base,
    RecoveryProvider:base, LlmProvider:base, ActiveModelSelector:base,
  };
});
vi.mock('@/host/useClientModule',() => ({
  useClientModule:vi.fn((owner:string,url?:string) => !url ? undefined : owner === 'agistack.llm-router' ? {component:modules.ActiveModelSelector} : {component:modules.AgentRuntimeProvider}),
}));

const agent='agistack.agent-runtime';
const model='agistack.llm-router';
const publication=(rev:string) => {
  const url=(id:string) => '/api/v1/plugins/'+id+'/assets/ui/client.mjs?rev='+rev.repeat(64);
  return {active_plugins:[agent,model],parallel_plugins:[agent,model],slots:[],commands:[],
    views:[{plugin_id:agent,full_view_id:agent+':chat',view:{entry:'ui/client.mjs'},module_url:url(agent)}],
    settings_sections:[{plugin_id:model,settings_module_url:url(model),settings_view:{
      renderer:'client_module',id:'models-config',entry:'ui/client.mjs',
    }}],plugin_generations:{[agent]:rev,[model]:rev},
  } as unknown as UiAssemblyDto;
};
afterEach(() => { cleanup(); vi.unstubAllGlobals(); });

it('mounts one page lease per provider, not one per session or activation', async () => {
  const renewals = new Map<string,object>();
  const opens:string[]=[];
  let denied=false;
  const fetch=vi.fn(async (path:string,init:RequestInit)=>{
    if (init.method==='DELETE') return new Response(null,{status:204});
    if (denied) return new Response('',{status:403});
    if (path.endsWith('/renew')) return Response.json(renewals.get(path));
    const request=JSON.parse(String(init.body));
    const id=request.plugin_id;
    opens.push(id);
    expect(request.session_id).toBeUndefined();
    const uuid=crypto.randomUUID();
    const rev='a'.repeat(64);
    const entry='/api/v1/plugins/'+id+'/leases/'+uuid+'/modules/'+rev+'/ui/client.mjs';
    const lease={scope:request.scope,plugin_id:id,lease_id:uuid,entry,generation:'lease-activation',expires_at_ms:Date.now()+86_400_000,
      graph:{plugins:[{plugin_id:id,rev,sandbox:true, external_imports:[],entries:[entry]}]},assembly:{active_plugins:[id]}};
    renewals.set(path+'/'+uuid+'/renew',lease);
    return Response.json(lease);
  });
  vi.stubGlobal('fetch',fetch);
  const ui=renderHook(({rev,sid}) => usePackageComposition(publication(rev),sid,'owner'),
    {initialProps:{rev:'a',sid:'A'}});
  expect(ui.result.current.visible).toEqual([]);
  expect(ui.result.current.bindings.pageOwners).toEqual(new Set([agent, model]));
  await waitFor(()=>expect(ui.result.current.visible).toEqual([agent,model]));
  const pages=ui.result.current.pages;
  expect(pages.size).toBe(2);
  expect(ui.result.current.pageUpdates).toEqual([]);
  expect(ui.result.current.embedded).toBe(model);
  await act(async()=>ui.rerender({rev:'b',sid:'B'}));
  expect(opens).toEqual([agent,model]);
  expect(ui.result.current.pages.get(agent)).toBe(pages.get(agent));
  expect(ui.result.current.pages.get(model)).toBe(pages.get(model));
  expect(ui.result.current.visible).toEqual([agent,model]);
  expect(ui.result.current.pageUpdates).toEqual([agent,model]);
  // Rolling back to the exact UI already loaded needs no refresh.
  await act(async()=>ui.rerender({rev:'a',sid:'B'}));
  expect(ui.result.current.pageUpdates).toEqual([]);
  expect(opens).toEqual([agent,model]);
  denied=true;
  ui.rerender({rev:'c',sid:'B'});
  await waitFor(()=>expect(ui.result.current.visible).toEqual([]));
  expect(ui.result.current.bindings.chat).toBeUndefined();
  expect(ui.result.current.pages.size).toBe(0);
  expect(ui.result.current.pageUpdates).toEqual([]);
  expect(ui.result.current.bindings.pageOwners).toEqual(new Set([agent, model]));
  expect(ui.result.current.embedded).toBeUndefined();
  expect(ui.result.current.sections).toHaveLength(0);
});

it('does not run a static provider when a parallel module is no longer authorized', () => {
  const data=publication('a');
  data.views=[];
  data.settings_sections=[];
  const ui=renderHook(()=>usePackageComposition(data,'A','owner'));
  expect(ui.result.current.visible).toEqual([]);
});

it.each([
  ['agistack.skills-rules', 'workspace.resources', 'skills'],
  ['agistack.workflows', 'orchestration.workflows', 'workflows'],
])('does not report an absent UI on a backend-only %s release', async (id, slot, key) => {
  const { useClientModule } = await import('@/host/useClientModule');
  vi.mocked(useClientModule).mockClear();
  const data: UiAssemblyDto = {
    active_plugins: [id], parallel_plugins: [], views: [], settings_sections: [], slots: [], commands: [],
  };
  const ui = renderHook((assembly: UiAssemblyDto) => usePackageComposition(assembly), { initialProps: data });
  expect(ui.result.current.unavailable).toEqual([]);
  expect(ui.result.current.visible).toEqual([]);
  expect(ui.result.current.pages.size).toBe(0);

  // A declared entry without a module grant must still report a denial.
  const contribution: UiAssemblyDto['slots'][number] = {
    plugin_id: id, slot, id: key, title: key, description: '', order: 0, badge: null, renderer: 'client_module',
    action_view: null, action_event: null, scope: 'root', entry: 'ui/client.mjs', export_name: null,
    match_key: null, module_url: null, asset_url: null,
  };
  ui.rerender({ ...data, slots: [contribution] });
  expect(ui.result.current.unavailable).toMatchObject([{ id, denied: true }]);
  expect(ui.result.current.visible).toEqual([]);

  // A package advertised for parallel UI still needs its declared slot.
  ui.rerender({ ...data, parallel_plugins: [id] });
  expect(ui.result.current.unavailable).toMatchObject([{ id, denied: true }]);
  expect(ui.result.current.bindings.pageOwners).toEqual(new Set([id]));
  expect(ui.result.current.visible).toEqual([]);
  expect(vi.mocked(useClientModule).mock.calls.filter(([owner, url]) => owner === id && url)).toHaveLength(0);

  const entry = '/api/v1/plugins/' + id + '/assets/ui/client.mjs';
  const declared = { ...data, slots: [{ ...contribution, module_url: entry }] };
  const original = vi.mocked(useClientModule).getMockImplementation()!;
  const error = Error('Module failed');
  const fn = () => null;

  let failed = true;
  vi.mocked(useClientModule).mockImplementation((owner, url) => {
    if (owner !== id || url !== entry) return;
    if (failed) return { key, retry: fn, error };
    return { key, retry: fn, component:fn };
  });
  try {
    ui.rerender(declared);
    expect(ui.result.current.unavailable).toMatchObject([{ id, loaded: { error } }]);
    failed = false;
    ui.rerender(declared);
    expect(ui.result.current.visible).toEqual([id]);
    expect(ui.result.current.unavailable).toEqual([]);
  } finally {
    vi.mocked(useClientModule).mockImplementation(original);
  }
});

it('loads authorized non-parallel packages and removes bindings once assets are withheld', () => {
  const legacy = { ...publication('a'), parallel_plugins: [] };
  const ui = renderHook(({ data }) => usePackageComposition(data, 'A', 'owner'), {
    initialProps: { data: legacy },
  });
  expect(ui.result.current.bindings.chat?.Frame).toBe(modules.AgentRuntimeProvider);
  expect(ui.result.current.pages.size).toBe(0);
  expect(ui.result.current.bindings.pageOwners?.size).toBe(0);
  expect(ui.result.current.visible).toEqual([agent, model]);
  ui.rerender({ data: { ...legacy, views: [], settings_sections: [] } });
  expect(ui.result.current.bindings.chat).toBeUndefined();
  expect(ui.result.current.visible).toEqual([]);
});

it('rejects a mismatched view owner even when both packages are active', () => {
  const data = { ...publication('a'), parallel_plugins: [] };
  data.views[0].plugin_id = model;
  const ui = renderHook(() => usePackageComposition(data));
  expect(ui.result.current.bindings.chat).toBeUndefined();
  expect(ui.result.current.visible).toEqual([model]);
});

it('keeps computer-use routes bound to the current page through an independent publication', async () => {
  const { useClientModule } = await import('@/host/useClientModule');
  const previous = vi.mocked(useClientModule).getMockImplementation()!;
  const id = 'agistack.cua';
  const view = 'computer-use';
  const data = (current: string) => {
    const base = publication(current);
    return { ...base, active_plugins: [id], parallel_plugins: [id], settings_sections: [],
      plugin_generations: { [id]: current }, views: [{...base.views[0], plugin_id:id,
        view: { ...base.views[0].view, id: view, renderer: 'client_module' },
        full_view_id:id + ':' + view, module_url: base.views[0].module_url!.replace(agent,id) }] };
  };
  const uuid = crypto.randomUUID();
  const rev = 'a'.repeat(64);
  const entry = '/api/v1/plugins/' + id + '/leases/' + uuid + '/modules/' + rev + '/ui/client.mjs';
  let scope = '';
  const fetch = vi.fn(async (path:string, init:RequestInit) => {
    if (init.method === 'DELETE') return new Response(null, { status:204 });
    if (!path.endsWith('/renew')) scope = JSON.parse(String(init.body)).scope;
    return Response.json({ scope, plugin_id:id,lease_id:uuid,entry,generation:'a',expires_at_ms:Date.now()+86_400_000,
      graph:{plugins:[{plugin_id:id,rev,sandbox:true, external_imports:[],entries:[entry]}]},
      assembly:{active_plugins:[id], views:[{...data('a').views[0], module_url:entry}]} });
  });
  vi.stubGlobal('fetch', fetch);
  vi.mocked(useClientModule).mockImplementation((owner, url, name, _, kind) =>
    owner === id && url === entry && name === view && kind === 'views'
      ? { key: owner, component: () => null, retry: () => {} } : undefined);
  try {
    const ui = renderHook(rev => usePackageComposition(data(rev),null,'owner',id + ':' + view), {initialProps:'a'});
    await waitFor(() => expect(ui.result.current.pages.get(id)?.lease_id).toBe(uuid));
    ui.rerender('b');
    expect(ui.result.current.generations?.[id]).toBe('a');
    expect(ui.result.current.visible).toEqual([id]);
  } finally {
    vi.mocked(useClientModule).mockImplementation(previous);
  }
});

it('lets the view host load a legacy view without preloading private adapter exports', async () => {
  const { useClientModule } = await import('@/host/useClientModule');
  vi.mocked(useClientModule).mockClear();
  const id = 'agistack.memory-graph';
  const data = { ...publication('a'), active_plugins: [id], parallel_plugins: [], settings_sections: [] };
  data.views = [{ ...data.views[0], plugin_id: id, full_view_id: id + ':memory',
    module_url: '/api/v1/plugins/' + id + '/assets/ui/client.mjs' }];
  const ui = renderHook(() => usePackageComposition(data));
  expect(ui.result.current.visible).toEqual([id]);
  expect(ui.result.current.unavailable).toEqual([]);
  expect(vi.mocked(useClientModule).mock.calls.filter(([owner, url]) => owner === id && url)).toHaveLength(0);
});

it('waits for the workspace draft port before booting Agent on an empty profile', async () => {
  const { useClientModule } = await import('@/host/useClientModule');
  const id = 'agistack.dev-workspace';
  const data = { ...publication('a'), active_plugins: [agent, id], parallel_plugins: [], settings_sections: [] };
  data.views.push({ ...data.views[0], plugin_id: id, full_view_id: id + ':terminal',
    module_url: '/api/v1/plugins/' + id + '/assets/ui/client.mjs' });
  const base = () => null;
  let ready = false;
  const original = vi.mocked(useClientModule).getMockImplementation()!;
  vi.mocked(useClientModule).mockImplementation((owner, url) => {
    if (!url) return;
    if (owner === id && !ready) return;
    return owner === id ? {key:owner,retry:base,component:base} : { key:owner, retry:base,component:modules.AgentRuntimeProvider };
  });
  try {
    const ui = renderHook(() => usePackageComposition(data));
    expect(ui.result.current.visible).not.toContain(agent);
    expect(ui.result.current.unavailable.find(row => row.id === agent)?.loaded).toBeUndefined();
    ready = true;
    ui.rerender();
    expect(ui.result.current.visible).toEqual([agent, id]);
    expect(ui.result.current.bindings.workspace).toMatchObject({Frame:base});
    expect(useClientModule).toHaveBeenCalledWith(id,expect.any(String),'terminal',undefined,'views',
      undefined,undefined,undefined,'WorkspaceSurface');
    data.active_plugins = [agent];
    ui.rerender();
    expect(ui.result.current.visible).toEqual([agent]);
    expect(ui.result.current.bindings.workspace).toBeUndefined();
  } finally {
    vi.mocked(useClientModule).mockImplementation(original);
  }
});

it('keeps model ports inside the selector frame and rejects unknown revisions', async () => {
  const { useClientModule } = await import('@/host/useClientModule');
  const { selectorPorts } = await import('@/host/frame/guestSelector');
  const data = { ...publication('a'), parallel_plugins: [] };
  const bindings = { LlmProvider: () => null, ActiveModelSelector: () => null };
  vi.mocked(useClientModule).mockClear();
  const ui = renderHook(() => usePackageComposition(data));
  expect(ui.result.current.bindings.modelSelector).toBe(modules.ActiveModelSelector);
  expect(ui.result.current.bindings).not.toHaveProperty('providers');
  const call = vi.mocked(useClientModule).mock.calls.find(([id,url])=>id===model && url)!;
  expect(call[2]).toBe('ActiveModelSelector');
  expect(call.slice(-2)).toEqual(['composer.model-selector','LlmProvider']);
  expect(selectorPorts({sdkVersion:1,ports:{version:1,bindings}}, {}, '0.3.0')).toBe(bindings);
  const invalid = {sdkVersion:1,ports:{version:2,bindings}} as unknown as Parameters<typeof selectorPorts>[0];
  expect(selectorPorts(invalid, modules, '0.2.4')).toBeUndefined();
  expect(selectorPorts(undefined, modules, '0.3.0')).toBeUndefined();
  expect(selectorPorts(undefined, modules, '0.2.4')).toBe(modules);
});

it.each([false, true])('keeps a Settings entry only if the leased resource slot declared it (declared %s)', async (hasSettings) => {
  const { useClientModule } = await import('@/host/useClientModule');
  const original = vi.mocked(useClientModule).getMockImplementation()!;
  const id = 'agistack.skills-rules';
  const data = (rev: string): UiAssemblyDto => {
    const sample = publication(rev).settings_sections[0];
    const url = sample.settings_module_url!.replace(model, id);
    return {
      active_plugins: [id], parallel_plugins: [id], plugin_generations: { [id]: rev }, commands: [], views: [],
      slots: [{
        plugin_id: id, slot: 'workspace.resources', id: 'skills', title: 'Skills', description: '', order: 0,
        badge: null, renderer: 'client_module', action_view: null, action_event: null, scope: 'root',
        entry: 'ui/client.mjs', export_name: 'SkillsPanel', match_key: null, module_url: url, asset_url: null,
      }],
      settings_sections: rev === 'b' || (rev === 'a' && hasSettings) ? [{
        ...sample, plugin_id: id, settings_module_url: url, settings_view: { ...sample.settings_view!, id: 'skills' },
      }] : [],
    };
  };
  const uuid = crypto.randomUUID();
  const rev = 'a'.repeat(64);
  const entry = '/api/v1/plugins/' + id + '/leases/' + uuid + '/modules/' + rev + '/ui/client.mjs';
  let scope = '';
  vi.stubGlobal('fetch', async (path: string, init: RequestInit) => {
    if (init.method === 'DELETE') return new Response(null, { status: 204 });
    if (!path.endsWith('/renew')) scope = JSON.parse(String(init.body)).scope;
    return Response.json({
      scope, plugin_id: id, lease_id: uuid, entry, generation: 'leased', expires_at_ms: Date.now() + 86_400_000,
      graph: { plugins: [{ plugin_id: id, rev, sandbox:true, external_imports: [], entries: [entry] }] },
      assembly: { ...data('a'), settings_sections: [], slots: [{...data('a').slots[0],module_url:entry}] },
    });
  });
  const fn = () => null;
  vi.mocked(useClientModule).mockImplementation((owner, url) => owner === id && url === entry
    ? { key: id, retry: fn, component:fn } : undefined);
  try {
    const ui = renderHook((rev: string) => usePackageComposition(data(rev)), { initialProps: 'a' });
    await waitFor(() => expect(ui.result.current.pages.get(id)?.lease_id).toBe(uuid));
    expect(ui.result.current.bindings).not.toHaveProperty('providers');
    expect(ui.result.current.sections).toHaveLength(hasSettings ? 1 : 0);
    expect(useClientModule).toHaveBeenCalledWith(id,entry,'SkillsPanel',undefined,undefined,'leased',
      expect.objectContaining({lease_id:uuid}),'workspace.resources','SkillsProvider');
    ui.rerender('b');
    expect(ui.result.current.pages.get(id)?.lease_id).toBe(uuid);
    expect(ui.result.current.bindings).not.toHaveProperty('providers');
    expect(ui.result.current.sections).toHaveLength(hasSettings ? 1 : 0);
    ui.rerender('c');
    expect(ui.result.current.sections).toHaveLength(0);
  } finally {
    vi.mocked(useClientModule).mockImplementation(original);
  }
});

it('keeps a private Team document across navigation and releases it on disable', async () => {
  const { useClientModule } = await import('@/host/useClientModule');
  const previous = vi.mocked(useClientModule).getMockImplementation()!;
  const id = 'agistack.subagent-team';
  const base = publication('a');
  const assembly = { ...base, active_plugins: [id], parallel_plugins: [id], settings_sections: [],
    plugin_generations: { [id]: 'a' }, views: [{ ...base.views[0], plugin_id:id,
      full_view_id:id + ':team', module_url:base.views[0].module_url!.replace(agent,id) }] };
  const uuid = crypto.randomUUID();
  const rev = 'a'.repeat(64);
  const entry = '/api/v1/plugins/' + id + '/leases/' + uuid + '/modules/' + rev + '/ui/client.mjs';
  const fetch = vi.fn(async (_path:string, init:RequestInit) => {
    if (init.method === 'DELETE') return new Response(null, { status:204 });
    const { scope, session_id } = JSON.parse(String(init.body));
    expect(session_id).toBeUndefined();
    return Response.json({ scope, plugin_id:id,lease_id:uuid,entry,generation:'a',expires_at_ms:Date.now()+86_400_000,
      graph:{plugins:[{plugin_id:id,rev,sandbox:true,external_imports:[],entries:[entry]}]},assembly:{active_plugins:[id]} });
  });
  vi.stubGlobal('fetch', fetch);
  const Frame = () => null;
  vi.mocked(useClientModule).mockClear().mockImplementation((owner,url) => owner === id && url === entry
    ? { key:owner, component:Frame, retry:() => {} } : undefined);
  try {
    const ui = renderHook(({data,sid,view}) => usePackageComposition(data,sid,'team-owner',view),
      { initialProps:{ data:assembly, sid:'A', view:'host:plugins' } });
    await waitFor(() => expect(ui.result.current.retained[0]?.Component).toBe(Frame));
    expect(ui.result.current.bindings).not.toHaveProperty('providers');
    ui.rerender({ data:assembly, sid:'B', view:id + ':team' });
    expect(ui.result.current.retained[0]).toMatchObject({ id, key:uuid, Component:Frame });
    expect(fetch).toHaveBeenCalledTimes(1);
    const loads = vi.mocked(useClientModule).mock.calls.filter(([owner,url]) => owner === id && url);
    expect(loads.length).toBeGreaterThan(0);
    for (const args of loads) {
      expect(args.at(-1)).toBe('TeamProvider');
    }
    ui.rerender({ data:{ ...assembly, active_plugins:[] }, sid:'B', view:'host:plugins' });
    expect(ui.result.current.retained).toHaveLength(0);
    expect(fetch).toHaveBeenLastCalledWith(expect.stringContaining(uuid),expect.objectContaining({ method:'DELETE' }));
  } finally {
    vi.mocked(useClientModule).mockImplementation(previous);
  }
});

it('does not take a new workflow export from a publication when the retained lease lacks its slot', async () => {
  const { useClientModule } = await import('@/host/useClientModule');
  const id = 'agistack.workflows';
  const data: UiAssemblyDto = {
    active_plugins:[id], parallel_plugins:[id], plugin_generations:{[id]:'b'}, commands:[], views:[], settings_sections:[],
    slots:[{
      plugin_id:id, slot:'orchestration.workflows', id:'workflows', title:'Workflows', description:'', order:0,
      badge:null, renderer:'client_module', action_view:null, action_event:null, scope:'root',
      entry:'ui/client.mjs', export_name:'WorkflowPanel', match_key:null, asset_url:null,
      module_url:publication('b').views[0].module_url!.replace(agent,id),
    }],
  };
  const uuid = crypto.randomUUID();
  const rev = 'a'.repeat(64);
  const entry = '/api/v1/plugins/' + id + '/leases/' + uuid + '/modules/' + rev + '/ui/client.mjs';
  vi.stubGlobal('fetch', async (_path:string, init:RequestInit) => {
    if (init.method === 'DELETE') return new Response(null,{status:204});
    const {scope} = JSON.parse(String(init.body));
    return Response.json({scope, plugin_id:id, lease_id:uuid, entry, generation:'a', expires_at_ms:Date.now()+86_400_000,
      graph:{plugins:[{plugin_id:id,rev,sandbox:true,external_imports:[],entries:[entry]}]}, assembly:{...data,slots:[]}});
  });
  vi.mocked(useClientModule).mockClear();
  const ui = renderHook(() => usePackageComposition(data,null,'workflow-test'));
  await waitFor(() => expect(ui.result.current.unavailable[0]?.lease?.lease_id).toBe(uuid));
  expect(vi.mocked(useClientModule).mock.calls.filter(([owner,url]) => owner === id && url)).toHaveLength(0);
  expect(ui.result.current.unavailable[0]?.denied).toBe(true);
});
