import { describe, expect, it, vi } from 'vitest';

import {
  connectPage,
  type PageBridge,
} from '../../../../agi-stack/packages/plugin-slots/src/richPageBridge';
import type {
  PageTarget,
  RichPage,
} from '../../../../agi-stack/packages/plugin-slots/src/richPage';
import { PageChatSocket } from '../../../../plugins/business/agent/ui/page-adapter/chat/pageChatSocket';
import { subscribePageEvent } from '../../../../sdk/memstack-plugin-sdk/src/page/core/events';

describe.each<PageTarget>(['web', 'desktop-renderer'])(
  'signed page notifications on %s',
  (target) => {
    it('admits the signed source and event and stops delivery on cancellation and retirement', async () => {
      const page: RichPage = {
        schema: 'memstack.rich-page/1',
        id: 'activity',
        title: 'Activity',
        routes: ['/'],
        target,
        commands: ['watch'],
        event_subscriptions: { watch: ['activity.updated'] },
        release_digest: 'release',
        device_tools: [],
        entry: { path: 'page.js', digest: 'asset', bytes_base64: '' },
      };
      const port = {
        postMessage: vi.fn(),
        close: vi.fn(),
        onmessage: null,
      } as unknown as MessagePort;
      const frames = vi.mocked(port.postMessage);
      const retire = new Set<() => void>();
      const streams: { signal: AbortSignal; emit: (value: unknown) => void }[] = [];
      const bridge: PageBridge = {
        scope: { tenantId: 't', projectId: 'p' },
        target,
        pathname: '/',
        locale: 'en',
        status: vi.fn(),
        navigate: vi.fn(),
        supportsEventStream: true,
        onRetire: (listener) => {
          retire.add(listener);
          return () => {
            retire.delete(listener);
          };
        },
        invoke: vi.fn(async (_name, _payload, signal, progress) => {
          if (!progress) throw new Error('missing stream');
          streams.push({ signal, emit: progress });
          await new Promise((resolve) => signal.addEventListener('abort', resolve, { once: true }));
        }),
      };
      const disconnect = connectPage(port, page, bridge);
      const request = (id: string, method: string, event = 'activity.updated') =>
        port.onmessage?.(
          new MessageEvent('message', { data: { id, method, name: 'watch', event } })
        );
      try {
        expect(frames.mock.calls[0]?.[0].capabilities).toContain('project-events');
        request('other', 'subscribeEvent', 'undeclared');
        port.onmessage?.(
          new MessageEvent('message', {
            data: {
              id: 'bypass',
              method: 'invoke',
              name: 'watch',
              payload: { action: 'subscribe_event', event: 'activity.updated' },
              stream: true,
            },
          })
        );
        expect(streams).toHaveLength(0);
        request('one', 'subscribeEvent');
        expect(bridge.invoke).toHaveBeenCalledWith(
          'watch',
          { action: 'subscribe_event', event: 'activity.updated' },
          streams[0]!.signal,
          expect.any(Function)
        );
        streams[0]!.emit('live');
        expect(frames).toHaveBeenCalledWith({ id: 'one', type: 'event', value: 'live' });
        request('one', 'cancel');
        streams[0]!.emit('late');
        expect(streams[0]!.signal.aborted).toBe(true);
        request('two', 'subscribeEvent');
        for (const cancel of retire) cancel();
        streams[1]!.emit('late');
        expect(streams[1]!.signal.aborted).toBe(true);
        expect(frames.mock.calls.some(([frame]) => frame.value === 'late')).toBe(false);
        await vi.waitFor(() => expect(retire.size).toBe(0));
      } finally {
        disconnect();
      }
    });
  }
);

it('the page SDK delivers only a scoped notification for the selected event', async () => {
  const signal = new AbortController();
  const onEvent = vi.fn();
  const valid = {
    type: 'package.event',
    event: 'example.done',
    payload: { count: 1 },
    tenant_id: 't',
    project_id: 'p',
    plugin_id: 'notes',
    release_digest: 'release',
  };
  const original = Object.getOwnPropertyDescriptor(window, 'memstack');
  Object.defineProperty(window, 'memstack', {
    configurable: true,
    value: {
      subscribeEvent: async (
        _command: string,
        _event: string,
        options: { onEvent(v: unknown): void }
      ) => {
        options.onEvent({ ...valid, project_id: undefined });
        options.onEvent({ ...valid, event: 'other' });
        options.onEvent(valid);
        signal.abort();
        options.onEvent(valid);
      },
    },
  });
  try {
    await subscribePageEvent('watch', 'example.done', { signal: signal.signal, onEvent });
    expect(onEvent.mock.calls).toEqual([[valid]]);
  } finally {
    if (original) Object.defineProperty(window, 'memstack', original);
    else Reflect.deleteProperty(window, 'memstack');
  }
});

