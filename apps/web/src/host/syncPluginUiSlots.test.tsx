import { useEffect } from 'react';
import type { PluginSlotProps } from '@agistack/plugin-ui-sdk';
import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { clientPluginRegistry, createPluginUiSdk } from '@/host/PluginUiSdk';
import { clearPluginUiSlots, syncPluginUiSlots } from '@/host/syncPluginUiSlots';
import { releaseLayout } from '@/host/rightbar/panelLeases';
import { bindLayout } from '@/host/rightbar/layoutBinding';
import { setHostAuthToken } from '@/services/httpBase';
import { SlotHost, SlotRegistry, SlotRegistryProvider } from '@/slots/SlotRegistry';

import type { UiAssemblySlotDto } from '@/generated/UiAssemblySlotDto';
import type { UiLeaseDto } from '@/generated/UiLeaseDto';
import { PackageBindings } from '@/plugins/packages/composition';

function header(pluginId: string, target = pluginId) {
  const slot: UiAssemblySlotDto = {
    plugin_id: pluginId, id: 'open', slot: 'header.actions', title: pluginId, order: 1,
    description: '', badge: null, renderer: 'client_module',
    action_view: target + ':workspace', action_event: null,
    scope: 'root', entry: null, export_name: null, match_key: null, module_url: null, asset_url: null,
  };
  return { ...slot, action_tab: slot.action_view };
}

describe('Header action isolation', () => {
  it('binds only the owner SDK, rejects foreign targets, and removes unloaded actions', () => {
    const registry = new SlotRegistry();
    const navigate = vi.fn();
    const sdkFor = vi.fn((pluginId: string) =>
      createPluginUiSdk(pluginId, { navigate, notify: vi.fn(), getPrincipal: () => null }),
    );
    const dispose = clientPluginRegistry.registerHeaderAction('demo.bot:workspace', ({ sdk, open }) =>
      <button onClick={open}>{sdk.pluginId} action</button>,
    );
    try {
      syncPluginUiSlots(registry, [
        header('demo.bot'), header('demo.other'), header('demo.foreign', 'demo.bot'),
      ], navigate, sdkFor);
      render(
        <SlotRegistryProvider registry={registry}>
          <SlotHost name="header.actions" props={{}} />
        </SlotRegistryProvider>,
      );
      expect(screen.getAllByRole('button')).toHaveLength(2);
      expect(sdkFor).toHaveBeenCalledWith('demo.bot');
      expect(sdkFor).not.toHaveBeenCalledWith('demo.foreign');
      fireEvent.click(screen.getByRole('button', { name: 'demo.bot action' }));
      expect(navigate).toHaveBeenCalledWith('demo.bot:workspace');
      act(() => syncPluginUiSlots(registry, [header('demo.other')], navigate, sdkFor));
      expect(screen.queryByText('demo.bot action')).toBeNull();
      expect(screen.getByRole('button', { name: 'demo.other' })).toBeVisible();
    } finally {
      dispose();
      act(() => clearPluginUiSlots(registry));
    }
  });

  it('keeps same-name contributions in different windows independent', () => {
    const a = new SlotRegistry();
    const b = new SlotRegistry();
    syncPluginUiSlots(a, [header('demo.bot')]);
    syncPluginUiSlots(b, [header('demo.bot')]);
    clearPluginUiSlots(b);
    expect(a.getBucket('header.actions')?.entries).toHaveLength(1);
    expect(b.getBucket('header.actions')?.entries).toHaveLength(0);
    clearPluginUiSlots(a);
  });
});

const rev = 'a'.repeat(64);
const owner = 'ext.chat';
const url = '/api/v1/plugins/' + owner + '/modules/' + rev + '/ui/';
const css = url + 'assets/style.a1b2c3d4.css';
const item = {
  ...header(owner), slot: 'conversation.chat.node', scope: 'session' as const,
  match_key: 'answer', entry: 'ui/node.mjs', export_name: 'ChatNode', action_view: null,
  module_url: '/api/v1/plugins/' + owner + '/assets/ui/node.mjs?rev=' + rev,
};
function graph() {
  return Promise.resolve(Response.json({ plugins: [{
    plugin_id: owner, rev, sandbox:true, external_imports: [], config: { prefix: 'hello' },
    entries: [url + 'node.mjs'],
  }] }));
}
const create = (id: string) => createPluginUiSdk(id, { navigate: vi.fn(), notify: vi.fn(), getPrincipal: () => null });
const styles = () => document.head.querySelectorAll('link[data-plugin="ext.chat"]');

