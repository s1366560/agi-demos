import { act, cleanup, renderHook, waitFor } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import type { PendingNoticeDto } from '@/generated/PendingNoticeDto';
import type { UiAssemblyDto } from '@/generated/UiAssemblyDto';
import type { PrincipalDto } from '@/generated/PrincipalDto';
import * as http from '@/services/httpBase';
import { NotificationStore, isLocal } from './store';
import { pendingClient, refreshPendingNotifications, usePendingNotifications } from './pending';

const policy = {
  granted: false, types: ['action_required'], reasons: ['check'],
  actions: ['open_record'], pending_source: '/pending',
};
const assembly: UiAssemblyDto = {
  active_plugins: ['demo'], plugin_generations: {demo:'g1'}, sandbox_plugins: ['demo'],
  notification_policies: { demo: policy },
  views: [], commands: [], slots: [], settings_sections: [],
};
const user: PrincipalDto = {
  tenant_id: 'tenant', user_id: 'user', permissions: ['demo:read'], email: '',
  role: 'viewer', auth_method: 'local',
};
const rows: PendingNoticeDto[] = [1,2,3].map(sequence => ({
  sequence, id:'private-'+sequence, reason:'check', revision: 3,
  view_id:'demo:chat', session_id:'s', created_at_ms: 12345,
}));
function setup(projection = assembly, principal = user) {
  const store = new NotificationStore();
  const navigate = vi.fn();
  const fetch = vi.spyOn(http, 'pluginFetch');
  const lifecycle = new AbortController();
  const sdk = pendingClient(store, 'demo', 'g1', lifecycle.signal);
  const mount = () => renderHook(({a,p}) => usePendingNotifications(a,p,store,navigate),
    {initialProps: {a: projection, p: principal}});
  return { store, navigate, fetch, lifecycle, sdk, mount };
}
afterEach(() => { cleanup(); vi.restoreAllMocks(); vi.useRealTimers(); });

