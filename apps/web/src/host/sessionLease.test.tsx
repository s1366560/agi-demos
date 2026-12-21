import { act, cleanup, renderHook, waitFor } from '@testing-library/react';
import { afterEach, expect, it, vi } from 'vitest';
import { useSessionLease } from './sessionLease';
import { setHostAuthToken } from '@/services/httpBase';

const plugin = 'example.session';
const uuid = 'a9d214b0-c8ec-415e-b85a-d1e8d85754f7';
const rev = 'b'.repeat(64);
const url = '/api/v1/plugins/'+plugin+'/assets/ui/client.mjs?rev='+rev;
const entry = '/api/v1/plugins/'+plugin+'/leases/'+uuid+'/modules/'+rev+'/ui/client.mjs';
function lease(scope:string,generation:string,lifetime=86_400_000) {
  return Response.json({lease_id:uuid,plugin_id:plugin,scope,entry,generation,expires_at_ms:Date.now()+lifetime,
    assembly:{active_plugins:[plugin]},
    graph:{plugins:[{plugin_id:plugin,rev,external_imports:[],entries:[entry]}]}});
}

afterEach(() => {
  cleanup();
  Object.defineProperty(document, 'hidden', { configurable: true, value: false });
  vi.useRealTimers();
  setHostAuthToken(null);
  vi.unstubAllGlobals();
});
it('drops an expired page while offline, without silently acquiring a different version',async()=>{
  vi.useFakeTimers();
  let scope='';
  const fetch=vi.fn(async(path:string,init:RequestInit)=>{
    if (init.method==='DELETE') return new Response(null,{status:204});
    if (path.endsWith('/renew')) throw new TypeError('offline');
    scope=JSON.parse(String(init.body)).scope;
    return lease(scope,'old',53_000);
  });
  vi.stubGlobal('fetch',fetch);
  const ui=renderHook(()=>useSessionLease(plugin,url,null,'owner',true));
  await act(async()=>vi.advanceTimersByTimeAsync(0));
  expect(ui.result.current.lease?.generation).toBe('old');
  await act(async()=>vi.advanceTimersByTimeAsync(50_000));
  expect(ui.result.current.lease?.generation).toBe('old');
  await act(async()=>vi.advanceTimersByTimeAsync(3_000));
  expect(ui.result.current.lease).toBeUndefined();
  expect(ui.result.current.error).toBeTruthy();
  expect(fetch.mock.calls.filter(([path])=>path.endsWith('/leases'))).toHaveLength(1);
});
it('gets session A from the server on restoration and never hands A to B', async () => {
  setHostAuthToken('test');
  const sessions:string[] = [];
  const fetch = vi.fn(async (_:string,init:RequestInit) => {
    if (init.method === 'DELETE') return new Response(null,{status:204});
    const body = JSON.parse(String(init.body));
    sessions.push(body.session_id);
    if (body.session_id === 'B') return new Response('',{status:403});
    return lease(body.scope,'original');
  });
  vi.stubGlobal('fetch',fetch);
  vi.stubGlobal('crypto',{randomUUID:()=>uuid});
  const ui = renderHook((sid:string|null) => useSessionLease(plugin,url,sid), {initialProps:null as string|null});
  expect(fetch).not.toHaveBeenCalled();
  ui.rerender('A');
  await waitFor(() => expect(ui.result.current.lease?.generation).toBe('original'));
  ui.rerender('B');
  expect(ui.result.current.lease).toBeUndefined();
  await waitFor(() => expect(ui.result.current.error).toBeTruthy());
  ui.rerender('A');
  await waitFor(() => expect(ui.result.current.lease?.generation).toBe('original'));
  expect(sessions).toEqual(['A','B','A']);
});
it('releases and reacquires only after the server reports a superseded session binding', async () => {
  setHostAuthToken('test');
  let n=0;
  const calls:string[]=[];
  vi.stubGlobal('fetch',vi.fn(async (path:string,init:RequestInit) => {
    calls.push(init.method+' '+path);
    if (init.method === 'DELETE') return new Response(null,{status:204});
    if (path.endsWith('/renew')) return new Response('',{status:409});
    return lease(JSON.parse(String(init.body)).scope, String(++n));
  }));
  vi.stubGlobal('crypto',{randomUUID:()=>uuid});
  const ui = renderHook((entry:string) => useSessionLease(plugin,entry,'A'), {initialProps:url});
  await waitFor(() => expect(ui.result.current.lease?.generation).toBe('1'));
  ui.rerender(url.replace(rev,'c'.repeat(64)));
  await waitFor(() => expect(ui.result.current.lease?.generation).toBe('2'));
  expect(calls.map(c=>c.split(' ')[0])).toEqual(['POST','POST','DELETE','POST']);
});

