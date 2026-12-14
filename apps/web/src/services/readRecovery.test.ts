import { afterEach, expect, it, vi } from 'vitest';
import { fetchObservation } from './readRecovery';
import { bindHostPrincipal, getHostAuthToken, HttpError, requestJson, retryIdentity, setHostAuthToken } from './httpBase';

afterEach(() => {
  setHostAuthToken(null);
  vi.unstubAllGlobals();
  vi.useRealTimers();
});

it('backs off bounded observation requests, respects Retry-After and never repeats writes', async () => {
  vi.useFakeTimers();
  const get = vi.fn(async () => new Response('',{status:503, headers:{'Retry-After':'3'}}));
  vi.stubGlobal('fetch', get);
  const url = '/api/v1/p/agistack.agent-runtime/operations/abcd?session_id=a';
  const res = fetchObservation(url,{},()=>true);
  await vi.advanceTimersByTimeAsync(2600);
  expect(get).toHaveBeenCalledTimes(1);
  await vi.runAllTimersAsync();
  expect((await res).status).toBe(503);
  expect(get).toHaveBeenCalledTimes(4);
  await fetchObservation(url,{method:'POST'},()=>true);
  expect(get).toHaveBeenCalledTimes(5);
  await fetchObservation('/api/v1/p/example/run',{},()=>true);
  expect(get).toHaveBeenCalledTimes(6);
});

it('does not expose provider response text in a user-facing diagnostic', () => {
  const err = new HttpError(502, JSON.stringify({error:'private response',failure:{
    code:'UNAVAILABLE',diagnostic_id:'demo-id',
  }}));
  expect(String(err)).not.toContain('private response');
  expect(String(err)).toContain('demo-id');
});

it('coalesces identity recovery and blocks protected writes while checking', async () => {
  setHostAuthToken(crypto.randomUUID());
  let accept!: (value: Response)=>void;
  const result = new Promise<Response>(resolve=>{accept=resolve;});
  const get = vi.fn(async () => Response.json({})).mockImplementationOnce(() => result);
  vi.stubGlobal('fetch',get);
  retryIdentity();
  retryIdentity();
  await expect(requestJson('/protected',{method:'POST'})).rejects.toMatchObject({status:401});
  expect(get).toHaveBeenCalledTimes(1);
  const restored = new Promise(resolve => window.addEventListener('agistack:identity-ok',resolve,{once:true}));
  accept(Response.json({tenant_id:'test',user_id:'user',permissions:[]}));
  await restored;
  await requestJson('/protected',{method:'POST'});
  expect(get).toHaveBeenCalledTimes(2);
});

it('requires fresh login if a successful identity lookup belongs to a different account', async () => {
  setHostAuthToken(crypto.randomUUID());
  bindHostPrincipal({tenant_id:'test',user_id:'first',permissions:[],auth_method:'jwt',role:'member',email:''});
  vi.stubGlobal('fetch', async () => Response.json({tenant_id:'test',user_id:'other',permissions:[]}));
  const login = new Promise(resolve => window.addEventListener('agistack:login-required', resolve, {once:true}));
  retryIdentity();
  await login;
  expect(getHostAuthToken()).toBeNull();
});
