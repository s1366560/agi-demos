import { createPluginUiSdk } from '@/host/PluginUiSdk';
import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { SandboxIframeHost } from '@/host/SandboxIframeHost';
import { localeRuntime } from '@/i18n/localeRuntime';
import { themeRuntime } from '@/theme/themeRuntime';

import type { EventStreamFrameDto } from '@/generated/EventStreamFrameDto';
import type { PluginUiSdk } from '@/host/PluginUiSdk';

function makeMockSdk(
  pluginId = 'demo.sandbox',
  overrides?: Partial<PluginUiSdk>,
): {
  sdk: PluginUiSdk;
  fetchSpy: ReturnType<typeof vi.fn>;
  publishSpy: ReturnType<typeof vi.fn>;
  subscribeSpy: ReturnType<typeof vi.fn>;
  settingsGetSpy: ReturnType<typeof vi.fn>;
  settingsUpdateSpy: ReturnType<typeof vi.fn>;
  notifySpy: ReturnType<typeof vi.fn>;
  listeners: Map<string, Set<(frame: EventStreamFrameDto) => void>>;
  disposers: ReturnType<typeof vi.fn>[];
} {
  const listeners = new Map<string, Set<(frame: EventStreamFrameDto) => void>>();
  const disposers: ReturnType<typeof vi.fn>[] = [];
  const fetchSpy = vi.fn().mockResolvedValue({ ok: true });
  const publishSpy = vi.fn().mockResolvedValue({ delivered: 1 });
  const settingsGetSpy = vi.fn().mockResolvedValue({ mode: 'strict' });
  const settingsUpdateSpy = vi.fn().mockResolvedValue({ mode: 'updated' });
  const notifySpy = vi.fn();
  const subscribeSpy = vi.fn(
    (topic: string, listener: (frame: EventStreamFrameDto) => void) => {
      let set = listeners.get(topic);
      if (!set) {
        set = new Set();
        listeners.set(topic, set);
      }
      set.add(listener);
      const dispose = vi.fn(() => {
        listeners.get(topic)?.delete(listener);
      });
      disposers.push(dispose);
      return dispose;
    },
  );

  const base = createPluginUiSdk('demo.plugin', { getPrincipal: () => null, navigate: vi.fn(), notify: vi.fn() });
  const sdk: PluginUiSdk = {
    ...base,
    pluginId,
    routes: {
      ...base.routes,
      url: (p) => `/api/v1/p/${pluginId}${p}`,
      wsUrl: (p) => `/api/v1/p/${pluginId}/ws${p}`,
      fetch: fetchSpy,
    },
    assets: {
      url: (p) => `/api/v1/plugins/${pluginId}/assets/${p}`,
    },
    events: {
      publish: publishSpy,
      subscribe: subscribeSpy,
    },
    settings: {
      get: settingsGetSpy,
      update: settingsUpdateSpy,
    },
    ui: { ...base.ui,
      navigate: vi.fn(),
      notify: notifySpy,
    },
    auth: {
      getPrincipal: () => null,
    },
    ...overrides,
  };

  return {
    sdk,
    fetchSpy,
    publishSpy,
    subscribeSpy,
    settingsGetSpy,
    settingsUpdateSpy,
    notifySpy,
    listeners,
    disposers,
  };
}

function attachFakeWindow(iframe: HTMLIFrameElement): {
  win: Window;
  postMessage: ReturnType<typeof vi.fn>;
} {
  const postMessage = vi.fn();
  const win = { postMessage } as unknown as Window;
  Object.defineProperty(iframe, 'contentWindow', { value: win, configurable: true });
  return { win, postMessage };
}

async function dispatchSdkReq(
  win: Window,
  id: number | string,
  method: string,
  params?: unknown,
): Promise<void> {
  await act(async () => {
    window.dispatchEvent(
      new MessageEvent('message', {
        source: win,
        origin: 'null',
        data: { type: 'agistack:sdk:request', id, method, params },
      }),
    );
    await Promise.resolve();
  });
}

function makeFrame(topic: string, payload: Record<string, unknown> = {}): EventStreamFrameDto {
  return {
    seq: 1,
    event_id: `ev-${topic}`,
    topic,
    source_plugin: 'demo.sender',
    tenant_id: 'default',
    trace_id: 'tr-1',
    payload,
    timestamp_ms: 1000,
  };
}