it('keeps the live UI through a brief outage but drops it immediately on a denied renewal', async () => {
  setHostAuthToken('test');
  let status=503;
  const fetch = vi.fn(async (path:string,init:RequestInit) => {
    if (init.method === 'DELETE') return new Response(null,{status:204});
    if (path.endsWith('/renew')) return new Response('',{status});
    return lease(JSON.parse(String(init.body)).scope,'same');
  });
  vi.stubGlobal('fetch',fetch);
  const ui=renderHook((entry:string)=>useSessionLease(plugin,entry,'A'),{initialProps:url});
  await waitFor(()=>expect(ui.result.current.lease?.generation).toBe('same'));
  const first=ui.result.current.lease;
  await act(async()=>ui.rerender(url.replace(rev,'d'.repeat(64))));
  await waitFor(()=>expect(fetch).toHaveBeenCalledTimes(2));
  expect(ui.result.current.lease).toBe(first);
  status=403;
  ui.rerender(url);
  await waitFor(()=>expect(ui.result.current.error).toBeTruthy());
  expect(ui.result.current.lease).toBeUndefined();
  expect(fetch).toHaveBeenCalledTimes(3);
});

it('will not silently rebind a missing lease, but an explicit retry requests new authorization', async()=>{
  setHostAuthToken('test');
  let n=0;
  const fetch=vi.fn(async(path:string,init:RequestInit)=>{
    if (init.method==='DELETE' || path.endsWith('/renew')) return new Response('',{status:404});
    const body=JSON.parse(String(init.body));
    expect(body.session_id).toBe('recreated');
    return lease(body.scope,String(++n));
  });
  vi.stubGlobal('fetch',fetch);
  const ui=renderHook((entry:string)=>useSessionLease(plugin,entry,'recreated'),{initialProps:url});
  await waitFor(()=>expect(ui.result.current.lease?.generation).toBe('1'));
  ui.rerender(url.replace(rev,'f'.repeat(64)));
  await waitFor(()=>expect(ui.result.current.error).toBeTruthy());
  expect(ui.result.current.lease).toBeUndefined();
  expect(n).toBe(1);
  act(()=>ui.result.current.retry());
  await waitFor(()=>expect(ui.result.current.lease?.generation).toBe('2'));
  const opens=fetch.mock.calls.filter(([path])=>path.endsWith('/leases'));
  const scopes=opens.map(([,init])=>JSON.parse(String(init.body)).scope);
  expect(scopes[0]).not.toBe(scopes[1]);
});

it('drops the previous actor before requesting the same session under different authority', async()=>{
  setHostAuthToken('test');
  let n=0;
  vi.stubGlobal('fetch',vi.fn(async(_path:string,init:RequestInit)=>{
    if (init.method==='DELETE') return new Response(null,{status:204});
    if (n++) return new Response('',{status:403});
    return lease(JSON.parse(String(init.body)).scope,'previous');
  }));
  const ui=renderHook((actor:string)=>useSessionLease(plugin,url,'A',actor),{initialProps:'owner'});
  await waitFor(()=>expect(ui.result.current.lease?.generation).toBe('previous'));
  ui.rerender('viewer');
  expect(ui.result.current.lease).toBeUndefined();
  await waitFor(()=>expect(ui.result.current.error).toBeTruthy());
});

