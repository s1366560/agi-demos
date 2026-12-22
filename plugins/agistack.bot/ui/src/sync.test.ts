import '@testing-library/jest-dom/vitest';
import { act, renderHook, waitFor } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';

import { createTestUiSdk } from '@agistack/plugin-testkit/ui';
import { combine, draftBot, useBotClient } from './client';
import { message, task } from './fixtures';
import { useTimeline } from './timeline';
import { useOutbox } from './useOutbox';

import type { BotSnapshot } from '@agistack/bot-contracts/generated/BotSnapshot';

const snapshot: BotSnapshot = {
  revision: 1, bots: [{...draftBot(), id:'host'}], rooms: [], messages: [], tasks: [],
};

function clientWith(load: (path: string) => Promise<BotSnapshot>) {
  const { sdk } = createTestUiSdk('agistack.bot');
  const fetch = vi.spyOn(sdk.routes, 'fetch').mockImplementation(load);
  const result = renderHook(() => useBotClient(sdk));
  return {...result, fetch};
}

describe('scoped Bot synchronization', () => {
  it('drains negotiated pages, keeps configuration on idle responses and releases the synchronization hint only at the tail', async () => {
    let finish!: (response: BotSnapshot) => void;
    const tail = new Promise<BotSnapshot>(resolve => { finish = resolve; });
    const client = clientWith(async path => {
      if (path === '/snapshot') return snapshot;
      const query = new URL(path, 'http://local').searchParams;
      const after = Number(query.get('after'));
      if (after === 1) return {...snapshot, revision:2, has_more:true, messages:[message]};
      if (after === 2) return tail;
      return {...snapshot, bots:[], revision:3, has_more:false};
    });
    await waitFor(() => expect(client.result.current.data).toEqual(snapshot));
    await act(async () => { void client.result.current.refresh(); });
    expect(client.fetch.mock.calls[1][0]).toContain('page=1');
    expect(client.fetch.mock.calls[2][0]).toContain('after=2');
    expect(client.result.current.syncing).toBe(true);
    await act(async () => finish({...snapshot, revision:3, has_more:false, tasks:[task({state:'completed'})]}));
    expect(client.result.current.syncing).toBe(false);
    await act(async () => client.result.current.refresh());
    expect(client.result.current.data?.bots).toEqual(snapshot.bots);
    expect(client.result.current.data?.messages).toEqual([message]);
    expect(client.result.current.data?.tasks[0].state).toBe('completed');
    client.unmount();
  });

  it('yields between four-page batches and polls only after the final cursor', async () => {
    const client = clientWith(async path => {
      if (path === '/snapshot') return snapshot;
      const after = Number(new URL(path,'http://local').searchParams.get('after'));
      return {...snapshot,revision:after + 1,has_more:after<6};
    });
    await waitFor(() => expect(client.result.current.data).toEqual(snapshot));
    vi.useFakeTimers();
    try {
      await act(async () => client.result.current.refresh());
      expect(client.result.current.data?.revision).toBe(5);
      expect(client.result.current.syncing).toBe(true);
      await act(async () => vi.advanceTimersByTimeAsync(0));
      expect(client.result.current.data?.revision).toBe(7);
      expect(client.result.current.syncing).toBe(false);
      expect(client.fetch.mock.calls[5][0]).toContain('wait_ms=0');
      await act(async () => vi.advanceTimersByTimeAsync(150));
      expect(client.fetch.mock.calls[7][0]).toContain('wait_ms=5000');
    } finally {
      client.unmount();
      vi.useRealTimers();
    }
  });

  it('drops a late page after permission loss even if the transport ignored abort', async () => {
    let finish!: (response: BotSnapshot) => void;
    let calls=0;
    const client = clientWith(async path => {
      if (path === '/snapshot') return snapshot;
      if (++calls === 1) return new Promise<BotSnapshot>(resolve => { finish=resolve; });
      throw Object.assign(new Error('Revoked'), {status:403});
    });
    await waitFor(() => expect(client.result.current.data).toEqual(snapshot));
    await act(async () => { void client.result.current.refresh(); });
    await act(async () => client.result.current.refresh());
    await act(async () => finish({...snapshot, revision:8}));
    expect(client.result.current.data).toBeNull();
    expect(client.result.current.offline).toBe('permission');
    client.unmount();
  });

  it('bounds completed work without losing active siblings or regressing a task revision', () => {
    const base = {...snapshot, tasks:[
      task({revision:9, state:'waiting_approval'}),
      task({task_id:'review', parent_task_id:'task', revision:2, state:'completed'}),
      task({task_id:'unknown', root_task_id:'unknown', state:'unknown'}),
    ]};
    const closed = Array.from({length:1000}, (_,i) => task({
      task_id:String(i), root_task_id:String(i), revision:i+10, state:'completed',
    }));
    const messages = closed.map(({task_id},i) => ({...message,task_id,root_task_id:task_id,message_id:task_id,seq:i+10}));
    const result = combine(base, {...snapshot,revision:1010,tasks:[...closed,task({revision:4})],messages});
    expect(result.tasks.find(t => t.task_id==='task')?.state).toBe('waiting_approval');
    expect(result.tasks.map(t => t.task_id)).toEqual(expect.arrayContaining(['review','unknown','999']));
    expect(result.tasks.length).toBeLessThan(400);
    expect(result.messages.length).toBeLessThanOrEqual(512);
    expect(result.messages.at(-1)?.message_id).toBe('999');
  });
});

