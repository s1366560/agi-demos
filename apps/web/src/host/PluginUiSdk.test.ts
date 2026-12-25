import { renderHook } from '@testing-library/react';
import { StrictMode } from 'react';
import { useHostPluginSdk } from '@/host/useHostPluginSdk';
import { afterEach, describe, expect, it, vi } from 'vitest';

import {
  clientPluginRegistry,
  createPluginUiSdk,
  disposePluginUiSdk,
  forSettingsEditor,
  type ClientPluginProviderProps,
} from '@/host/PluginUiSdk';
import { hostApiClient } from '@/services/hostApiClient';
import { hostEventStream } from '@/services/hostEventStream';
import { HttpError, setHostAuthToken } from '@/services/httpBase';

import type { PrincipalDto } from '@/generated/PrincipalDto';
import type { UiLeaseDto } from '@/generated/UiLeaseDto';

class SpyEventSource {
  static instances: SpyEventSource[] = [];
  readonly url: string;
  onopen: (() => void) | null = null;
  onmessage: ((ev: { data: string }) => void) | null = null;
  onerror: (() => void) | null = null;
  closed = false;

  constructor(url: string) {
    this.url = url;
    SpyEventSource.instances.push(this);
  }

  close(): void {
    this.closed = true;
  }
}

describe('PluginUiSdk & ClientPluginRegistry', () => {
  const origEs = globalThis.EventSource;
  const origFetch = globalThis.fetch;

  afterEach(() => {
    hostEventStream.closeAll();
    setHostAuthToken(null);
    SpyEventSource.instances = [];
    (globalThis as unknown as { EventSource: unknown }).EventSource = origEs;
    globalThis.fetch = origFetch;
    vi.restoreAllMocks();
  });

  it('retires shared SDKs and editor subscriptions on a real access change only', async () => {
    const principal: PrincipalDto = {
      user_id: 'a', tenant_id: 't', email: 'example@test.local', role: 'member',
      permissions: ['demo:read', 'demo:write'], auth_method: 'jwt',
    };
    const hook = renderHook((p: PrincipalDto) =>
      useHostPluginSdk(['demo'], p, vi.fn(), vi.fn(), vi.fn())('demo'),
      { initialProps: principal, wrapper: StrictMode });
    const original = hook.result.current;
    const editor = forSettingsEditor(original);
    hook.rerender({ ...principal, permissions: [...principal.permissions].reverse() });
    await Promise.resolve();
    expect(hook.result.current).toBe(original);
    expect(editor.auth.getPrincipal()).toBeTruthy();
    hook.rerender({ ...principal, permissions: ['demo:read'] });
    expect(hook.result.current).not.toBe(original);
    expect(editor.auth.getPrincipal()).toBeNull();
    await expect(editor.settings.get()).rejects.toThrow();
    const current = hook.result.current;
    hook.unmount();
    await Promise.resolve();
    expect(current.auth.getPrincipal()).toBeNull();
  });

  it('retires only the replaced activation, including the same version after reconnect', async () => {
    const hook = renderHook((generation: string) => {
      const make = useHostPluginSdk(['demo', 'other'], null, vi.fn(), vi.fn(), vi.fn(),
        { demo: generation, other: '1' });
      return [make('demo'), make('other')];
    }, { initialProps: '1', wrapper: StrictMode });
    const [old, other] = hook.result.current;
    hook.rerender('2');
    expect(hook.result.current[0]).not.toBe(old);
    expect(hook.result.current[1]).toBe(other);
    expect(old!.scope.getSnapshot().sessionId).toBeNull();
    await expect(old!.settings.get()).rejects.toThrow();
  });

  it('pins HTTP, media and socket requests to the current activation even with custom headers', async () => {
    const sdk = createPluginUiSdk('demo', {
      generation: 'activation-2', getPrincipal: () => null, navigate: vi.fn(), notify: vi.fn(),
    });
    const request = vi.fn<typeof fetch>().mockResolvedValue(Response.json({}));
    globalThis.fetch = request;
    await sdk.routes.fetch('/jobs', { headers: { 'X-Agistack-Plugin-Generation': 'stale', 'Accept': 'application/json' } });
    expect(request.mock.calls[0][1]?.headers).toMatchObject({
      'x-agistack-plugin-generation': 'activation-2', accept: 'application/json',
    });
    expect(sdk.routes.url('/file?q=1')).toContain('?q=1&__agistack_generation=activation-2');
    expect(sdk.routes.wsUrl?.('/live')).toContain('?__agistack_generation=activation-2');
    disposePluginUiSdk(sdk);
    expect(() => sdk.routes.url('/file')).toThrow();
    expect(request.mock.calls[0][1]?.signal?.aborted).toBe(true);
  });

  it('preserves a leased page SDK across publications, retiring it on revocation', async () => {
    const lease = {
      plugin_id:'demo', generation:'first', lease_id:'bfbaae63-6600-45a1-bbed-676728e9637b',
      graph:{plugins:[{plugin_id:'demo', rev:'a'.repeat(64)}]},
    } as UiLeaseDto;
    const hook = renderHook((generation:string) => {
      const pages = new Map(generation === 'denied' ? [] : [['demo',lease] as const]);
      const make = useHostPluginSdk(['demo'], null, vi.fn(), vi.fn(), vi.fn(),
        {demo:generation}, undefined, undefined, pages);
      return make('demo');
    }, {initialProps:'first', wrapper:StrictMode});
    const sdk = hook.result.current;
    hook.rerender('second');
    expect(hook.result.current).toBe(sdk);
    expect(sdk.execution?.id).toBe(lease.lease_id);
    const media = new URL(sdk.routes.url('/file?q=one?two&__agistack_lease=bad'),location.origin);
    expect(media.searchParams.get('q')).toBe('one?two');
    expect(media.searchParams.getAll('__agistack_lease')).toEqual([lease.lease_id]);
    expect(sdk.routes.wsUrl?.('/live')).toContain('?__agistack_generation=first&__agistack_lease='+lease.lease_id);
    hook.rerender('denied');
    expect(() => sdk.routes.url('/file')).toThrow();
  });

  it('keeps distinct canvas and overlay leases for different views from one package', () => {
    const id = 'ext.reports';
    const first = {
      plugin_id: id, generation: 'first', lease_id: crypto.randomUUID(),
      graph: { plugins: [{ plugin_id: id, rev: 'a'.repeat(64) }] },
    } as UiLeaseDto;
    const second = { ...first, lease_id: crypto.randomUUID() };
    const hook = renderHook(({ open, version }: { open: boolean; version: string }) => {
      const pages = new Map([[id, first]]);
      const views = new Map([[id + ':main', first]]);
      if (open) views.set(id + ':more', second);
      return useHostPluginSdk([id], null, vi.fn(), vi.fn(), vi.fn(), { [id]: version }, undefined, undefined,
        pages, undefined, undefined, views);
    }, { initialProps: { open: true, version: 'first' } });
    const main = hook.result.current(id, id + ':main');
    const more = hook.result.current(id, id + ':more');
    const unleased = hook.result.current(id, null);
    expect(main.execution?.id).toBe(first.lease_id);
    expect(more.execution?.id).toBe(second.lease_id);
    expect(more.routes.url('/summary')).toContain('__agistack_lease=' + second.lease_id);
    expect(unleased.execution).toBeUndefined();
    expect(unleased.routes.url('/summary')).not.toContain('__agistack_lease=');
    hook.rerender({ open: false, version: 'second' });
    expect(hook.result.current(id, id + ':main')).toBe(main);
    expect(() => more.routes.url('/summary')).toThrow();
    expect(() => unleased.routes.url('/summary')).toThrow();
  });

  it('retains the signed execution for assets, fetch and events even when the caller supplies conflicting headers', async () => {
    const lease = {
      plugin_id:'demo', generation:'first', lease_id:'bfbaae63-6600-45a1-bbed-676728e9637b',
      graph:{plugins:[{plugin_id:'demo', rev:'a'.repeat(64)}]},
    } as UiLeaseDto;
    const options = {lease, generation:'first', getPrincipal: () => null, navigate: vi.fn(), notify: vi.fn()};
    expect(() => createPluginUiSdk('other',options)).toThrow('execution mismatch');
    expect(() => createPluginUiSdk('demo',{...options,generation:'second'})).toThrow('execution mismatch');
    const sdk = createPluginUiSdk('demo',options);
    expect(sdk.routes.url('/file?q=1')).toMatch(/\?q=1&__agistack_generation=first$/);
    const request = vi.fn<typeof fetch>().mockResolvedValue(Response.json({}));
    globalThis.fetch = request;
    await sdk.routes.fetch('/jobs',{headers:{'X-Agistack-Ui-Lease':'other'}});
    expect(request.mock.calls[0][1]?.headers).toMatchObject({
      'x-agistack-plugin-generation':'first', 'x-agistack-ui-lease':lease.lease_id,
    });
    expect(sdk.assets.url('ui/icon.svg')).toBe('/api/v1/plugins/demo/leases/'+lease.lease_id+
      '/modules/'+lease.graph.plugins[0].rev+'/ui/icon.svg');
    const publish = vi.spyOn(hostApiClient,'publishPluginEvent').mockResolvedValue({topic:'demo.ready',delivered:1});
    await sdk.events.publish('demo.ready',{});
    expect(publish).toHaveBeenCalledWith('demo','first',{topic:'demo.ready',payload:{}},expect.any(AbortSignal),lease.lease_id);
    disposePluginUiSdk(sdk);
    expect(() => sdk.assets.url('ui/icon.svg')).toThrow();
  });

  it('uses the panel lease for terminal sockets even when a different page generation is mounted', () => {
    const id = 'agistack.dev-workspace';
    const page = {
      plugin_id:id, generation:'page', lease_id:'bfbaae63-6600-45a1-bbed-676728e9637b',
      graph:{plugins:[{plugin_id:id, rev:'a'.repeat(64)}]},
    } as UiLeaseDto;
    const panel = {...page,generation:'tab',lease_id:'eb7a4eb5-06d6-4760-8aec-d98c17882906'};
    const { result } = renderHook(() => useHostPluginSdk([id], null, vi.fn(), vi.fn(), vi.fn(), { [id]:'latest' },
      undefined, undefined, new Map([[id,page]])));
    const sdk = result.current(id,panel);
    const url = new URL(sdk.routes.wsUrl!('/terminals/pty?__agistack_lease=bad'),location.origin);
    expect(url.searchParams.get('__agistack_generation')).toBe(panel.generation);
    expect(url.searchParams.getAll('__agistack_lease')).toEqual([panel.lease_id]);
    expect(result.current(id).routes.wsUrl!('/terminals/pty')).toContain(page.lease_id);
    disposePluginUiSdk(sdk);
  });

  it('loads protected media from the same signed page with header authentication and no redirect', async () => {
    const lease = {
      plugin_id:'demo', generation:'old', lease_id:'bfbaae63-6600-45a1-bbed-676728e9637b',
      graph:{plugins:[{plugin_id:'demo',rev:'a'.repeat(64)}]},
    } as UiLeaseDto;
    const sdk=createPluginUiSdk('demo',{lease,generation:'old',pageLease:true,
      getPrincipal:()=>null,navigate:vi.fn(),notify:vi.fn()});
    setHostAuthToken('example');
    const fetch=vi.fn<typeof globalThis.fetch>().mockResolvedValue(new Response('file'));
    globalThis.fetch=fetch;
    const file=await sdk.routes.fetchBlob!('/attachment/1');
    expect(file.size).toBe(4);
    const [url,init]=fetch.mock.calls[0];
    expect(url).toBe(sdk.routes.url('/attachment/1'));
    expect(url).not.toContain('example');
    expect(init).toMatchObject({cache:'no-store',redirect:'error',headers:{Authorization:'Bearer example'}});
    await expect(sdk.routes.fetchBlob!('/../other')).rejects.toThrow();
    disposePluginUiSdk(sdk);
    expect(init?.signal?.aborted).toBe(true);
    await expect(sdk.routes.fetchBlob!('/attachment/1')).rejects.toThrow();
    expect(fetch).toHaveBeenCalledTimes(1);
  });

  it('does not advance a settings draft after a write with an unconfirmed profile version', async () => {
    const response = { plugin_id: 'demo', config: {}, revision: 2 };
    globalThis.fetch = vi.fn<typeof fetch>().mockResolvedValue(Response.json(response));
    await expect(hostApiClient.updatePluginConfig('demo', {
      config: {}, expected_revision: 1, expected_patch_revision: 4,
    })).rejects.toThrow('Unconfirmed profile revision');
  });

  it('fetches plugin config directly via GET /api/v1/plugins/{id}/config and fails closed on 403 without calling getUiAssembly', async () => {
    const asmSpy = vi.spyOn(hostApiClient, 'getUiAssembly');
    const fetchMock = vi
      .fn<typeof fetch>()
      .mockResolvedValueOnce({
        ok: true,
        status: 200,
        statusText: 'OK',
        json: async () => ({
          plugin_id: 'demo.plugin', revision: 1, config: { max_depth: 8, strict: true },
        }),
      } as unknown as Response)
      .mockResolvedValueOnce({
        ok: false,
        status: 403,
        statusText: 'Forbidden',
        text: async () => 'forbidden config',
      } as unknown as Response)
      .mockResolvedValueOnce({
        ok: true,
        status: 200,
        statusText: 'OK',
        json: async () => ['not', 'an', 'object'],
      } as unknown as Response);
    globalThis.fetch = fetchMock;

    const sdk = createPluginUiSdk('demo.plugin', {
      getPrincipal: () => null,
      navigate: vi.fn(),
      notify: vi.fn(),
    });

    const cfg = await sdk.settings.get();
    expect(cfg).toEqual({ max_depth: 8, strict: true });
    expect(fetchMock).toHaveBeenCalledWith(
      '/api/v1/plugins/demo.plugin/config?versioned=true',
      expect.any(Object),
    );
    expect(asmSpy).not.toHaveBeenCalled();

    // 403 propagates as HttpError (fail-closed)
    await expect(sdk.settings.get()).rejects.toSatisfy(
      (err: unknown) => err instanceof HttpError && err.status === 403,
    );

    // Non-object JSON payload is rejected fail-closed
    await expect(sdk.settings.get()).rejects.toThrow(/Invalid plugin config payload/i);
    expect(asmSpy).not.toHaveBeenCalled();
  });

  it('retains the original config revision across a conflict and rejects a stale account draft', async () => {
    const principal: PrincipalDto = {
      user_id: 'a', tenant_id: 't', email: 'example@test.local', role: 'admin', permissions: [], auth_method: 'jwt',
    };
    const sdk = createPluginUiSdk('demo.plugin', {
      getPrincipal: () => principal, navigate: vi.fn(), notify: vi.fn(),
    });
    const read = vi.spyOn(hostApiClient, 'getPluginConfigVersioned').mockResolvedValue({
      plugin_id: 'demo.plugin', config: { limit: 1 }, revision: 3, patchRevision: 7,
    });
    const write = vi.spyOn(hostApiClient, 'updatePluginConfig').mockRejectedValue(new HttpError(409, ''));
    await sdk.settings.get();
    await expect(sdk.settings.update({ limit: 2 })).rejects.toMatchObject({ status: 409 });
    expect(write).toHaveBeenCalledWith('demo.plugin', { config: { limit: 2 }, expected_revision: 3, expected_patch_revision: 7 });
    principal.user_id = 'b';
    await expect(sdk.settings.update({ limit: 2 })).rejects.toThrow(/account changed/);
    expect(write).toHaveBeenCalledTimes(1);
    expect(read).toHaveBeenCalledTimes(1);
  });

  it('isolates editor revisions from the same plugin in another view and shares disposal', async () => {
    const sdk = createPluginUiSdk('example', {
      getPrincipal: () => null, navigate: vi.fn(), notify: vi.fn(),
    });
    const editor = forSettingsEditor(sdk);
    vi.spyOn(hostApiClient,'getPluginConfigVersioned')
      .mockResolvedValueOnce({plugin_id:'example',config:{},revision:1,patchRevision:4})
      .mockResolvedValueOnce({plugin_id:'example',config:{},revision:2,patchRevision:9});
    const put = vi.spyOn(hostApiClient,'updatePluginConfig').mockRejectedValue(new HttpError(409,''));
    await editor.settings.get();
    await sdk.settings.get();
    await expect(editor.settings.update({limit:1})).rejects.toMatchObject({status:409});
    expect(put).toHaveBeenCalledWith('example',{config:{limit:1},expected_revision:1,expected_patch_revision:4});
    disposePluginUiSdk(sdk);
    await expect(editor.settings.get()).rejects.toThrow();
    expect(editor.routes).toBe(sdk.routes);
  });

  it('builds strictly contained routes.wsUrl and rejects traversal attempts', () => {
    const sdk = createPluginUiSdk('agistack.dev-workspace', {
      getPrincipal: () => null,
      navigate: vi.fn(),
      notify: vi.fn(),
    });

    expect(sdk.routes.wsUrl?.('/terminals/term-1')).toBe(
      '/api/v1/p/agistack.dev-workspace/ws/terminals/term-1',
    );
    expect(() => sdk.routes.wsUrl?.('/../../admin/ws')).toThrow();
    expect(() => sdk.routes.wsUrl?.('wss://evil.example/ws')).toThrow();
  });

  it('validates event topics and gates sdk.events.subscribe on principal permissions', () => {
    (globalThis as unknown as { EventSource: unknown }).EventSource = SpyEventSource;

    const viewer: PrincipalDto = {
      user_id: 'u-viewer',
      email: 'viewer@test.local',
      tenant_id: 't1',
      role: 'viewer',
      permissions: ['agistack.agent-runtime:read'],
      auth_method: 'jwt',
    };
    const member: PrincipalDto = {
      ...viewer,
      role: 'member',
      permissions: ['host:events:inspect'],
    };

    const viewerSdk = createPluginUiSdk('demo.plugin', {
      getPrincipal: () => viewer,
      navigate: vi.fn(),
      notify: vi.fn(),
    });

    // Invalid topics throw synchronously even before RBAC check
    expect(() => viewerSdk.events.subscribe('', vi.fn())).toThrow();
    expect(() => viewerSdk.events.subscribe('a,b', vi.fn())).toThrow();
    expect(() => viewerSdk.events.subscribe('a b', vi.fn())).toThrow();
    expect(() => viewerSdk.events.subscribe('a\nb', vi.fn())).toThrow();

    // Viewer without host:events:inspect receives no-op unsubscribe and opens 0 EventSources
    const unsubViewer = viewerSdk.events.subscribe('plan.updated', vi.fn());
    expect(SpyEventSource.instances).toHaveLength(0);
    unsubViewer();

    // Member with host:events:inspect opens SSE stream
    const memberSdk = createPluginUiSdk('demo.plugin', {
      getPrincipal: () => member,
      navigate: vi.fn(),
      notify: vi.fn(),
    });
    const unsubMember = memberSdk.events.subscribe('plan.updated', vi.fn());
    expect(SpyEventSource.instances).toHaveLength(1);
    expect(SpyEventSource.instances[0].url).toBe('/api/v1/events/stream?topics=plan.updated');
    unsubMember();
    expect(SpyEventSource.instances[0].closed).toBe(true);
  });

  it('isolates ordinary tenant subscriptions by publisher, topic and tenant', () => {
    vi.stubGlobal('EventSource', SpyEventSource);
    const principal: PrincipalDto = {
      user_id: 'user', tenant_id: 't1', email: '', role: 'member',
      permissions: ['demo.plugin:read'], auth_method: 'jwt',
    };
    const sdk = createPluginUiSdk('demo.plugin', {
      getPrincipal: () => principal, navigate: vi.fn(), notify: vi.fn(),
    });
    const listener = vi.fn();
    sdk.events.subscribe('wire.*', listener)();
    expect(SpyEventSource.instances).toHaveLength(0);
    const dispose = sdk.events.subscribe('demo.updated', listener);
    const source = SpyEventSource.instances[0];
    expect(source.url).toBe('/api/v1/p/demo.plugin/events/stream?topics=demo.updated');
    const frame = { source_plugin: 'demo.plugin', topic: 'demo.updated', tenant_id: 't1' };
    for (const change of [{ source_plugin: 'other' }, { tenant_id: 't2' }, { topic: 'wire.private' }, {}]) {
      source.onmessage?.({ data: JSON.stringify({ ...frame, ...change }) });
    }
    expect(listener).toHaveBeenCalledExactlyOnceWith(frame);
    disposePluginUiSdk(sdk);
    expect(source.closed).toBe(true);
    dispose();
    dispose();
    vi.unstubAllGlobals();
  });

  it('rejects wildcard topics in sdk.events.publish and forwards concrete topics', async () => {
    const pubSpy = vi
      .spyOn(hostApiClient, 'publishPluginEvent')
      .mockResolvedValue({ topic: 'demo.ready', delivered: 2 });

    const sdk = createPluginUiSdk('demo.plugin', {
      getPrincipal: () => null, generation: 'a1',
      navigate: vi.fn(),
      notify: vi.fn(),
    });

    await expect(sdk.events.publish('*', {})).rejects.toThrow(/Wildcard/i);
    await expect(sdk.events.publish('demo.*', {})).rejects.toThrow(/Wildcard/i);

    const out = await sdk.events.publish('demo.ready', { ok: true });
    expect(out).toEqual({ delivered: 2 });
    expect(pubSpy).toHaveBeenCalledWith('demo.plugin', 'a1', { topic: 'demo.ready', payload: { ok: true } }, expect.any(AbortSignal));
  });

  it('registers, sorts, filters, and disposes ClientPluginProvider entries deterministically', () => {
    const ProviderA = ({ children }: ClientPluginProviderProps) => children;
    const ProviderB = ({ children }: ClientPluginProviderProps) => children;
    const ProviderC = ({ children }: ClientPluginProviderProps) => children;

    const d1 = clientPluginRegistry.registerProvider({
      pluginId: 'test.zeta',
      order: 20,
      provider: ProviderA,
    });
    const d2 = clientPluginRegistry.registerProvider({
      pluginId: 'test.alpha',
      order: 10,
      provider: ProviderB,
    });
    const d3 = clientPluginRegistry.registerProvider({
      pluginId: 'test.beta',
      order: 10,
      provider: ProviderC,
    });

    try {
      const active = clientPluginRegistry.getActiveProviders(['test.zeta', 'test.beta', 'test.alpha']);
      expect(active.map((e) => e.pluginId)).toEqual(['test.alpha', 'test.beta', 'test.zeta']);

      const subset = clientPluginRegistry.getActiveProviders(['test.zeta']);
      expect(subset.map((e) => e.pluginId)).toEqual(['test.zeta']);
    } finally {
      d1();
      d2();
      d3();
    }

    expect(
      clientPluginRegistry.getActiveProviders(['test.alpha', 'test.beta', 'test.zeta']),
    ).toEqual([]);
  });
});