describe('client_module slots', () => {
  afterEach(() => { cleanup(); vi.unstubAllGlobals(); });

  it.each(['workspace.rightbar','workspace.bottom'])('does not assign a layout controller just by slot name (%s)', slot => {
    const layout = {...item, slot, scope:'root' as const, match_key:null};
    const registry = new SlotRegistry();
    registry.defineSlot(slot,'single');
    const makeSdk = vi.fn(create);
    syncPluginUiSlots(registry,[layout],undefined,makeSdk,vi.fn());
    render(<SlotRegistryProvider registry={registry}>
      <SlotHost name={slot} props={{mount:vi.fn(), present:vi.fn()}} />
    </SlotRegistryProvider>);
    expect(makeSdk).not.toHaveBeenCalled();
  });

  it.each(['orchestration.workflows', 'workspace.resources'])('uses the provider page lease for %s', async slot => {
    const registry = new SlotRegistry();
    registry.defineSlot(slot, 'list');
    const resource = { ...item, slot, scope: 'root' as const, match_key: null };
    const leaseId = 'bfbaae63-6600-45a1-bbed-676728e9637b';
    const entry = url.replace('/modules/', '/leases/' + leaseId + '/modules/') + 'node.mjs';
    const page = {
      plugin_id: owner, lease_id: leaseId, generation: 'original', entry,
      assembly: { slots: [{ ...resource, module_url: entry }] },
      graph: { plugins: [{ plugin_id: owner, rev, sandbox:true, entries: [entry], external_imports: [] }] },
    } as unknown as UiLeaseDto;
    const load = vi.fn(async (path: string) => ({ ChatNode: () => <span>{path}</span> }));
    const fetch = vi.fn(graph);
    vi.stubGlobal('fetch', fetch);
    syncPluginUiSlots(registry, [resource], undefined, create, load, undefined, [owner]);
    const view = (lease?: UiLeaseDto, pageOwner = true) => <PackageBindings value={{
      pages: lease ? new Map([[owner, lease]]) : new Map(),
      pageOwners: new Set(pageOwner ? [owner] : []),
    }}>
      <SlotRegistryProvider registry={registry}><SlotHost name={slot} props={{}} /></SlotRegistryProvider>
    </PackageBindings>;
    const mount = render(view());
    expect(fetch).not.toHaveBeenCalled();
    expect(load).not.toHaveBeenCalled();
    mount.rerender(view(page));
    expect(await screen.findByText(entry)).toBeVisible();
    mount.rerender(view({ ...page, assembly: { ...page.assembly, slots: [] } }));
    expect(screen.queryByText(entry)).toBeNull();
    mount.rerender(view());
    expect(load).toHaveBeenCalledTimes(1);
    expect(fetch).not.toHaveBeenCalled();
    // Parallel-capable plugins without a page provider still use the ordinary graph.
    mount.rerender(view(undefined, false));
    expect(await screen.findByText(url + 'node.mjs')).toBeVisible();
    expect(fetch).toHaveBeenCalledOnce();
    act(() => clearPluginUiSlots(registry));
  });

  it.each([403,404])('renders a manual layout recovery action only when the previous lease is missing (%i)', async status => {
    setHostAuthToken('first-login');
    const lease = 'bfbaae63-6600-45a1-bbed-676728e9637b';
    const entry = url.replace('/modules/', '/leases/'+lease+'/modules/') + 'node.mjs';
    const layout = {...item, slot:'workspace.rightbar', scope:'root' as const, match_key:null};
    const registry = new SlotRegistry();
    registry.defineSlot(layout.slot,'single');
    const fetch = vi.fn(async (_url:string, init:RequestInit) => {
      if (init.method === 'DELETE') return new Response('',{status:404});
      const body = JSON.parse(String(init.body));
      if (body.expected_lease_id) return new Response('',{status});
      return Response.json({lease_id:lease,plugin_id:owner,generation:'original',scope:body.scope,entry,
        assembly:{active_plugins:[owner],slots:[{...layout,module_url:entry}]},
        graph:{plugins:[{plugin_id:owner,rev,entries:[entry],sandbox:true, external_imports:[]}]}});
    });
    vi.stubGlobal('fetch',fetch);
    vi.stubGlobal('crypto',{subtle:{digest: async () => new Uint8Array(32).buffer}});
    const load = vi.fn(async () => ({ChatNode: () => <span>Original layout</span>}));
    const switchLayout = vi.fn(() => releaseLayout(owner+':'+layout.id));
    syncPluginUiSlots(registry,[layout],undefined,create,load,undefined,[owner]);
    const tree = <SlotRegistryProvider registry={registry}>
      <SlotHost name={layout.slot} props={bindLayout(layout,{usePublishedLayout:switchLayout})} />
    </SlotRegistryProvider>;
    try {
      const mounted = render(tree);
      expect(await screen.findByText('Original layout')).toBeVisible();
      mounted.unmount();
      setHostAuthToken('fresh-login');
      render(tree);
      await screen.findByRole('status');
      expect(fetch).toHaveBeenCalledTimes(2);
      expect(load).toHaveBeenCalledOnce();
      expect(switchLayout).not.toHaveBeenCalled();
      if (status === 403) {
        expect(screen.queryByTestId('recover-panel-layout')).toBeNull();
      } else {
        await act(async () => { fireEvent.click(screen.getByTestId('recover-panel-layout')); });
        expect(switchLayout).toHaveBeenCalledOnce();
        expect(fetch.mock.calls[2][1].method).toBe('DELETE');
      }
    } finally {
      cleanup();
      clearPluginUiSlots(registry);
      setHostAuthToken(null);
      sessionStorage.clear();
    }
  });

  it('binds a named component to matching session nodes without applying plugin styles in the shell', async () => {
    const registry = new SlotRegistry();
    registry.defineSlot(item.slot, 'keyed');
    const fetch = vi.fn(graph);
    vi.stubGlobal('fetch', fetch);
    const dispose = vi.fn();
    const load = vi.fn(async () => ({
      __agistack_styles: [new URL(css, location.origin).href],
      ChatNode: ({ sdk, props, sessionId, config }: PluginSlotProps<{ text: string }>) => {
        useEffect(() => dispose, []);
        return <p>{[sdk.pluginId, (config as { prefix: string }).prefix, props.text, sessionId].join(' ')}</p>;
      },
    }));
    syncPluginUiSlots(registry, [item], undefined, create, load);
    const tree = (sessionId?: string, second = false) =>
      <SlotRegistryProvider registry={registry}>
        <SlotHost name={item.slot} matchKey="question" props={{ sessionId, text: 'no' }} />
        <SlotHost name={item.slot} matchKey="answer" props={{ sessionId, text: 'one' }} />
        {second && <SlotHost name={item.slot} matchKey="answer" props={{ sessionId, text: 'two' }} />}
      </SlotRegistryProvider>;
    const view = render(tree());
    expect(fetch).not.toHaveBeenCalled();
    view.rerender(tree('s1', true));
    expect(await screen.findByText('ext.chat hello one s1')).toBeVisible();
    expect(await screen.findByText('ext.chat hello two s1')).toBeVisible();
    expect(load).toHaveBeenCalledWith(url + 'node.mjs');
    expect(fetch).toHaveBeenCalledTimes(1);
    expect(styles()).toHaveLength(0);
    view.rerender(tree('s1'));
    expect(styles()).toHaveLength(0);
    act(() => syncPluginUiSlots(registry, []));
    expect(styles()).toHaveLength(0);
    expect(screen.queryByText(/ext.chat hello/)).toBeNull();
    expect(dispose).toHaveBeenCalledTimes(2);
  });

  it('reacquires the boot graph after a transient module failure without retiring adjacent slots', async () => {
    const registry = new SlotRegistry();
    const fetch = vi.fn(graph);
    vi.stubGlobal('fetch', fetch);
    const load = vi.fn()
      .mockRejectedValueOnce(new TypeError('Network failure'))
      .mockResolvedValueOnce({ ChatNode: () => <span>restored slot</span> });
    syncPluginUiSlots(registry, [item], undefined, create, load);
    render(<SlotRegistryProvider registry={registry}>
      <SlotHost name={item.slot} props={{ sessionId: 's1' }} />
    </SlotRegistryProvider>);
    fireEvent.click(await screen.findByRole('button'));
    expect(await screen.findByText('restored slot')).toBeVisible();
    expect(fetch).toHaveBeenCalledTimes(2);
    act(() => clearPluginUiSlots(registry));
  });

  it('drops a late import after the plugin has been disabled and refuses a foreign URL', async () => {
    vi.stubGlobal('fetch', vi.fn(graph));
    const registry = new SlotRegistry();
    let accept!: (result: object) => void;
    const load = vi.fn(() => new Promise<object>(resolve => { accept = resolve; }));
    const node = vi.fn(() => null);
    const sync = (slot: typeof item) => syncPluginUiSlots(registry, [slot], undefined, create, load);
    sync({ ...item, module_url: item.module_url.replace(owner, 'foreign') });
    expect(registry.getBucket(item.slot)).toBeUndefined();
    sync(item);
    render(<SlotRegistryProvider registry={registry}>
      <SlotHost name={item.slot} props={{ sessionId: 's1' }} />
    </SlotRegistryProvider>);
    await waitFor(() => expect(load).toHaveBeenCalled());
    act(() => clearPluginUiSlots(registry));
    await act(async () => accept({ ChatNode: node, __agistack_styles: [css] }));
    expect(node).not.toHaveBeenCalled();
    expect(styles()).toHaveLength(0);
  });
});