describe('host pending notification source', () => {
  it('keeps pending records and an in-flight scan when only ordinary notifications change', async () => {
    const { store, fetch, mount } = setup();
    fetch.mockResolvedValueOnce({items:rows})
      .mockImplementationOnce(async () => new Promise(() => {}));
    const view = mount();
    await waitFor(() => expect(store.read().current).toHaveLength(3));
    const current = store.read();
    const toggle = (granted: boolean) => view.rerender({
      a:{...assembly,notification_policies:{demo:{...policy,granted}}},p:user,
    });
    toggle(true);
    expect(store.read()).toBe(current);
    expect(fetch).toHaveBeenCalledOnce();
    window.dispatchEvent(new Event('online'));
    await waitFor(() => expect(fetch).toHaveBeenCalledTimes(2));
    const signal = fetch.mock.calls[1][2]?.signal;
    toggle(false);
    expect(signal?.aborted).toBe(false);
    expect(store.read()).toBe(current);
    view.unmount();
    expect(signal?.aborted).toBe(true);
  });

  it('recovers a startup read without a renderer and stops retrying after success', async () => {
    vi.useFakeTimers();
    const { store, fetch, mount, navigate } = setup();
    fetch.mockRejectedValueOnce(new TypeError('offline')).mockRejectedValueOnce({status:503})
      .mockResolvedValueOnce({items:rows});
    mount();
    await vi.advanceTimersByTimeAsync(1_999);
    expect(fetch).toHaveBeenCalledOnce();
    await vi.advanceTimersByTimeAsync(1);
    expect(fetch).toHaveBeenCalledTimes(2);
    await vi.advanceTimersByTimeAsync(5_000);
    expect(store.read().current.map(item => item.kind)).toEqual(rows.map(() => 'action_required'));
    await vi.advanceTimersByTimeAsync(120_000);
    expect(fetch).toHaveBeenCalledTimes(3);
    expect(fetch.mock.calls.every(([, , options]) => options?.method === 'GET')).toBe(true);
    expect(navigate).not.toHaveBeenCalled();
  });

  it('coalesces reconnects with manual refresh, replacing a retry only for a mounted source', async () => {
    vi.useFakeTimers();
    const { store, fetch, mount, sdk } = setup();
    const open = vi.fn();
    sdk.onPendingNotice!(open);
    refreshPendingNotifications(store);
    await vi.advanceTimersByTimeAsync(200);
    expect(fetch).not.toHaveBeenCalled();
    fetch.mockRejectedValueOnce({status:503}).mockResolvedValueOnce({items:rows});
    const view = mount();
    await vi.advanceTimersByTimeAsync(1);
    expect(fetch).toHaveBeenCalledOnce();
    refreshPendingNotifications(store);
    sdk.refreshPendingNotices!();
    refreshPendingNotifications(store);
    await vi.advanceTimersByTimeAsync(100);
    expect(store.read().current).toHaveLength(3);
    expect(open).not.toHaveBeenCalled();
    await vi.advanceTimersByTimeAsync(120_000);
    expect(fetch).toHaveBeenCalledTimes(2);
    view.unmount();
    refreshPendingNotifications(store);
    await vi.advanceTimersByTimeAsync(200);
    expect(fetch).toHaveBeenCalledTimes(2);
  });

  it('bounds transient retries, skips permission failures and cancels scheduled reads on cleanup', async () => {
    vi.useFakeTimers();
    const { fetch, mount } = setup();
    fetch.mockRejectedValue({status:503});
    const first = mount();
    await vi.advanceTimersByTimeAsync(120_000);
    expect(fetch).toHaveBeenCalledTimes(5);
    first.unmount();
    fetch.mockRejectedValueOnce({status:403});
    const second = mount();
    await vi.advanceTimersByTimeAsync(120_000);
    expect(fetch).toHaveBeenCalledTimes(6);
    second.unmount();
    const third = mount();
    await vi.advanceTimersByTimeAsync(1);
    third.unmount();
    await vi.advanceTimersByTimeAsync(120_000);
    expect(fetch).toHaveBeenCalledTimes(7);
  });

  it('mirrors runtime read grants and drops a local source when the same principal signs in without grants',async()=>{
    const {fetch,mount,store} = setup(assembly,{...user,permissions:['demo:*']});
    fetch.mockResolvedValue({items:[rows[0]]});
    const view = mount();
    await waitFor(()=>expect(store.read().current).toHaveLength(1));
    const restricted = {...user,permissions:['other:*','demo:write']};
    view.rerender({a:assembly,p:restricted});
    expect(store.read().current).toEqual([]);
    view.rerender({a:assembly,p:{...restricted,auth_method:'local_ipc'}});
    await waitFor(()=>expect(store.read().current).toHaveLength(1));
    view.rerender({a:assembly,p:restricted});
    expect(store.read().current).toEqual([]);
    expect(fetch).toHaveBeenCalledTimes(2);
  });

  it('reads through empty pages without a UI, then opens only the exact record at the user’s request', async () => {
    const {store,fetch,sdk,mount,lifecycle} = setup();
    fetch.mockResolvedValueOnce({items:[],next_cursor:'x+y'})
      .mockResolvedValueOnce({items:[...rows,rows[1]]});
    mount();
    await waitFor(() => expect(store.read().current).toHaveLength(3));
    expect(fetch.mock.calls[1][1]).toBe('/pending?cursor=x%2By');
    expect(fetch.mock.calls.every(([, , opts]) => opts?.method === 'GET' &&
      new Headers(opts.headers).get('x-agistack-plugin-generation') === 'g1')).toBe(true);
    const listener = vi.fn();
    act(() => { sdk.onPendingNotice!(listener); sdk.showingPendingNotices!(['private-2']); });
    expect(listener).not.toHaveBeenCalled();
    const issues = store.read().current;
    expect(issues.filter(i => isLocal(i,'demo:chat','s'))).toHaveLength(1);
    expect(issues.filter(i => isLocal(i,'demo:chat','other'))).toHaveLength(0);
    expect(issues.every(i => i.kind === 'action_required' && !i.detail?.includes('private'))).toBe(true);
    const action = issues.find(i => i.suppressWhenVisible)!.action!;
    await action.run();
    expect(listener).toHaveBeenCalledWith('private-2', 3);
    act(() => lifecycle.abort());
    await action.run();
    expect(listener).toHaveBeenCalledTimes(1);
    expect(store.read().current).toHaveLength(3);
    expect(store.read().current.some(i=>i.suppressWhenVisible)).toBe(false);
  });

  it('never reuses a stale client after a release or leaves a previously visible item after revocation', async () => {
    const {store,fetch,sdk,mount} = setup();
    fetch.mockResolvedValue({items:rows});
    const listener = vi.fn();
    sdk.onPendingNotice!(listener);
    const view = mount();
    await waitFor(() => expect(store.read().current).toHaveLength(3));
    const oldAction = store.read().current[0].action!;
    view.rerender({a:{...assembly,plugin_generations:{demo:'g2'}},p:user});
    await waitFor(() => expect(store.read().current).toHaveLength(3));
    await oldAction.run();
    expect(listener).not.toHaveBeenCalled();
    expect(store.read().current[0].action).toBeUndefined();
    view.rerender({a:assembly,p:{...user,permissions:[]}});
    expect(store.read().current).toEqual([]);
    expect(store.read().recent).toEqual([]);
  });

  it('guides a retained page to reload without opening the wrong generation or losing its records', async () => {
    const {store,fetch,sdk,navigate} = setup();
    const active = {...assembly,plugin_generations:{demo:'g2'},views:[
      {plugin_id:'demo',full_view_id:'demo:chat'} as UiAssemblyDto['views'][number],
    ]};
    const old = vi.fn();
    sdk.onPendingNotice!(old);
    fetch.mockResolvedValue({items:rows});
    const view = renderHook((updates:string[]) =>
      usePendingNotifications(active,user,store,navigate,updates,'desktop'), {initialProps:['demo']});
    await waitFor(() => expect(store.read().current).toHaveLength(3));
    expect(store.read().current[0].action).toBeUndefined();
    expect(store.read().current[0].detail).toContain('Reload');
    view.rerender([]);
    await store.read().current[0].action!.run();
    expect(navigate).toHaveBeenCalledWith('demo:chat');
    expect(old).not.toHaveBeenCalled();
    expect(fetch).toHaveBeenCalledOnce();
    expect(store.read().recent).toEqual([]);
  });

  it('ignores a late page after the authority changes', async () => {
    const {store,fetch,mount} = setup();
    let finish!: (v:unknown)=>void;
    fetch.mockReturnValueOnce(new Promise(resolve=>{finish=resolve;}));
    const view = mount();
    await waitFor(() => expect(fetch).toHaveBeenCalledOnce());
    view.rerender({a:assembly,p:{...user,user_id:'other',permissions:[]}});
    expect(fetch.mock.calls[0][2]?.signal?.aborted).toBe(true);
    await act(async () => { finish({items:rows}); });
    expect(store.read().current).toEqual([]);
  });

  it('keeps known items through interruptions, clears after a complete scan and never repeats writes', async () => {
    const {store,fetch,mount,sdk} = setup();
    fetch.mockResolvedValueOnce({items:rows})
      .mockResolvedValueOnce({items:[],next_cursor:'k'}).mockResolvedValueOnce({items:[],next_cursor:'k'})
      .mockResolvedValueOnce({items:[rows[2]]}).mockRejectedValueOnce({status:403});
    const listener = vi.fn();
    sdk.onPendingNotice!(listener);
    mount();
    await waitFor(() => expect(store.read().current).toHaveLength(3));
    sdk.refreshPendingNotices!();
    await waitFor(() => expect(store.read().current).toHaveLength(4));
    await store.read().current.find(i=>!i.sessionId)!.action!.run();
    await waitFor(() => expect(store.read().current).toHaveLength(1));
    expect(store.read().current[0].detail).toMatch(/3/);
    sdk.refreshPendingNotices!();
    await waitFor(() => expect(store.read().current.every(i=>!i.sessionId)).toBe(true));
    expect(store.read().recent).toEqual([]);
    expect(listener).not.toHaveBeenCalled();
    expect(fetch.mock.calls.every(([, , opts]) => opts?.method === 'GET')).toBe(true);
  });

  it.each([
    { ...rows[0], reason:'undeclared' }, { ...rows[0], title:'crafted' },
    { ...rows[0], view_id:'other:settings' }, { ...rows[0], sequence:NaN },
    { ...rows[0], id:'' }, { ...rows[0], revision:-1 },
  ])('refuses malformed and unauthorized payloads %#', async value => {
    const {store,fetch,mount} = setup();
    fetch.mockResolvedValue({items:[value]});
    mount();
    await waitFor(() => expect(store.read().current).toHaveLength(1));
    expect(store.read().current[0].sessionId).toBeUndefined();
    expect(store.read().current[0].title).not.toContain('crafted');
  });
});

