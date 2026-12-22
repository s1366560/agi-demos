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
  useClientModule:vi.fn((_id:string,url?:string) => url ? {exports:modules} : undefined),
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
      graph:{plugins:[{plugin_id:id,rev,external_imports:[],entries:[entry]}]},assembly:{active_plugins:[id]}};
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
  expect(ui.result.current.bindings.agent).toBeUndefined();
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
  const bindings = key === 'skills'
    ? { SkillsProvider: fn, SkillsPanel: fn, useListSkills: fn }
    : { WorkflowPanel: fn, WorkflowProvider: fn, useWorkflowCount: fn };
  let failed = true;
  vi.mocked(useClientModule).mockImplementation((owner, url) => {
    if (owner !== id || url !== entry) return;
    if (failed) return { key, retry: fn, error };
    return { key, retry: fn, exports: { agistackUi: { sdkVersion: 1, ports: { version: 1, bindings } } } };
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
  expect(ui.result.current.bindings.agent?.AgentPortsProvider).toBe(modules.AgentPortsProvider);
  expect(ui.result.current.pages.size).toBe(0);
  expect(ui.result.current.bindings.pageOwners?.size).toBe(0);
  expect(ui.result.current.visible).toEqual([agent, model]);
  ui.rerender({ data: { ...legacy, views: [], settings_sections: [] } });
  expect(ui.result.current.bindings.agent).toBeUndefined();
  expect(ui.result.current.visible).toEqual([]);
});

it('rejects a mismatched view owner even when both packages are active', () => {
  const data = { ...publication('a'), parallel_plugins: [] };
  data.views[0].plugin_id = model;
  const ui = renderHook(() => usePackageComposition(data));
  expect(ui.result.current.bindings.agent).toBeUndefined();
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
      graph:{plugins:[{plugin_id:id,rev,external_imports:[],entries:[entry]}]},assembly:{active_plugins:[id]} });
  });
  vi.stubGlobal('fetch', fetch);
  vi.mocked(useClientModule).mockImplementation((owner, url, name, _, kind) =>
    owner === id && url === entry && name === view && kind === 'views'
      ? { key: owner, component: () => null, retry: () => {} } : undefined);
  try {
    const ui = renderHook(rev => usePackageComposition(data(rev),null,'owner'), {initialProps:'a'});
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
  const workspace = {
    WorkspacePortsProvider: base, MountedWorkspaceProvider: base, workspaceScope: modules.activeSession,
    useAgentWorkspace: base, useWorkspaceRuntime: base, useWorkspaceRescan: base, createFileClient: base,
    WorkspaceTreeSidebar: base,
  };
  let ready = false;
  const original = vi.mocked(useClientModule).getMockImplementation()!;
  vi.mocked(useClientModule).mockImplementation((owner, url) => {
    if (!url) return;
    if (owner === id && !ready) return;
    return { key: owner, retry: base, exports: owner === id ? workspace : modules };
  });
  try {
    const ui = renderHook(() => usePackageComposition(data));
    expect(ui.result.current.visible).not.toContain(agent);
    expect(ui.result.current.unavailable.find(row => row.id === agent)?.loaded).toBeUndefined();
    ready = true;
    ui.rerender();
    expect(ui.result.current.visible).toEqual([agent, id]);
    expect(ui.result.current.bindings.workspace).toBe(workspace);
    data.active_plugins = [agent];
    ui.rerender();
    expect(ui.result.current.visible).toEqual([agent]);
    expect(ui.result.current.bindings.workspace).toBeUndefined();
  } finally {
    vi.mocked(useClientModule).mockImplementation(original);
  }
});

it('binds public ports without private module exports and rejects unknown revisions', async () => {
  const { useClientModule } = await import('@/host/useClientModule');
  const original = vi.mocked(useClientModule).getMockImplementation()!;
  const data = { ...publication('a'), parallel_plugins: [] };
  const bindings = { LlmProvider: () => null, ActiveModelSelector: () => null };
  let input: object = { agistackUi: { sdkVersion: 1, ports: { version: 1, bindings } } };
  let version = '0.3.0';
  vi.mocked(useClientModule).mockImplementation((owner, url) => url ? {
    key: owner, retry: () => {}, exports: owner === model ? input : modules, version,
  } : undefined);
  try {
    const ui = renderHook(() => usePackageComposition(data));
    expect(ui.result.current.bindings.llm).toBe(bindings);
    input = { ...modules, agistackUi: { sdkVersion: 1, ports: { version: 2, bindings } } };
    ui.rerender();
    expect(ui.result.current.bindings.llm).toBeUndefined();
    input = modules;
    ui.rerender();
    expect(ui.result.current.bindings.llm).toBeUndefined();
    version = '0.2.4';
    ui.rerender();
    expect(ui.result.current.bindings.llm).toBe(modules);
  } finally {
    vi.mocked(useClientModule).mockImplementation(original);
  }
});

it.each([false, true])('keeps a Settings entry only if the leased resource slot exports it (exported %s)', async (hasSettings) => {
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
      settings_sections: rev === 'b' ? [{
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
      graph: { plugins: [{ plugin_id: id, rev, external_imports: [], entries: [entry] }] }, assembly: data('a'),
    });
  });
  const fn = () => null;
  const bindings = { SkillsProvider: fn, SkillsPanel: fn, useListSkills: fn };
  const agistackUi = { sdkVersion: 1, ports: { version: 1, bindings }, settings: hasSettings ? { skills: fn } : undefined };
  vi.mocked(useClientModule).mockImplementation((owner, url) => owner === id && url === entry
    ? { key: id, retry: fn, exports: { agistackUi } } : undefined);
  try {
    const ui = renderHook((rev: string) => usePackageComposition(data(rev)), { initialProps: 'a' });
    await waitFor(() => expect(ui.result.current.bindings.skills).toBe(bindings));
    expect(ui.result.current.sections).toHaveLength(0);
    ui.rerender('b');
    expect(ui.result.current.pages.get(id)?.lease_id).toBe(uuid);
    expect(ui.result.current.bindings.skills).toBe(bindings);
    expect(ui.result.current.sections).toHaveLength(hasSettings ? 1 : 0);
    ui.rerender('a');
    expect(ui.result.current.sections).toHaveLength(0);
  } finally {
    vi.mocked(useClientModule).mockImplementation(original);
  }
});