it('keeps child outlets local to one mounted component and closes stale registrations', async () => {
  const registry = new SlotRegistry();
  const clean = vi.fn();
  let late!: PluginSlotProps['inject'];
  vi.stubGlobal('fetch', vi.fn(graph));
  try {
    function ChatNode({ inject, outlet }: PluginSlotProps) {
      late = inject;
      useEffect(() => inject(children => {
        children.defineSlot('header.actions', 'single');
        children.register('header.actions', { id: 'inner', render: () => 'child contribution' });
        return clean;
      }), [inject]);
      return outlet('header.actions', {});
    }
    syncPluginUiSlots(registry, [item], undefined, create, async () => ({ ChatNode }));
    const view = render(<SlotRegistryProvider registry={registry}>
      <SlotHost name={item.slot} props={{ sessionId: 's1' }} />
    </SlotRegistryProvider>);
    const child = await screen.findByText('child contribution');
    expect(child).toHaveAttribute('data-plugin', owner);
    expect(registry.getBucket('header.actions')).toBeUndefined();
    const name = child.getAttribute('data-slot')!;
    view.unmount();
    expect(clean).toHaveBeenCalledOnce();
    expect(registry.getBucket(name)).toBeUndefined();
    expect(() => late(() => {})).toThrow();
  } finally {
    clearPluginUiSlots(registry);
    vi.unstubAllGlobals();
  }
});