it('restarts a stale snapshot, retaining valid notices across unrelated assembly changes', async () => {
  const {store,fetch,mount} = setup();
  fetch.mockResolvedValueOnce({items:rows,next_cursor:'stale'})
    .mockRejectedValueOnce({status:409})
    .mockResolvedValueOnce({items:[rows[0]]});
  const view = mount();
  await waitFor(() => expect(store.read().current).toHaveLength(1));
  expect(fetch.mock.calls.map(([,path])=>path)).toEqual(['/pending','/pending?cursor=stale','/pending']);
  const before = store.read();
  view.rerender({a:{...assembly,active_plugins:['demo','other']},p:{...user}});
  expect(store.read()).toBe(before);
  expect(fetch).toHaveBeenCalledTimes(3);
  view.rerender({a:{...assembly,notification_policies:{demo:{...policy,pending_source:undefined}}},p:user});
  expect(store.read().current).toEqual([]);
});

it('bounds provider responses and reports an incomplete check instead of marking unseen items resolved', async () => {
  const {store,fetch,mount} = setup();
  const many = Array.from({length:257},(_,i)=>({...rows[0],id:String(i)}));
  fetch.mockResolvedValue({items:many,next_cursor:'more'});
  mount();
  await waitFor(()=>expect(store.read().current.filter(i=>i.kind==='action_required')).toHaveLength(256));
  expect(store.read().current.find(i=>!i.sessionId)?.title).toMatch(/finish checking/);
  expect(fetch).toHaveBeenCalledOnce();
});