describe('SandboxIframeHost security & postMessage event bridge', () => {
  beforeEach(() => {
    themeRuntime.resetDefaults();
    localeRuntime.setLocale('en');
  });

  afterEach(() => {
    cleanup();
    themeRuntime.resetDefaults();
    localeRuntime.setLocale('en');
    vi.restoreAllMocks();
  });

  it('blocks untrusted, cross-origin, traversal, and foreign-plugin assetUrls without rendering an iframe', () => {
    const { sdk } = makeMockSdk();
    const badUrls = [
      'https://evil.example/api/v1/plugins/demo.sandbox/assets/ui/index.html',
      'javascript:alert(1)',
      '//evil.example/api/v1/plugins/demo.sandbox/assets/ui/index.html',
      '/api/v1/plugins/other.plugin/assets/ui/index.html',
      '/api/v1/plugins/demo.sandbox/assets/../secret.html',
      '/api/v1/plugins/demo.sandbox/assets/%2e%2e/secret.html',
      '/api/v1/plugins/demo.sandbox/assets/ui/index.html?evil=1',
      '/api/v1/plugins/demo.sandbox/assets/ui/index.html#frag',
    ];

    for (const url of badUrls) {
      const { container, unmount } = render(
        <SandboxIframeHost pluginId="demo.sandbox" title="Untrusted" assetUrl={url} sdk={sdk} />,
      );
      expect(screen.getByTestId('sandbox-iframe-error-demo.sandbox')).toBeInTheDocument();
      expect(container.querySelector('iframe')).toBeNull();
      unmount();
    }

    const validRev = 'a'.repeat(64);
    const { container } = render(
      <SandboxIframeHost
        pluginId="demo.sandbox"
        title="Trusted"
        assetUrl={`/api/v1/plugins/demo.sandbox/assets/ui/index.html?rev=${validRev}`}
        sdk={sdk}
      />,
    );
    const iframe = container.querySelector('iframe');
    expect(iframe).not.toBeNull();
    expect(iframe?.getAttribute('sandbox')).toBe('allow-scripts');
  });

  it('rejects postMessage from foreign source or non-opaque origin and enforces RPC validation including wire/host publish blocks', async () => {
    const { sdk, fetchSpy, notifySpy, settingsUpdateSpy, publishSpy } = makeMockSdk();
    const { container } = render(
      <SandboxIframeHost
        pluginId="demo.sandbox"
        title="Hardened"
        assetUrl="/api/v1/plugins/demo.sandbox/assets/ui/index.html"
        sdk={sdk}
      />,
    );

    const iframe = container.querySelector('iframe') as HTMLIFrameElement;
    const { win: fakeWin, postMessage: mockPostMessage } = attachFakeWindow(iframe);

    await act(async () => {
      window.dispatchEvent(
        new MessageEvent('message', {
          source: fakeWin,
          origin: 'https://evil.example',
          data: { type: 'agistack:sdk:request', id: 1, method: 'ui.notify', params: { message: 'x' } },
        }),
      );
      window.dispatchEvent(
        new MessageEvent('message', {
          source: fakeWin,
          origin: 'http://localhost:3000',
          data: { type: 'agistack:sdk:request', id: 2, method: 'ui.notify', params: { message: 'x' } },
        }),
      );
      window.dispatchEvent(
        new MessageEvent('message', {
          source: window,
          origin: 'null',
          data: { type: 'agistack:sdk:request', id: 3, method: 'ui.notify', params: { message: 'x' } },
        }),
      );
      await Promise.resolve();
    });
    expect(notifySpy).not.toHaveBeenCalled();
    expect(mockPostMessage).not.toHaveBeenCalled();

    await dispatchSdkReq(fakeWin, 10, 'routes.fetch', { path: '/ping', method: 'CONNECT' });
    await dispatchSdkReq(fakeWin, 11, 'routes.fetch', {
      path: '/ping',
      method: 'POST',
      body: { a: 1 },
      headers: { Authorization: 'Bearer spoofed' },
    });
    await dispatchSdkReq(fakeWin, 12, 'settings.update', { config: ['bad'] });
    await dispatchSdkReq(fakeWin, 13, 'events.publish', { topic: 'demo.*', payload: {} });
    await dispatchSdkReq(fakeWin, 14, 'events.publish', {
      topic: 'wire.session_event',
      payload: { spoof: true },
    });
    await dispatchSdkReq(fakeWin, 15, 'events.publish', {
      topic: 'host.plugin.activated',
      payload: { spoof: true },
    });
    await dispatchSdkReq(fakeWin, 16, 'ui.notify', { message: 'x'.repeat(700) });

    await waitFor(() => {
      expect(mockPostMessage).toHaveBeenCalledWith(
        expect.objectContaining({ id: 10, error: expect.stringMatching(/Disallowed HTTP method/i) }),
        '*',
      );
      expect(mockPostMessage).toHaveBeenCalledWith(
        expect.objectContaining({ id: 11, result: { ok: true } }),
        '*',
      );
      expect(mockPostMessage).toHaveBeenCalledWith(
        expect.objectContaining({ id: 12, error: expect.stringMatching(/plain object/i) }),
        '*',
      );
      expect(mockPostMessage).toHaveBeenCalledWith(
        expect.objectContaining({ id: 13, error: expect.stringMatching(/Wildcard/i) }),
        '*',
      );
      expect(mockPostMessage).toHaveBeenCalledWith(
        expect.objectContaining({ id: 14, error: expect.stringMatching(/Disallowed/i) }),
        '*',
      );
      expect(mockPostMessage).toHaveBeenCalledWith(
        expect.objectContaining({ id: 15, error: expect.stringMatching(/Disallowed/i) }),
        '*',
      );
      expect(mockPostMessage).toHaveBeenCalledWith(
        expect.objectContaining({ id: 16, result: { ok: true } }),
        '*',
      );
    });

    expect(fetchSpy).toHaveBeenCalledTimes(1);
    expect(fetchSpy).toHaveBeenCalledWith('/ping', {
      method: 'POST',
      body: JSON.stringify({ a: 1 }),
    });
    expect(settingsUpdateSpy).not.toHaveBeenCalled();
    expect(publishSpy).not.toHaveBeenCalled();
    expect(notifySpy).toHaveBeenCalledWith('x'.repeat(500));
  });

  it('rejects dotless wildcards and wire/host topics, filters restricted frames defensively, and enforces cap, {all:true}, theme survival, and 4-path teardown', async () => {
    const { sdk, subscribeSpy, listeners, disposers } = makeMockSdk('demo.sandbox');
    const { container, rerender, unmount } = render(
      <SandboxIframeHost
        pluginId="demo.sandbox"
        title="Live Events"
        assetUrl="/api/v1/plugins/demo.sandbox/assets/ui/index.html"
        sdk={sdk}
      />,
    );

    let iframe = container.querySelector('iframe') as HTMLIFrameElement;
    let { win: fakeWin, postMessage: mockPostMessage } = attachFakeWindow(iframe);

    // Every bare wildcard, dotless prefix wildcard, and wire/host topic MUST be rejected with 0 subscribe calls
    const blockedTopics = [
      'w*',
      'wi*',
      'wir*',
      'wire*',
      'wire',
      'wire.*',
      'wire.session_event',
      'a*',
      'h*',
      'host*',
      'host',
      'host.*',
      'host.plugin.activated',
      '*',
    ];
    for (let i = 0; i < blockedTopics.length; i += 1) {
      await dispatchSdkReq(fakeWin, `blk-${i}`, 'events.subscribe', { topic: blockedTopics[i] });
    }
    expect(subscribeSpy).not.toHaveBeenCalled();
    for (let i = 0; i < blockedTopics.length; i += 1) {
      expect(mockPostMessage).toHaveBeenCalledWith(
        expect.objectContaining({ id: `blk-${i}`, error: expect.stringMatching(/Disallowed/i) }),
        '*',
      );
    }

    // Valid dot-delimited namespace wildcard IS allowed
    await dispatchSdkReq(fakeWin, 'sub-ns', 'events.subscribe', {
      topic: 'demo.*',
      subscriptionId: 'ns-1',
    });
    expect(mockPostMessage).toHaveBeenCalledWith(
      {
        type: 'agistack:sdk:response',
        id: 'sub-ns',
        result: { subscriptionId: 'ns-1', topic: 'demo.*' },
      },
      '*',
    );

    // Duplicate subscriptionId rejected
    await dispatchSdkReq(fakeWin, 'sub-dup', 'events.subscribe', {
      topic: 'demo.ping',
      subscriptionId: 'ns-1',
    });
    expect(mockPostMessage).toHaveBeenCalledWith(
      expect.objectContaining({ id: 'sub-dup', error: expect.stringMatching(/Duplicate/i) }),
      '*',
    );

    // Defense-in-depth: restricted wire.* / host.* frames emitted on any callback are dropped silently
    mockPostMessage.mockClear();
    const wireFrame = makeFrame('wire.session_event', { secret: 'nope' });
    const hostFrame = makeFrame('host.plugin.activated', { plugin: 'secret' });
    const okFrame = makeFrame('demo.ping', { hello: 'sandbox' });
    act(() => {
      for (const cb of listeners.get('demo.*') ?? []) {
        cb(wireFrame);
        cb(hostFrame);
        cb(okFrame);
      }
    });
    expect(mockPostMessage).toHaveBeenCalledTimes(1);
    expect(mockPostMessage).toHaveBeenCalledWith(
      {
        type: 'agistack:sdk:event',
        subscriptionId: 'ns-1',
        topic: 'demo.ping',
        event: okFrame,
      },
      '*',
    );

    // Toggling Host theme pushes host-context WITHOUT disposing the active subscription
    act(() => {
      themeRuntime.setPreference('dark');
    });
    expect(disposers[0]).not.toHaveBeenCalled();

    // Explicit unsubscribe stops delivery and calls disposer
    await dispatchSdkReq(fakeWin, 'unsub-1', 'events.unsubscribe', { subscriptionId: 'ns-1' });
    expect(disposers[0]).toHaveBeenCalledTimes(1);
    expect(mockPostMessage).toHaveBeenCalledWith(
      {
        type: 'agistack:sdk:response',
        id: 'unsub-1',
        result: { unsubscribed: true, subscriptionId: 'ns-1' },
      },
      '*',
    );

    // events.unsubscribe({ all: true }) clears all active subs and replies { unsubscribed: true, cleared: 3 }
    const startIdxAll = disposers.length;
    await dispatchSdkReq(fakeWin, 'all-1', 'events.subscribe', { topic: 'demo.a' });
    await dispatchSdkReq(fakeWin, 'all-2', 'events.subscribe', { topic: 'demo.b' });
    await dispatchSdkReq(fakeWin, 'all-3', 'events.subscribe', { topic: 'demo.c' });
    await dispatchSdkReq(fakeWin, 'unsub-all', 'events.unsubscribe', { all: true });
    expect(mockPostMessage).toHaveBeenCalledWith(
      {
        type: 'agistack:sdk:response',
        id: 'unsub-all',
        result: { unsubscribed: true, cleared: 3 },
      },
      '*',
    );
    for (let i = startIdxAll; i < startIdxAll + 3; i += 1) {
      expect(disposers[i]).toHaveBeenCalledTimes(1);
    }

    // Enforce max 16 concurrent subscriptions
    const capStartIdx = disposers.length;
    for (let i = 1; i <= 16; i += 1) {
      await dispatchSdkReq(fakeWin, `cap-${i}`, 'events.subscribe', { topic: `demo.t${i}` });
    }
    await dispatchSdkReq(fakeWin, 'cap-17', 'events.subscribe', { topic: 'demo.t17' });
    expect(mockPostMessage).toHaveBeenCalledWith(
      expect.objectContaining({
        id: 'cap-17',
        error: expect.stringMatching(/Maximum iframe event subscriptions \(16\) exceeded/i),
      }),
      '*',
    );

    // 1. Teardown on iframe onLoad
    fireEvent.load(iframe);
    for (let i = capStartIdx; i < disposers.length; i += 1) {
      expect(disposers[i]).toHaveBeenCalledTimes(1);
    }

    // 2. Teardown on assetUrl prop change (also mounts fresh iframe element via key)
    await dispatchSdkReq(fakeWin, 'asset-sub', 'events.subscribe', { topic: 'demo.asset' });
    const assetDisposer = disposers[disposers.length - 1];
    const iframeBeforeAssetChange = iframe;
    expect(assetDisposer).not.toHaveBeenCalled();

    rerender(
      <SandboxIframeHost
        pluginId="demo.sandbox"
        title="Live Events"
        assetUrl="/api/v1/plugins/demo.sandbox/assets/ui/v2.html"
        sdk={sdk}
      />,
    );
    expect(assetDisposer).toHaveBeenCalledTimes(1);
    iframe = container.querySelector('iframe') as HTMLIFrameElement;
    expect(iframe).not.toBe(iframeBeforeAssetChange);
    ({ win: fakeWin, postMessage: mockPostMessage } = attachFakeWindow(iframe));

    // 3. Teardown on pluginId prop change
    await dispatchSdkReq(fakeWin, 'plugin-sub', 'events.subscribe', { topic: 'demo.plugin' });
    const pluginDisposer = disposers[disposers.length - 1];
    const iframeBeforePluginChange = iframe;
    expect(pluginDisposer).not.toHaveBeenCalled();

    const { sdk: sdkB, disposers: disposersB } = makeMockSdk('demo.other');
    rerender(
      <SandboxIframeHost
        pluginId="demo.other"
        title="Other Plugin"
        assetUrl="/api/v1/plugins/demo.other/assets/ui/index.html"
        sdk={sdkB}
      />,
    );
    expect(pluginDisposer).toHaveBeenCalledTimes(1);
    iframe = container.querySelector('iframe') as HTMLIFrameElement;
    expect(iframe).not.toBe(iframeBeforePluginChange);
    ({ win: fakeWin } = attachFakeWindow(iframe));

    // 4. Teardown on unmount
    await dispatchSdkReq(fakeWin, 'final-sub', 'events.subscribe', { topic: 'demo.final' });
    expect(disposersB).toHaveLength(1);
    expect(disposersB[0]).not.toHaveBeenCalled();
    unmount();
    expect(disposersB[0]).toHaveBeenCalledTimes(1);
  });

  it('drops stale in-flight async RPC replies across same-plugin onLoad and across plugin.a -> plugin.b switch', async () => {
    // Part A: Same-plugin slow routes.fetch resolved after onLoad must NOT reply
    let resolveSlowFetch!: (val: unknown) => void;
    const { sdk: sdkA, fetchSpy: fetchSpyA, settingsGetSpy: settingsGetSpyA } = makeMockSdk(
      'plugin.a',
    );
    fetchSpyA.mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          resolveSlowFetch = resolve;
        }),
    );

    const { container, rerender } = render(
      <SandboxIframeHost
        pluginId="plugin.a"
        title="Plugin A"
        assetUrl="/api/v1/plugins/plugin.a/assets/ui/index.html"
        sdk={sdkA}
      />,
    );

    const iframeA = container.querySelector('iframe') as HTMLIFrameElement;
    const { win: winA, postMessage: postA } = attachFakeWindow(iframeA);

    await dispatchSdkReq(winA, 'slow-fetch-1', 'routes.fetch', { path: '/slow', method: 'GET' });
    expect(fetchSpyA).toHaveBeenCalledTimes(1);

    // Same-plugin iframe reload invalidates bridgeGenerationRef before fetch resolves
    act(() => {
      fireEvent.load(iframeA);
    });
    postA.mockClear();

    await act(async () => {
      resolveSlowFetch({ stale: 'pre-reload-secret' });
      await Promise.resolve();
    });
    expect(postA).not.toHaveBeenCalled();

    // Part B: Slow settings.get resolved after plugin.a -> plugin.b switch + onLoad must NOT reply to either window
    let resolveSlowSettings!: (val: Record<string, unknown>) => void;
    settingsGetSpyA.mockImplementationOnce(
      () =>
        new Promise<Record<string, unknown>>((resolve) => {
          resolveSlowSettings = resolve;
        }),
    );

    await dispatchSdkReq(winA, 'slow-settings-1', 'settings.get');
    expect(settingsGetSpyA).toHaveBeenCalledTimes(1);

    const { sdk: sdkB } = makeMockSdk('plugin.b');
    rerender(
      <SandboxIframeHost
        pluginId="plugin.b"
        title="Plugin B"
        assetUrl="/api/v1/plugins/plugin.b/assets/ui/index.html"
        sdk={sdkB}
      />,
    );

    const iframeB = container.querySelector('iframe') as HTMLIFrameElement;
    expect(iframeB).not.toBe(iframeA);
    const { postMessage: postB } = attachFakeWindow(iframeB);

    act(() => {
      fireEvent.load(iframeB);
    });
    postA.mockClear();
    postB.mockClear();

    await act(async () => {
      resolveSlowSettings({ plugin_a_secret: 'MUST_NOT_LEAK_TO_PLUGIN_B' });
      await Promise.resolve();
    });
    expect(postA).not.toHaveBeenCalled();
    expect(postB).not.toHaveBeenCalled();
  });

  it('rejects empty dot-segment topics on subscribe and publish while preserving valid namespaces and concrete topics', async () => {
    const { sdk, subscribeSpy, publishSpy } = makeMockSdk('demo.sandbox');
    const { container } = render(
      <SandboxIframeHost
        pluginId="demo.sandbox"
        title="Dot Segment Validation"
        assetUrl="/api/v1/plugins/demo.sandbox/assets/ui/index.html"
        sdk={sdk}
      />,
    );

    const iframe = container.querySelector('iframe') as HTMLIFrameElement;
    const { win: fakeWin, postMessage: mockPostMessage } = attachFakeWindow(iframe);

    const badSubscribeTopics = ['demo..*', 'demo.', 'demo..', 'demo..foo', 'a.b..*'];
    for (let i = 0; i < badSubscribeTopics.length; i += 1) {
      await dispatchSdkReq(fakeWin, `bad-sub-${i}`, 'events.subscribe', {
        topic: badSubscribeTopics[i],
      });
    }
    expect(subscribeSpy).not.toHaveBeenCalled();
    for (let i = 0; i < badSubscribeTopics.length; i += 1) {
      expect(mockPostMessage).toHaveBeenCalledWith(
        expect.objectContaining({
          id: `bad-sub-${i}`,
          error: expect.stringMatching(/Invalid empty topic segment/i),
        }),
        '*',
      );
    }

    const badPublishTopics = ['demo.', 'demo..', 'demo..foo'];
    for (let i = 0; i < badPublishTopics.length; i += 1) {
      await dispatchSdkReq(fakeWin, `bad-pub-${i}`, 'events.publish', {
        topic: badPublishTopics[i],
        payload: { ok: false },
      });
    }
    expect(publishSpy).not.toHaveBeenCalled();
    for (let i = 0; i < badPublishTopics.length; i += 1) {
      expect(mockPostMessage).toHaveBeenCalledWith(
        expect.objectContaining({
          id: `bad-pub-${i}`,
          error: expect.stringMatching(/Invalid empty topic segment/i),
        }),
        '*',
      );
    }

    // Valid dot-delimited namespace wildcards and concrete topics continue to succeed
    await dispatchSdkReq(fakeWin, 'ok-sub-1', 'events.subscribe', {
      topic: 'demo.*',
      subscriptionId: 'valid-demo',
    });
    await dispatchSdkReq(fakeWin, 'ok-sub-2', 'events.subscribe', {
      topic: 'a.b.*',
      subscriptionId: 'valid-ab',
    });
    expect(subscribeSpy).toHaveBeenCalledTimes(2);
    expect(mockPostMessage).toHaveBeenCalledWith(
      {
        type: 'agistack:sdk:response',
        id: 'ok-sub-1',
        result: { subscriptionId: 'valid-demo', topic: 'demo.*' },
      },
      '*',
    );
    expect(mockPostMessage).toHaveBeenCalledWith(
      {
        type: 'agistack:sdk:response',
        id: 'ok-sub-2',
        result: { subscriptionId: 'valid-ab', topic: 'a.b.*' },
      },
      '*',
    );

    await dispatchSdkReq(fakeWin, 'ok-pub-1', 'events.publish', {
      topic: 'demo.ping',
      payload: { ping: 1 },
    });
    await dispatchSdkReq(fakeWin, 'ok-pub-2', 'events.publish', {
      topic: 'plan.updated',
      payload: { version: 2 },
    });
    expect(publishSpy).toHaveBeenCalledTimes(2);
    expect(publishSpy).toHaveBeenNthCalledWith(1, 'demo.ping', { ping: 1 });
    expect(publishSpy).toHaveBeenNthCalledWith(2, 'plan.updated', { version: 2 });
  });

  it('drops empty and whitespace-padded restricted frames and isolates reused subscriptionIds with a no-op SDK disposer', async () => {
    const capturedListeners: Array<(frame: EventStreamFrameDto) => void> = [];
    const noopDisposers: ReturnType<typeof vi.fn>[] = [];
    const customSubscribe = vi.fn(
      (_topic: string, listener: (frame: EventStreamFrameDto) => void) => {
        capturedListeners.push(listener);
        const noopDispose = vi.fn();
        noopDisposers.push(noopDispose);
        return noopDispose;
      },
    );
    const { sdk, publishSpy } = makeMockSdk('demo.sandbox');
    const customSdk: PluginUiSdk = {
      ...sdk,
      events: {
        publish: publishSpy,
        subscribe: customSubscribe,
      },
    };

    const { container } = render(
      <SandboxIframeHost
        pluginId="demo.sandbox"
        title="Forwarding & Reuse Guard"
        assetUrl="/api/v1/plugins/demo.sandbox/assets/ui/index.html"
        sdk={customSdk}
      />,
    );

    const iframe = container.querySelector('iframe') as HTMLIFrameElement;
    const { win: fakeWin, postMessage: mockPostMessage } = attachFakeWindow(iframe);

    await dispatchSdkReq(fakeWin, 'sub-1', 'events.subscribe', {
      topic: 'demo.*',
      subscriptionId: 'sub-reuse',
    });
    expect(capturedListeners).toHaveLength(1);

    // Direct forwarding callback must drop empty, whitespace-only, and whitespace-padded restricted frames
    mockPostMessage.mockClear();
    const okFrame = makeFrame('demo.ok', { delivered: true });
    act(() => {
      capturedListeners[0](makeFrame(''));
      capturedListeners[0](makeFrame('   '));
      capturedListeners[0](makeFrame(' wire.session_event', { secret: 'space-wire' }));
      capturedListeners[0](makeFrame('\thost.plugin.activated', { secret: 'tab-host' }));
      capturedListeners[0](null as unknown as EventStreamFrameDto);
      capturedListeners[0]({
        ...makeFrame('demo.missing'),
        topic: undefined as unknown as string,
      });
      capturedListeners[0](okFrame);
    });
    expect(mockPostMessage).toHaveBeenCalledTimes(1);
    expect(mockPostMessage).toHaveBeenCalledWith(
      {
        type: 'agistack:sdk:event',
        subscriptionId: 'sub-reuse',
        topic: 'demo.ok',
        event: okFrame,
      },
      '*',
    );

    // Unsubscribe all with a no-op SDK disposer, then reuse the exact same subscriptionId
    await dispatchSdkReq(fakeWin, 'unsub-all', 'events.unsubscribe', { all: true });
    expect(noopDisposers[0]).toHaveBeenCalledTimes(1);
    expect(mockPostMessage).toHaveBeenCalledWith(
      {
        type: 'agistack:sdk:response',
        id: 'unsub-all',
        result: { unsubscribed: true, cleared: 1 },
      },
      '*',
    );

    await dispatchSdkReq(fakeWin, 'sub-2', 'events.subscribe', {
      topic: 'demo.*',
      subscriptionId: 'sub-reuse',
    });
    expect(capturedListeners).toHaveLength(2);

    // Disposed prior listener MUST NOT leak into the reused subscriptionId
    mockPostMessage.mockClear();
    const freshFrame = makeFrame('demo.fresh', { generation: 2 });
    act(() => {
      capturedListeners[0](makeFrame('demo.leaked_from_first', { stale: true }));
    });
    expect(mockPostMessage).not.toHaveBeenCalled();

    act(() => {
      capturedListeners[1](freshFrame);
    });
    expect(mockPostMessage).toHaveBeenCalledTimes(1);
    expect(mockPostMessage).toHaveBeenCalledWith(
      {
        type: 'agistack:sdk:event',
        subscriptionId: 'sub-reuse',
        topic: 'demo.fresh',
        event: freshFrame,
      },
      '*',
    );

    // Single subscriptionId unsubscribe with a no-op SDK disposer also isolates reused subscriptionId
    await dispatchSdkReq(fakeWin, 'unsub-single', 'events.unsubscribe', {
      subscriptionId: 'sub-reuse',
    });
    expect(noopDisposers[1]).toHaveBeenCalledTimes(1);

    await dispatchSdkReq(fakeWin, 'sub-3', 'events.subscribe', {
      topic: 'demo.*',
      subscriptionId: 'sub-reuse',
    });
    expect(capturedListeners).toHaveLength(3);

    mockPostMessage.mockClear();
    const thirdFrame = makeFrame('demo.third', { generation: 3 });
    act(() => {
      capturedListeners[1](makeFrame('demo.leaked_from_second', { stale: true }));
    });
    expect(mockPostMessage).not.toHaveBeenCalled();

    act(() => {
      capturedListeners[2](thirdFrame);
    });
    expect(mockPostMessage).toHaveBeenCalledTimes(1);
    expect(mockPostMessage).toHaveBeenCalledWith(
      {
        type: 'agistack:sdk:event',
        subscriptionId: 'sub-reuse',
        topic: 'demo.third',
        event: thirdFrame,
      },
      '*',
    );
  });
});