it('bounds ordinary history pages and can reload the tail after reading older messages', async () => {
  const pages=vi.fn(async (_query:string,before = 701) => Array.from({length:50},(_,i) => {
    const seq=before-50+i;
    return {...message,seq,message_id:String(seq)};
  }));
  const live = [{...message,seq:700,message_id:'700'}];
  const view=renderHook(() => useTimeline(live,pages,'/history?conversation_id=bot%3Ahost'));
  await waitFor(() => expect(view.result.current.more).toBe(true));
  for (let i=0;i<11;i++) await act(async () => view.result.current.fetchOlder());
  expect(view.result.current.messages[0].seq).toBe(101);
  expect(view.result.current.messages.length).toBeLessThanOrEqual(300);
  await act(async () => view.result.current.reloadLatest());
  expect(view.result.current.messages.at(-1)?.seq).toBe(700);
  expect(view.result.current.messages[0].seq).toBe(651);
  view.unmount();
});

it('preserves a visible reader anchor across a long burst of updates', async () => {
  const entries = (start:number, length:number) => Array.from({length},(_,i) => ({
    ...message, seq:start+i, message_id:String(start+i),
  }));
  const page = vi.fn(async () => entries(1,50));
  const view = renderHook((live) => useTimeline(live,page,'/history?conversation_id=bot%3Ahost'),
    {initialProps:entries(1,50)});
  await waitFor(() => expect(view.result.current.loading).toBe(false));
  view.result.current.anchor.current = '13';
  view.rerender(entries(501,400));
  expect(view.result.current.archived).toBe(true);
  expect(view.result.current.messages.some(row => row.message_id === '13')).toBe(true);
  page.mockResolvedValueOnce(entries(851,50));
  await act(async () => view.result.current.reloadLatest());
  expect(view.result.current.archived).toBe(false);
  expect(view.result.current.messages.at(-1)?.seq).toBe(900);
  view.unmount();
});

it('streams incremental snapshots via routes.eventSource without polling /events', async () => {
  const fetch = vi.fn(async (path: string) => {
    if (path === '/snapshot') {
      return { revision: 1, bots: [], rooms: [], tasks: [], messages: [{ ...message, seq: 1, message_id: 'm1' }] };
    }
    throw new Error('Unexpected poll: ' + path);
  });
  let pushFrame: ((value: unknown) => void) | undefined;
  const eventSource = vi.fn(function (path: string, opts?: { signal?: AbortSignal; lastEventId?: string }) {
    expect(path).toBe('/stream?after=1');
    expect(opts?.lastEventId).toBe('1');
    return {
      async *[Symbol.asyncIterator]() {
        const frame = await new Promise<unknown>((resolve) => {
          pushFrame = resolve;
        });
        yield frame;
        await new Promise(() => {});
      },
    };
  });
  const sdk = { routes: { fetch, eventSource } } as unknown as Parameters<typeof useBotClient>[0];
  const view = renderHook(() => useBotClient(sdk));
  await waitFor(() => expect(view.result.current.data?.revision).toBe(1));
  await waitFor(() => expect(eventSource).toHaveBeenCalledTimes(1));
  await act(async () => {
    pushFrame?.({
      revision: 2,
      bots: [],
      rooms: [],
      tasks: [],
      messages: [{ ...message, seq: 2, message_id: 'm2' }],
    });
  });
  await waitFor(() => expect(view.result.current.data?.revision).toBe(2));
  expect(view.result.current.data?.messages.map((m) => m.message_id)).toEqual(['m1', 'm2']);
  expect(fetch).toHaveBeenCalledTimes(1);
  view.unmount();
});