const windowRows = (start: number) => Array.from({length:256},(_,i) => ({
  ...rows[0], id:String(start+i), sequence:start+i,
}));

it('advances a full window across multiple pages without treating displaced rows as resolved', async () => {
  const {store,fetch,mount,sdk} = setup();
  const open = vi.fn();
  sdk.onPendingNotice!(open);
  const ids = () => new Set(store.read().current.filter(i=>i.kind==='action_required').map(i=>i.id));
  const more = () => store.read().current.find(i=>i.id==='pending-incomplete')?.action;
  for (const start of [0,1,257]) {
    const batch = windowRows(start);
    for (let offset=0; offset<batch.length; offset+=32) {
      fetch.mockResolvedValueOnce({items:batch.slice(offset,offset+32),next_cursor:String(offset+32)});
    }
  }
  fetch.mockResolvedValueOnce({items:[rows[0]]});
  mount();
  await waitFor(()=>expect(ids().size).toBe(256));
  const original = store.read().current.find(i=>i.id==='p:0')!.action!;
  for (const start of [1,257]) {
    await more()!.run();
    expect(ids()).toEqual(new Set(windowRows(start).map(row=>'p:'+row.id)));
    expect(more()).toBeDefined();
    expect(store.read().recent).toEqual([]);
  }
  await original.run();
  expect(open).not.toHaveBeenCalled();
  expect(fetch).toHaveBeenCalledTimes(24);
  await more()!.run();
  expect(ids()).toEqual(new Set(['p:'+rows[0].id]));
  expect(more()).toBeUndefined();
  expect(store.read().recent).toEqual([]);
});