it('opens the Bot view from its signed header while the page lease is pending', async () => {
  const { BotHeaderAction } = await import('@agistack/bot-ui/header');
  const registry = new SlotRegistry();
  const id = 'agistack.bot';
  const target = id + ':workspace';
  const navigate = vi.fn();
  const sdk = createPluginUiSdk(id, { navigate, getPrincipal: () => null, notify: vi.fn() });
  const entry = 'ui/client.mjs';
  const module_url = '/api/v1/plugins/' + id + '/assets/' + entry + '?rev=' + rev;
  const load = vi.fn(async () => ({ BotHeaderAction }));
  vi.stubGlobal('fetch', vi.fn(async (input: string) => input.endsWith('/status')
    ? Response.json({ unread: 1, pending_approvals: 0 })
    : Response.json({ plugins: [{
      plugin_id: id, rev, config: {}, sandbox:true, external_imports: [],
      entries: ['/api/v1/plugins/' + id + '/modules/' + rev + '/' + entry],
    }] })));
  try {
    syncPluginUiSlots(registry, [{ ...header(id), entry, module_url, export_name: 'BotHeaderAction' }],
      navigate, () => sdk, load);
    const view = (lease?: UiLeaseDto) => <PackageBindings value={{
      pages: lease ? new Map([[id, lease]]) : new Map(), pageOwners: new Set([id]),
    }}>
      <SlotRegistryProvider registry={registry}><SlotHost name="header.actions" props={{}} /></SlotRegistryProvider>
    </PackageBindings>;
    const mount = render(view());
    fireEvent.click(await screen.findByTestId('open-bot-workspace'));
    expect(navigate).toHaveBeenCalledExactlyOnceWith(target);
    // A lease that omits the launcher must retire the published action.
    mount.rerender(view({ plugin_id: id, assembly: { slots: [] } } as unknown as UiLeaseDto));
    expect(screen.queryByTestId('open-bot-workspace')).toBeNull();
    mount.rerender(view());
    expect(await screen.findByTestId('open-bot-workspace')).toBeVisible();
    act(() => clearPluginUiSlots(registry));
    expect(screen.queryByTestId('open-bot-workspace')).toBeNull();
  } finally {
    clearPluginUiSlots(registry);
    vi.unstubAllGlobals();
    cleanup();
  }
});

