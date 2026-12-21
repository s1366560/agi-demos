import { act, cleanup, renderHook, waitFor } from '@testing-library/react';
import { afterEach, expect, it, vi } from 'vitest';
import type { UiAssemblySlotDto } from '@/generated/UiAssemblySlotDto';
import type { UiLeaseDto } from '@/generated/UiLeaseDto';
import { createPluginUiSdk } from '../PluginUiSdk';
import { getHostAuthToken, setHostAuthToken } from '@/services/httpBase';
import { boundSlot, closePanel, leasedPanel, releaseDisabledLayouts, signOut, usePanelLease } from './panelLeases';

const id = 'example.notes';
const uuid = 'a9d214b0-c8ec-415e-b85a-d1e8d85754f7';
const rev = 'b'.repeat(64);
const entry = '/api/v1/plugins/' + id + '/leases/' + uuid + '/modules/' + rev + '/ui/client.mjs';
const slot = {plugin_id: id, slot: 'rightbar.tab.body', id:'notes',
  module_url: '/api/v1/plugins/' + id + '/assets/ui/client.mjs?rev=' + rev} as UiAssemblySlotDto;
const adapter = vi.fn((pluginId, lease) => createPluginUiSdk(pluginId, {
  lease, generation: lease.generation, getPrincipal: () => null, navigate() {}, notify() {},
}));
afterEach(() => {
  cleanup();
  Object.defineProperty(document, 'hidden', { configurable: true, value: false });
  vi.useRealTimers();
  setHostAuthToken(null);
  sessionStorage.clear();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

it('pins both mounts of the layout only when its plugin explicitly supports parallel execution', () => {
  for (const name of ['workspace.rightbar', 'workspace.bottom', 'rightbar.tab.body', 'rightbar.tab.title']) {
    const item = {...slot, renderer:'client_module', slot:name} as UiAssemblySlotDto;
    expect(leasedPanel(item, [id])).toBe(true);
    expect(leasedPanel(item, [])).toBeFalsy();
    expect(leasedPanel({...item, renderer:'sandbox_iframe'}, [id])).toBeFalsy();
  }
});

it('uses the paired title entry in the original lease only when both the assembly and graph allow it', () => {
  const title = entry.replace('client.mjs','title.mjs');
  const header = {...slot, renderer:'client_module', slot:'rightbar.tab.title', entry:'ui/title.mjs',
    module_url:title} as UiAssemblySlotDto;
  const lease = {lease_id:uuid,plugin_id:id,entry,assembly:{slots:[header]},
    graph:{plugins:[{plugin_id:id,rev,entries:[entry,title],external_imports:[]}]}} as unknown as UiLeaseDto;
  expect(boundSlot(lease,{...header,module_url:'published'})).toBe(header);
  expect(boundSlot(lease,slot)).toBeUndefined();
  const denied = {...lease,graph:{...lease.graph,plugins:[{...lease.graph.plugins[0],entries:[entry]}]}};
  expect(boundSlot(denied,header)).toBeUndefined();
  expect(boundSlot(lease,{...header,id:'unrelated'})).toBeUndefined();
});

it('retains the panel and its SDK across publication, detaches on session change and releases on close', async () => {
  setHostAuthToken('test-session');
  const calls: string[] = [];
  const fetch = vi.fn(async (url: string, init: RequestInit) => {
    calls.push(init.method + ' ' + url);
    if (init.method === 'DELETE') return new Response(null,{status:204});
    const scope = init.body ? JSON.parse(String(init.body)).scope : 'tab-' + '00'.repeat(32);
    return Response.json({lease_id:uuid,plugin_id:id, generation:'g1', scope, entry,
      assembly:{active_plugins:[id]},graph:{plugins:[{plugin_id:id, rev, entries:[entry], external_imports:[]}]}});
  });
  vi.stubGlobal('crypto',{subtle:{digest: async () => new Uint8Array(32).buffer}});
  vi.stubGlobal('fetch',fetch);
  const ui = renderHook((item: typeof slot) => usePanelLease(item,'session','tab',adapter), {initialProps:slot});
  await waitFor(() => expect(ui.result.current.current).toBeTruthy());
  const first = ui.result.current.current;
  expect(first).not.toBe('error');
  ui.rerender({...slot,module_url:slot.module_url!.replace(rev,'a'.repeat(64))});
  expect(ui.result.current.current).toBe(first);
  ui.unmount();
  await act(async () => {});
  expect(calls.some(c => c.startsWith('DELETE'))).toBe(false);
  closePanel(id + ':notes','session','tab');
  expect(calls.filter(c => c.startsWith('DELETE'))).toEqual(['DELETE /api/v1/ui/leases/' + uuid]);
});

it.each([403,404])('does not replace a panel after renewal fails with HTTP %i', async status => {
  setHostAuthToken('test-session');
  const fetch = vi.fn(async (url: string, init: RequestInit) => {
    if (url.endsWith('/renew')) return new Response('',{status});
    if (init.method === 'DELETE') return new Response(null,{status:204});
    const scope = JSON.parse(String(init.body)).scope;
    return Response.json({lease_id:uuid,plugin_id:id,generation:'first',scope,entry,
      assembly:{active_plugins:[id]},graph:{plugins:[{plugin_id:id,rev,entries:[entry],external_imports:[]}]}});
  });
  vi.stubGlobal('crypto',{subtle:{digest: async () => new Uint8Array(32).buffer}});
  vi.stubGlobal('fetch',fetch);
  const use = () => usePanelLease(slot,'s','pinned',adapter);
  const ui = renderHook(use);
  await waitFor(() => expect(ui.result.current.current).toBeTruthy());
  act(() => ui.result.current.retry());
  await waitFor(() => expect(ui.result.current.current).toBe('error'));
  act(() => ui.result.current.retry());
  await waitFor(() => expect(fetch.mock.calls).toHaveLength(3));
  expect(fetch.mock.calls.slice(1).map(([url]) => url)).toEqual(Array(2).fill('/api/v1/ui/leases/'+uuid+'/renew'));
  ui.unmount();
  await act(async () => {});
  const restored = renderHook(use);
  await waitFor(() => expect(restored.result.current.current).toBeTruthy());
  expect(JSON.parse(String(fetch.mock.calls[3][1].body))).toMatchObject({expected_lease_id:uuid});
  restored.unmount();
  closePanel(id+':notes','s','pinned');
});

it.each([403,404])('offers explicit replacement only for a missing previous layout (HTTP %i)', async status => {
  setHostAuthToken('layout-session');
  const fetch = vi.fn(async (url: string, init: RequestInit) => {
    if (url.endsWith('/renew')) return new Response('',{status});
    const scope = JSON.parse(String(init.body)).scope;
    return Response.json({lease_id:uuid,plugin_id:id,generation:'first',scope,entry,
      assembly:{active_plugins:[id]},graph:{plugins:[{plugin_id:id,rev,entries:[entry],external_imports:[]}]}});
  });
  vi.stubGlobal('crypto',{subtle:{digest: async () => new Uint8Array(32).buffer}});
  vi.stubGlobal('fetch',fetch);
  const layout = {...slot,slot:'workspace.rightbar'};
  const ui = renderHook(() => usePanelLease(layout,null,'layout',adapter));
  await waitFor(() => expect(ui.result.current.current).toBeTruthy());
  act(() => ui.result.current.retry());
  await waitFor(() => expect(ui.result.current.current).toBe(status === 404 ? 'layout-missing' : 'error'));
  expect(fetch).toHaveBeenCalledTimes(2);
});

it('retains the expected lease ID across a fresh login in this page and forgets it on logout', async () => {
  setHostAuthToken('first-login');
  const calls: string[] = [];
  const fetch = vi.fn(async (url: string, init: RequestInit) => {
    if (url.endsWith('/logout')) return new Response(null,{status:204});
    const request = JSON.parse(String(init.body));
    calls.push(request.expected_lease_id);
    return Response.json({lease_id:uuid,plugin_id:id,generation:'first',scope:request.scope,entry,
      assembly:{active_plugins:[id]},graph:{plugins:[{plugin_id:id,rev,entries:[entry],external_imports:[]}]}});
  });
  vi.stubGlobal('crypto',{subtle:{digest: async () => new Uint8Array(32).buffer}});
  vi.stubGlobal('fetch',fetch);
  async function open() {
    const ui = renderHook(() => usePanelLease(slot,'s','restored',adapter));
    await waitFor(() => expect(ui.result.current.current).toBeTruthy());
    ui.unmount();
    await act(async () => {});
  }
  await open();
  setHostAuthToken('fresh-login');
  await open();
  await signOut();
  setHostAuthToken('after-logout');
  await open();
  expect(calls).toEqual([undefined,uuid,undefined]);
});

it('revokes resource tickets before forgetting the credential', async () => {
  setHostAuthToken('test-session');
  const fetch = vi.fn(async () => {
    expect(getHostAuthToken()).toBe('test-session');
    return new Response(null,{status:204});
  });
  vi.stubGlobal('fetch',fetch);
  await signOut();
  expect(fetch).toHaveBeenCalledWith('/api/v1/ui/leases/logout', expect.objectContaining({method:'POST'}));
  expect(getHostAuthToken()).toBeNull();
});

it('forgets a retained layout after actual deactivation, never after a parallel publication', async () => {
  setHostAuthToken('test-session');
  const requests: (string | undefined)[] = [];
  vi.stubGlobal('crypto',{subtle:{digest: async () => new Uint8Array(32).buffer}});
  vi.stubGlobal('fetch',vi.fn(async (_url: string, init: RequestInit) => {
    if (init.method === 'DELETE') return new Response('',{status:404});
    const body = JSON.parse(String(init.body));
    requests.push(body.expected_lease_id);
    return Response.json({lease_id:uuid,plugin_id:id,generation:'old',scope:body.scope,entry,
      assembly:{active_plugins:[id]},graph:{plugins:[{plugin_id:id,rev,entries:[entry],external_imports:[]}]}});
  }));
  const layout = {...slot,slot:'workspace.rightbar',renderer:'client_module' as const};
  async function mount() {
    const ui = renderHook(() => usePanelLease(layout,null,'layout',adapter));
    await waitFor(() => expect(ui.result.current.current).toBeTruthy());
    ui.unmount();
    await act(async () => {});
  }
  await mount();
  const before = {active_plugins:[id], slots:[layout], parallel_plugins:[id]};
  releaseDisabledLayouts(before,[id]);
  await mount();
  releaseDisabledLayouts(before,[]);
  await mount();
  expect(requests).toEqual([undefined,uuid,undefined]);
});

it('renews active panel leases through the shared renew-batch coordinator and survives >100s sleep', async () => {
  vi.useFakeTimers();
  setHostAuthToken('panel-batch-session');
  let scope = '';
  let batchCalls = 0;
  const fetch = vi.fn(async (url: string, init: RequestInit) => {
    if (init.method === 'DELETE') return new Response(null, { status: 204 });
    if (url === '/api/v1/ui/leases/renew-batch') {
      batchCalls += 1;
      const body = JSON.parse(String(init.body)) as { lease_ids: string[] };
      expect(body.lease_ids).toEqual([uuid]);
      return Response.json({
        results: [
          {
            lease_id: uuid,
            status: 200,
            lease: {
              lease_id: uuid,
              plugin_id: id,
              generation: 'first',
              scope,
              entry,
              assembly: { active_plugins: [id] },
              graph: { plugins: [{ plugin_id: id, rev, entries: [entry], external_imports: [] }] },
            },
          },
        ],
      });
    }
    scope = JSON.parse(String(init.body)).scope;
    return Response.json({
      lease_id: uuid,
      plugin_id: id,
      generation: 'first',
      scope,
      entry,
      assembly: { active_plugins: [id] },
      graph: { plugins: [{ plugin_id: id, rev, entries: [entry], external_imports: [] }] },
    });
  });
  vi.stubGlobal('crypto', { subtle: { digest: async () => new Uint8Array(32).buffer } });
  vi.stubGlobal('fetch', fetch);
  Object.defineProperty(document, 'hidden', { configurable: true, value: false });

  const ui = renderHook(() => usePanelLease(slot, 's-batch', 'tab-batch', adapter));
  await act(async () => {
    await vi.advanceTimersByTimeAsync(0);
  });
  expect(typeof ui.result.current.current).toBe('object');

  // Sleep 120s while hidden, then wake -> one renew-batch keeps panel mounted
  Object.defineProperty(document, 'hidden', { configurable: true, value: true });
  document.dispatchEvent(new Event('visibilitychange'));
  await act(async () => {
    await vi.advanceTimersByTimeAsync(120_000);
  });
  expect(batchCalls).toBe(0);

  Object.defineProperty(document, 'hidden', { configurable: true, value: false });
  await act(async () => {
    document.dispatchEvent(new Event('visibilitychange'));
    await vi.advanceTimersByTimeAsync(0);
  });
  expect(batchCalls).toBe(1);
  expect(typeof ui.result.current.current).toBe('object');

  ui.unmount();
  await act(async () => {
    await vi.advanceTimersByTimeAsync(0);
  });
  closePanel(id + ':notes', 's-batch', 'tab-batch');
  vi.useRealTimers();
});