it('triggers memoryUpdatedAt on incoming SSE Memory updated progress envelopes without firing on initial snapshot', async () => {
  const historicalMemoryNotice = {
    ...message,
    seq: 1,
    message_id: 'mem-old',
    type: 'task.progress' as const,
    visible: false,
    audience: 'activity' as const,
    payload: { progress_code: 'memory_updated', text: 'Memory updated', objective: '', deliverables: [] },
  };
  const fetch = vi.fn(async (path: string) => {
    if (path === '/snapshot') {
      return { revision: 1, bots: [], rooms: [], tasks: [], messages: [historicalMemoryNotice] };
    }
    throw new Error('Unexpected poll: ' + path);
  });
  let pushFrame: ((value: unknown) => void) | undefined;
  const eventSource = vi.fn(function () {
    return {
      async *[Symbol.asyncIterator]() {
        const frame = await new Promise<unknown>((resolve) => {
          pushFrame = resolve;
        });
        yield frame;
        await new Promise(() => {});
      },
    };
  });
  const sdk = { routes: { fetch, eventSource } } as unknown as Parameters<typeof useBotClient>[0];
  const view = renderHook(() => useBotClient(sdk));
  await waitFor(() => expect(view.result.current.data?.revision).toBe(1));
  expect(view.result.current.memoryUpdatedAt).toBe(0);

  await waitFor(() => expect(eventSource).toHaveBeenCalledTimes(1));
  await act(async () => {
    pushFrame?.({
      revision: 2,
      bots: [],
      rooms: [],
      tasks: [],
      messages: [
        {
          ...historicalMemoryNotice,
          seq: 2,
          message_id: 'mem-new',
        },
      ],
    });
  });
  await waitFor(() => expect(view.result.current.memoryUpdatedAt).toBeGreaterThan(0));
  view.unmount();
});

it('keeps one Bot stream across tabs, polls without waiting and takes over at its own cursor', async () => {
  let busy = false;
  const request = vi.fn(async (_name: string, options: LockOptions, run: LockGrantedCallback<void>) => {
    expect(options.ifAvailable).toBe(true);
    if (busy) return run(null);
    busy = true;
    try {
      return await run({} as Lock);
    } finally {
      busy = false;
    }
  });
  const fetch = vi.fn(async (path: string) =>
    path === '/snapshot' ? snapshot : {...snapshot, revision: 2});
  const eventSource = vi.fn((_path: string, {signal}: {signal: AbortSignal}) => ({
    async *[Symbol.asyncIterator]() {
      await new Promise<void>(resolve => signal.addEventListener('abort', () => resolve(), {once: true}));
    },
  }));
  const sdk = {routes: {fetch, eventSource}} as unknown as Parameters<typeof useBotClient>[0];
  vi.useFakeTimers();
  vi.stubGlobal('navigator', {locks: {request}});
  const first = renderHook(() => useBotClient(sdk));
  const other = renderHook(() => useBotClient(sdk));
  try {
    await act(async () => vi.advanceTimersByTimeAsync(3000));
    expect(eventSource).toHaveBeenCalledTimes(1);
    expect(fetch.mock.calls.at(-1)?.[0]).toBe('/events?after=1&page=1&wait_ms=0');
    expect(other.result.current.data?.revision).toBe(2);
    first.unmount();
    await act(async () => vi.advanceTimersByTimeAsync(3000));
    expect(eventSource).toHaveBeenCalledTimes(2);
    expect(eventSource.mock.calls[1][0]).toBe('/stream?after=2');
  } finally {
    first.unmount();
    other.unmount();
    vi.unstubAllGlobals();
    vi.useRealTimers();
  }
});