it('refreshes the snapshot on reconnect and stops when the release is retired', async () => {
  vi.useFakeTimers();
  const original = Object.getOwnPropertyDescriptor(window, 'memstack');
  const onReady = vi.fn();
  const signal = new AbortController().signal;
  const temporary = Object.assign(new Error('Offline'), { code: 'package_transport_unavailable' });
  const retired = Object.assign(new Error('Release retired'), {
    code: 'page_release_retired',
    status: 403,
  });
  const subscribeEvent = vi
    .fn()
    .mockImplementationOnce(async (_name, _event, opts) => {
      opts.onEvent({ type: 'package.event.ready', event: 'updated' });
      throw temporary;
    })
    .mockImplementationOnce(async (_name, _event, opts) => {
      opts.onEvent({ type: 'package.event.ready', event: 'updated' });
      throw retired;
    });
  Object.defineProperty(window, 'memstack', { configurable: true, value: { subscribeEvent } });
  try {
    const result = expect(
      subscribePageEvent('watch', 'updated', { signal, onEvent: vi.fn(), onReady })
    ).rejects.toBe(retired);
    await vi.runAllTimersAsync();
    await result;
    expect(subscribeEvent).toHaveBeenCalledTimes(2);
    expect(onReady).toHaveBeenCalledTimes(2);
  } finally {
    if (original) Object.defineProperty(window, 'memstack', original);
    else Reflect.deleteProperty(window, 'memstack');
    vi.useRealTimers();
  }
});

it('cancels a notification while waiting to reconnect', async () => {
  vi.useFakeTimers();
  const original = Object.getOwnPropertyDescriptor(window, 'memstack');
  const controller = new AbortController();
  const subscribeEvent = vi
    .fn()
    .mockRejectedValue(
      Object.assign(new Error('Down'), { code: 'runtime_unavailable', status: 503 })
    );
  Object.defineProperty(window, 'memstack', { configurable: true, value: { subscribeEvent } });
  try {
    const result = expect(
      subscribePageEvent('watch', 'updated', {
        signal: controller.signal,
        onEvent: vi.fn(),
      })
    ).rejects.toMatchObject({ name: 'AbortError' });
    await vi.advanceTimersByTimeAsync(1);
    controller.abort();
    await vi.runAllTimersAsync();
    await result;
    expect(subscribeEvent).toHaveBeenCalledTimes(1);
  } finally {
    if (original) Object.defineProperty(window, 'memstack', original);
    else Reflect.deleteProperty(window, 'memstack');
    vi.useRealTimers();
  }
});

it('resumes only interrupted conversation reads at the last delivered cursor', async () => {
  vi.useFakeTimers();
  const invoke = vi
    .fn()
    .mockImplementationOnce(async (_name, _payload, options) => {
      options.onEvent({ type: 'thought', event_time_us: 18, event_counter: 7 });
      throw Object.assign(new Error('Network unreachable'), {
        code: 'package_transport_unavailable',
      });
    })
    .mockResolvedValue({ status: 'complete' });
  const original = Object.getOwnPropertyDescriptor(window, 'memstack');
  const hello = {
    type: 'hello',
    protocol: 'memstack.page.handshake/1',
    versions: [1],
    capabilities: ['invoke'],
    mountId: 'mount',
    generation: 'generation',
  };
  Object.defineProperty(window, 'memstack', {
    configurable: true,
    value: {
      handshake: hello,
      hasCapability: (name: string) => name === 'invoke',
      invoke,
    },
  });
  const socket = new PageChatSocket();
  try {
    await socket.connect();
    socket.send({ type: 'subscribe', conversation_id: 'c', from_time_us: 10, from_counter: 2 });
    await vi.runAllTimersAsync();
    expect(invoke.mock.calls.map((call) => call[1])).toEqual([
      { action: 'subscribe', conversation_id: 'c', from_time_us: 10, from_counter: 2 },
      { action: 'subscribe', conversation_id: 'c', from_time_us: 18, from_counter: 7 },
    ]);
  } finally {
    await socket.disconnect();
    if (original) Object.defineProperty(window, 'memstack', original);
    else Reflect.deleteProperty(window, 'memstack');
    vi.useRealTimers();
  }
});

it.each([
  [false, 'p', ['watch']],
  [true, null, ['watch']],
  [true, 'p', ['other']],
] as const)(
  'advertises project events only for an authorized command on a streaming project host',
  (streaming, projectId, commands) => {
    const page: RichPage = {
      schema: 'memstack.rich-page/1',
      id: 'page',
      title: 'Page',
      target: 'web',
      routes: ['/'],
      commands,
      event_subscriptions: { watch: ['notes.saved'] },
      release_digest: 'release',
      device_tools: [],
      entry: { path: 'page.js', digest: 'asset', bytes_base64: '' },
    };
    const port = {
      postMessage: vi.fn(),
      close: vi.fn(),
      onmessage: null,
    } as unknown as MessagePort;
    const bridge: PageBridge = {
      scope: { tenantId: 't', projectId },
      target: 'web',
      pathname: '/',
      locale: 'en',
      status: vi.fn(),
      navigate: vi.fn(),
      supportsEventStream: streaming,
      invoke: vi.fn(),
    };
    const close = connectPage(port, page, bridge);
    try {
      expect(vi.mocked(port.postMessage).mock.calls[0]?.[0].capabilities).not.toContain(
        'project-events'
      );
      port.onmessage?.(
        new MessageEvent('message', {
          data: { id: 'no', name: 'watch', method: 'subscribeEvent', event: 'notes.saved' },
        })
      );
      expect(bridge.invoke).not.toHaveBeenCalled();
    } finally {
      close();
    }
  }
);