it('keeps an unowned root header launcher visible when another view lease omits that slot', async () => {
  const registry = new SlotRegistry();
  const id = 'vendor.overlay';
  const target = id + ':workspace';
  const navigate = vi.fn();
  const sdk = createPluginUiSdk(id, { navigate, getPrincipal: () => null, notify: vi.fn() });
  const entry = 'ui/launcher.mjs';
  const module_url = '/api/v1/plugins/' + id + '/assets/' + entry + '?rev=' + rev;
  const Launcher = ({ open }: { open?: () => void }) => (
    <button type="button" data-testid="vendor-launcher" onClick={open}>Open</button>
  );
  const load = vi.fn(async () => ({ Launcher }));
  vi.stubGlobal('fetch', vi.fn(async () => Response.json({
    plugins: [{
      plugin_id: id, rev, config: {}, sandbox: true, external_imports: [],
      entries: ['/api/v1/plugins/' + id + '/modules/' + rev + '/' + entry],
    }],
  })));
  try {
    syncPluginUiSlots(registry, [{
      ...header(id), action_view: target, entry, module_url, export_name: 'Launcher',
    }], navigate, () => sdk, load);
    const otherLease = { plugin_id: id, lease_id: 'lease-other', assembly: { slots: [] } } as unknown as UiLeaseDto;
    const view = (viewLease?: UiLeaseDto) => (
      <PackageBindings value={{
        pages: new Map([[id, otherLease]]),
        viewPages: viewLease ? new Map([[target, viewLease]]) : new Map(),
        pageOwners: new Set(),
      }}>
        <SlotRegistryProvider registry={registry}><SlotHost name="header.actions" props={{}} /></SlotRegistryProvider>
      </PackageBindings>
    );
    const mount = render(view());
    fireEvent.click(await screen.findByTestId('vendor-launcher'));
    expect(navigate).toHaveBeenCalledExactlyOnceWith(target);
    // Even if the opened view lease uses a separate entry file and omits the launcher slot,
    // the unowned root launcher stays available to reopen the view.
    mount.rerender(view({ plugin_id: id, lease_id: 'lease-view', assembly: { slots: [] } } as unknown as UiLeaseDto));
    expect(await screen.findByTestId('vendor-launcher')).toBeVisible();
    act(() => clearPluginUiSlots(registry));
    expect(screen.queryByTestId('vendor-launcher')).toBeNull();
  } finally {
    clearPluginUiSlots(registry);
    vi.unstubAllGlobals();
    cleanup();
  }
});