it('keeps a full window on interrupted scans and budgets consumed by duplicates or stale pages', async () => {
  const {store,fetch,mount} = setup();
  const first = windowRows(0);
  const next = windowRows(256);
  fetch.mockResolvedValueOnce({items:first,next_cursor:'more'})
    .mockResolvedValueOnce({items:Array(256).fill(next[0]),next_cursor:'duplicates'})
    .mockResolvedValueOnce({items:[next[0]],next_cursor:'stale'})
    .mockRejectedValueOnce({status:409})
    .mockResolvedValueOnce({items:next,next_cursor:'limited'})
    .mockResolvedValueOnce({items:[next[0]],next_cursor:'loop'})
    .mockResolvedValueOnce({items:windowRows(257),next_cursor:'loop'})
    .mockResolvedValueOnce({items:next.slice(0,100),next_cursor:'interrupted'})
    .mockRejectedValueOnce({status:503});
  mount();
  await waitFor(()=>expect(store.read().current).toHaveLength(257));
  for (const requests of [2,5,7,9]) {
    await store.read().current.find(i=>i.id==='pending-incomplete')!.action!.run();
    expect(fetch).toHaveBeenCalledTimes(requests);
    expect(new Set(store.read().current.map(i=>i.id))).toEqual(
      new Set(['pending-incomplete',...first.map(row=>'p:'+row.id)]));
    expect(store.read().recent).toEqual([]);
  }
});

it('counts duplicate records toward the read budget across pages', async () => {
  const {store,fetch,mount} = setup();
  fetch.mockResolvedValueOnce({items:Array(128).fill(rows[0]),next_cursor:'a'})
    .mockResolvedValueOnce({items:Array(129).fill(rows[0]),next_cursor:'b'})
    .mockResolvedValueOnce({items:[rows[1]]});
  mount();
  await waitFor(()=>expect(store.read().current).toHaveLength(2));
  expect(fetch).toHaveBeenCalledTimes(2);
  expect(store.read().current.filter(i=>i.kind==='action_required')).toHaveLength(1);
});

it.each(['//example.test','/read/%2f','/read/..','/read/{id}','/'+'p'.repeat(256)])(
  'ignores a pending source outside the manifest path grammar %s',async pending_source=>{
    const {mount,fetch} = setup({...assembly,notification_policies:{demo:{...policy,pending_source}}});
    mount();
    await act(async()=>{});
    expect(fetch).not.toHaveBeenCalled();
  });

it('never follows an undeclared action, arbitrary route, or unavailable generation', async () => {
  const {mount,fetch} = setup({...assembly,plugin_generations:{}});
  const view = mount();
  view.rerender({a:{...assembly,notification_policies:{demo:{...policy,actions:['execute']}}},p:user});
  view.rerender({a:{...assembly,notification_policies:{demo:{...policy,pending_source:'https://example.test'}}},p:user});
  await act(async()=>{});
  expect(fetch).not.toHaveBeenCalled();
});

it('keeps a paused record discoverable and routes administrators to updates without opening it',async()=>{
  const {store,fetch,mount,navigate} = setup({...assembly,sandbox_plugins:[],
    host_access:{can_manage_plugins:true} as UiAssemblyDto['host_access']});
  fetch.mockResolvedValue({items:[rows[0]]});
  mount();
  await waitFor(()=>expect(store.read().current).toHaveLength(1));
  const action = store.read().current[0].action!;
  await action.run();
  expect(navigate).toHaveBeenCalledWith('host:plugins');
  expect(fetch).toHaveBeenCalledOnce();
});