it('keeps a page lease mounted across >100s sleep by deferring expiry until synchronized renew-batch settles', async () => {
  vi.useFakeTimers();
  let scope = '';
  let batchCalls = 0;
  const fetch = vi.fn(async (path: string, init: RequestInit) => {
    if (init.method === 'DELETE') return new Response(null, { status: 204 });
    if (path === '/api/v1/ui/leases/renew-batch') {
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
              plugin_id: plugin,
              scope,
              entry,
              generation: 'old',
              expires_at_ms: Date.now() + 180_000,
              assembly: { active_plugins: [plugin] },
              graph: { plugins: [{ plugin_id: plugin, rev, external_imports: [], entries: [entry] }] },
            },
          },
        ],
      });
    }
    scope = JSON.parse(String(init.body)).scope;
    return lease(scope, 'old', 120_000);
  });
  vi.stubGlobal('fetch', fetch);

  Object.defineProperty(document, 'hidden', { configurable: true, value: false });
  const ui = renderHook(() => useSessionLease(plugin, url, null, 'owner', true));
  await act(async () => vi.advanceTimersByTimeAsync(0));
  expect(ui.result.current.lease?.generation).toBe('old');

  // Hide tab and sleep 120s (past the 100s client deadline)
  Object.defineProperty(document, 'hidden', { configurable: true, value: true });
  document.dispatchEvent(new Event('visibilitychange'));
  await act(async () => vi.advanceTimersByTimeAsync(120_000));
  expect(batchCalls).toBe(0);
  expect(ui.result.current.lease?.generation).toBe('old');

  // Wake up: synchronized batch renewal succeeds and plugin NEVER unmounts
  Object.defineProperty(document, 'hidden', { configurable: true, value: false });
  await act(async () => {
    document.dispatchEvent(new Event('visibilitychange'));
    await vi.advanceTimersByTimeAsync(0);
  });
  expect(batchCalls).toBe(1);
  expect(ui.result.current.lease?.generation).toBe('old');
  expect(ui.result.current.error).toBeUndefined();
});

it('handles 409 replacement and immediate 403/404 denials delivered via renew-batch', async () => {
  vi.useFakeTimers();
  setHostAuthToken('test');
  let generation = 0;
  let batchStatus = 409;
  const fetch = vi.fn(async (path: string, init: RequestInit) => {
    if (init.method === 'DELETE') return new Response(null, { status: 204 });
    if (path === '/api/v1/ui/leases/renew-batch') {
      return Response.json({
        results: [{ lease_id: uuid, status: batchStatus, error: 'status-' + batchStatus }],
      });
    }
    return lease(JSON.parse(String(init.body)).scope, String(++generation), 120_000);
  });
  vi.stubGlobal('fetch', fetch);
  vi.stubGlobal('crypto', { randomUUID: () => uuid });

  const ui = renderHook(() => useSessionLease(plugin, url, 'sess-batch'));
  await act(async () => vi.advanceTimersByTimeAsync(0));
  expect(ui.result.current.lease?.generation).toBe('1');

  // 50s renew-batch returns 409 -> releases old lease and acquires generation 2
  await act(async () => vi.advanceTimersByTimeAsync(50_000));
  expect(ui.result.current.lease?.generation).toBe('2');

  // Next 50s renew-batch returns 404 -> immediately drops lease with missing=true
  batchStatus = 404;
  await act(async () => vi.advanceTimersByTimeAsync(50_000));
  expect(ui.result.current.lease).toBeUndefined();
  expect(ui.result.current.error).toBeTruthy();
  expect(ui.result.current.missing).toBe(true);
});