it('falls back to /events long-polling when /stream returns 404', async () => {
  const fetch = vi.fn(async (path: string) => {
    if (path === '/snapshot') {
      return { revision: 1, bots: [], rooms: [], tasks: [], messages: [] };
    }
    if (path.startsWith('/events?after=1')) {
      return { revision: 2, bots: [], rooms: [], tasks: [], messages: [{ ...message, seq: 2, message_id: 'm2' }], has_more: false };
    }
    return { revision: 2, bots: [], rooms: [], tasks: [], messages: [], has_more: false };
  });
  const eventSource = vi.fn(function () {
    return {
      async *[Symbol.asyncIterator]() {
        throw Object.assign(new Error('Not Found'), { status: 404 });
      },
    };
  });
  const sdk = { routes: { fetch, eventSource } } as unknown as Parameters<typeof useBotClient>[0];
  const view = renderHook(() => useBotClient(sdk));
  await waitFor(() => expect(view.result.current.data?.revision).toBe(2));
  expect(eventSource).toHaveBeenCalledTimes(1);
  expect(fetch.mock.calls.some(([p]) => String(p).startsWith('/events?after=1'))).toBe(true);
  view.unmount();
});

it('merges saveBot and saveRoom directly without calling /snapshot while SSE /stream is active', async () => {
  const initialBot = { ...draftBot(), id: 'b1', version: 1, name: 'Alpha' };
  const updatedBot = { ...initialBot, version: 2, name: 'Alpha Updated' };
  const initialRoom = { id: 'r1', name: 'Room One', host_id: 'b1', members: ['b1'], version: 1, archived: false };
  const updatedRoom = { ...initialRoom, version: 2, name: 'Room Renamed' };
  const fetch = vi.fn(async (path: string) => {
    if (path === '/snapshot') {
      return { revision: 1, bots: [initialBot], rooms: [initialRoom], tasks: [], messages: [] };
    }
    if (path === '/bots') return updatedBot;
    if (path === '/rooms') return updatedRoom;
    throw new Error('Unexpected fetch: ' + path);
  });
  const eventSource = vi.fn((_path: string, { signal }: { signal?: AbortSignal }) => ({
    async *[Symbol.asyncIterator]() {
      await new Promise<void>(resolve => signal?.addEventListener('abort', () => resolve(), { once: true }));
    },
  }));
  const { sdk } = createTestUiSdk('agistack.bot', { scope: { locale: 'en' } });
  sdk.routes.fetch = fetch as unknown as typeof sdk.routes.fetch;
  sdk.routes.eventSource = eventSource as unknown as typeof sdk.routes.eventSource;
  const view = renderHook(() => useBotClient(sdk));
  await waitFor(() => expect(view.result.current.data?.revision).toBe(1));
  await waitFor(() => expect(eventSource).toHaveBeenCalledTimes(1));

  await act(async () => {
    await view.result.current.saveBot(initialBot);
  });
  expect(view.result.current.data?.bots[0]).toEqual(updatedBot);

  await act(async () => {
    await view.result.current.saveRoom(initialRoom);
  });
  expect(view.result.current.data?.rooms[0]).toEqual(updatedRoom);

  const snapshotCalls = fetch.mock.calls.filter(([path]) => path === '/snapshot');
  expect(snapshotCalls).toHaveLength(1);
  expect(eventSource).toHaveBeenCalledTimes(1);
  view.unmount();
});

it('uses sdk.scope locale instead of document.documentElement.lang for control and outbox errors', async () => {
  const prevLang = document.documentElement.lang;
  document.documentElement.lang = 'en';
  try {
    const fetch = vi.fn(async (path: string) => {
      if (path === '/snapshot') return snapshot;
      if (path === '/control') throw Object.assign(new Error('Forbidden'), { status: 403 });
      return snapshot;
    });
    const { sdk } = createTestUiSdk('agistack.bot', { scope: { locale: 'zh-CN' }, fetch });
    const view = renderHook(() => {
      const client = useBotClient(sdk);
      const outbox = useOutbox(client, 'bot:host', client.data?.messages);
      return { client, outbox };
    });
    await waitFor(() => expect(view.result.current.client.data?.revision).toBe(1));
    await act(async () => {
      await view.result.current.client.control({ task_id: 't1', action: 'read_activity' });
    });
    expect(view.result.current.client.error).toBe('没有访问权限，请检查授权。');
    await act(async () => {
      await view.result.current.outbox.discard('missing-id');
    });
    expect(view.result.current.client.error).toBe('未能移除本机的投递记录。');
    view.unmount();
  } finally {
    document.documentElement.lang = prevLang;
  }
});