it('binds a multi-view header action SDK and indicator channel to its target view lease instead of the first visited view', async () => {
  const { renderHook } = await import('@testing-library/react');
  const { useHostPluginSdk } = await import('@/host/useHostPluginSdk');
  const { pageServices } = await import('@/host/frame/hostPage');
  const registry = new SlotRegistry();
  const id = 'vendor.multi';
  const firstView = id + ':first';
  const secondView = id + ':second';
  const thirdView = id + ':third';
  const firstLeaseId = crypto.randomUUID();
  const secondLeaseId = crypto.randomUUID();
  const firstRev = 'a'.repeat(64);
  const secondRev = 'b'.repeat(64);
  const entry = 'ui/launcher.mjs';
  const firstEntry = `/api/v1/plugins/${id}/leases/${firstLeaseId}/modules/${firstRev}/ui/first.mjs`;
  const secondEntry = `/api/v1/plugins/${id}/leases/${secondLeaseId}/modules/${secondRev}/${entry}`;
  const publishedUrl = `/api/v1/plugins/${id}/assets/${entry}?rev=${secondRev}`;
  const secondSlot: UiAssemblySlotDto = {
    ...header(id), id: 'open-second', action_view: secondView, entry, module_url: publishedUrl, export_name: 'Action',
  };
  const thirdSlot: UiAssemblySlotDto = {
    ...header(id), id: 'open-third', action_view: thirdView, entry, module_url: publishedUrl, export_name: 'ThirdAction',
  };
  const firstLease = {
    scope: 'page', plugin_id: id, lease_id: firstLeaseId, entry: firstEntry, generation: 'gen-1',
    expires_at_ms: Date.now() + 60_000,
    graph: { plugins: [{ plugin_id: id, rev: firstRev, config: {}, sandbox: true, external_imports: [], entries: [firstEntry] }] },
    assembly: { active_plugins: [id], views: [], slots: [], commands: [], settings_sections: [] },
  } as UiLeaseDto;
  const secondLease = {
    scope: 'page', plugin_id: id, lease_id: secondLeaseId, entry: secondEntry, generation: 'gen-2',
    expires_at_ms: Date.now() + 60_000,
    graph: { plugins: [{ plugin_id: id, rev: secondRev, config: {}, sandbox: true, external_imports: [], entries: [secondEntry] }] },
    assembly: {
      active_plugins: [id],
      views: [{
        plugin_id: id, plugin_name: 'Multi', full_view_id: secondView, asset_url: null, module_url: secondEntry,
        view: {
          id: 'second', title: 'Second', description: '', icon: 'box', nav_group: 'standalone', order: 2,
          chrome: 'standard', renderer: 'client_module', entry, declarative_spec: null,
        },
      }],
      slots: [{ ...secondSlot, module_url: secondEntry }],
      commands: [],
      settings_sections: [],
    },
  } as UiLeaseDto;

  const pages = new Map([[id, firstLease]]);
  const viewPages = new Map([[firstView, firstLease], [secondView, secondLease]]);
  const principal = {
    tenant_id: 't1', user_id: 'u1', auth_method: 'ipc', email: '', role: 'member', permissions: [],
  };
  const sdkHook = renderHook(() => useHostPluginSdk(
    [id], principal, vi.fn(), vi.fn(), vi.fn(), { [id]: 'gen-2' }, undefined, undefined,
    pages, undefined, undefined, viewPages,
  ));
  let seenSecondSdk: PluginSlotProps['sdk'] | undefined;
  let seenThirdSdk: PluginSlotProps['sdk'] | undefined;
  const Action = ({ sdk, indicator }: PluginSlotProps & { indicator?: { unread: number; pending: number } | null }) => {
    seenSecondSdk = sdk;
    return <span data-testid="second-action" data-lease={sdk.execution?.id ?? 'none'}>{indicator ? `${indicator.unread}/${indicator.pending}` : 'idle'}</span>;
  };
  const ThirdAction = ({ sdk }: PluginSlotProps) => {
    seenThirdSdk = sdk;
    return <span data-testid="third-action" data-lease={sdk.execution?.id ?? 'none'} />;
  };
  const load = vi.fn(async () => ({ Action, ThirdAction }));
  vi.stubGlobal('fetch', vi.fn(async () => Response.json({
    plugins: [{
      plugin_id: id, rev: secondRev, config: {}, sandbox: true, external_imports: [],
      entries: [`/api/v1/plugins/${id}/modules/${secondRev}/${entry}`],
    }],
  })));
  try {
    syncPluginUiSlots(registry, [secondSlot, thirdSlot], vi.fn(), sdkHook.result.current, load);
    render(
      <PackageBindings value={{ pages, viewPages, pageOwners: new Set() }}>
        <SlotRegistryProvider registry={registry}><SlotHost name="header.actions" props={{}} /></SlotRegistryProvider>
      </PackageBindings>,
    );
    const secondEl = await screen.findByTestId('second-action');
    const thirdEl = await screen.findByTestId('third-action');
    expect(secondEl).toHaveAttribute('data-lease', secondLeaseId);
    expect(seenSecondSdk?.routes.url('/status')).toContain('__agistack_lease=' + secondLeaseId);
    const targetViewSdk = sdkHook.result.current(id, secondView);
    expect(seenSecondSdk?.routes).toBe(targetViewSdk.routes);
    // Publishing an indicator on the second view's SDK must update the header action bound to that view.
    const services = pageServices(targetViewSdk, () => true, vi.fn());
    await act(async () => {
      await services('indicator', [3, 1], false);
    });
    expect(secondEl).toHaveTextContent('3/1');
    // An unvisited sibling view's header action must not borrow the first view's lease.
    expect(thirdEl).toHaveAttribute('data-lease', 'none');
    expect(seenThirdSdk?.execution).toBeUndefined();
    act(() => clearPluginUiSlots(registry));
  } finally {
    clearPluginUiSlots(registry);
    vi.unstubAllGlobals();
    cleanup();
  }
});
