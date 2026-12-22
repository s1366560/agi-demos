import { act, cleanup, renderHook } from '@testing-library/react';
import { afterEach, expect, it, vi } from 'vitest';
import type { PluginUiSdk } from '@agistack/plugin-ui-sdk';

import { frameError, frameRoutes } from './frameRoutes';
import { guestPage } from './guestPage';
import { guestRoutes, type Request } from './guestRoutes';
import { pageServices, usePageIndicator } from './hostPage';

function session() {
  const user = {tenant_id:'example',user_id:crypto.randomUUID(),project_id:'demo'};
  const sdk = {
    pluginId:'agistack.bot',routes:{},auth:{getPrincipal:()=>user},execution:{id:'lease',generation:'A'},
  } as unknown as PluginUiSdk;
  return {user,sdk};
}

afterEach(()=>{ cleanup();vi.unstubAllGlobals();vi.restoreAllMocks(); });

it('isolates the two header counters across leased documents and never relays task details',async()=>{
  const {sdk}=session();
  const publish=pageServices(sdk,()=>false,vi.fn());
  const other=session().sdk;
  const header=renderHook(()=>[usePageIndicator(sdk,true),usePageIndicator(other,true)]);
  await act(async()=>{await publish('indicator',[4,2,'private'],false);});
  expect(header.result.current).toEqual([{unread:4,pending:2},null]);
  await act(async()=>{await publish('indicator',[-1,5],false);});
  expect(header.result.current[0]).toEqual({unread:4,pending:2});
  await act(async()=>{await publish('indicator',[null,null],false);});
  expect(header.result.current).toEqual([null,null]);
});

it('restores drafts and only approved receipt fields without replaying a request or changing scope',async()=>{
  const {sdk,user}=session();
  const page=pageServices(sdk,()=>true,vi.fn());
  const store=guestPage(((method,...args)=>page(method,args,false)) as Request,vi.fn()).recovery('bot:one');
  await store.saveDraft('first');
  const op={id:'opaque',kind:'workspace_message',text:'first',workspace_once:'private-path',extra:'secret'};
  expect(await store.remember(op,true)).toBe(true);
  await store.saveDraft('next');
  const reload=pageServices(sdk,()=>true,vi.fn());
  expect(await reload('recovery',['load','bot:one'],false)).toEqual({
    draft:'next',operations:[{id:'opaque',kind:'workspace_message',text:'first'}],
  });
  expect(await reload('recovery',['load','room:one'],false)).toEqual({draft:'',operations:[]});
  await expect(page('recovery',['load','session'],false)).rejects.toThrow();
  await expect(page('recovery',['remember','controls',op],false)).rejects.toThrow();
  expect(await store.remember({...op,id:'x'.repeat(129)})).toBe(false);
  expect(await store.remember({...op,mentions:Array(257).fill('x')})).toBe(false);
  expect(await store.forget('opaque')).toBe(true);
  user.user_id=crypto.randomUUID();
  await expect(store.load()).rejects.toThrow();
  expect(await store.remember(op,true)).toBe(false);
});

it('opens one native picker only on an active gesture and ignores a late selection',async()=>{
  const {sdk}=session();
  let active=true;
  const page=pageServices(sdk,()=>active,vi.fn());
  let finish:(path:string)=>void=()=>{};
  Object.assign(sdk.routes,{fetch:vi.fn().mockResolvedValueOnce({system_folders:false}).mockResolvedValue({system_folders:true})});
  const pickWorkspace=vi.fn(()=>new Promise<string>(resolve=>{finish=resolve;}));
  vi.stubGlobal('agistackDesktop',{pickWorkspace});
  await expect(page('pickWorkspace',[],false)).rejects.toThrow();
  expect(await page('pickWorkspace',[],true)).toBeNull();
  const selection=page('pickWorkspace',[],true);
  await expect(page('pickWorkspace',[],true)).rejects.toThrow();
  active=false;
  finish('/private');
  expect(await selection).toBeNull();
  await expect(page('pickWorkspace',[],true)).rejects.toThrow();
  expect(pickWorkspace).toHaveBeenCalledOnce();
});

it('relays the SSE cursor and aborts a blocked read on close, releasing the host mutex',async()=>{
  const {sdk}=session();
  const release=vi.fn();
  const locks={request:vi.fn(async (_name:string,_opts:unknown,fn:(lock:object)=>Promise<void>)=>{
    await fn({});
    release();
  })};
  vi.stubGlobal('navigator',{locks});
  let entered:()=>void=()=>{};
  const blocked=new Promise<void>(resolve=>{entered=resolve;});
  const eventSource=vi.fn(async function* (_path:string,{signal}:{signal:AbortSignal}) {
    yield {revision:3};
    entered();
    await new Promise<void>(resolve=>signal.addEventListener('abort',()=>resolve(),{once:true}));
  });
  Object.assign(sdk.routes,{eventSource});
  const lifetime=new AbortController();
  const host=frameRoutes(sdk,lifetime.signal);
  const request:Request=((method,...args)=>host(method,args)) as Request;
  const guest=guestRoutes(request,request);
  const controller=new AbortController();
  const stream=guest.eventSource!('/stream?after=2',{lastEventId:'2',signal:controller.signal})[Symbol.asyncIterator]();
  expect(await stream.next()).toEqual({done:false,value:{revision:3}});
  expect(eventSource).toHaveBeenCalledWith('/stream?after=2',expect.objectContaining({lastEventId:'2'}));
  const next=stream.next();
  await blocked;
  await expect(host('next',[1])).rejects.toThrow();
  controller.abort();
  await expect(next).rejects.toThrow();
  expect(release).toHaveBeenCalledOnce();
  await expect(host('eventSource',[2,'/stream','2\n'])).rejects.toThrow();
  expect(eventSource).toHaveBeenCalledOnce();
  lifetime.abort();
});

it('cancels scoped fetches individually and returns only bounded failure hints',async()=>{
  const {sdk}=session();
  const lifetime=new AbortController();
  const host=frameRoutes(sdk,lifetime.signal);
  const request:Request=((method,...args)=>host(method,args)) as Request;
  const guest=guestRoutes(request,request);
  const fetch=vi.fn((_path:string,init:RequestInit)=>new Promise((_,reject)=>{
    init.signal?.addEventListener('abort',()=>reject(new Error('aborted')));
  }));
  Object.assign(sdk.routes,{fetch});
  const release=new AbortController();
  const a=guest.fetch('/status',{cache:'no-store',signal:release.signal});
  const b=guest.fetch('/snapshot');
  expect(fetch.mock.calls[0][1].cache).toBe('no-store');
  release.abort();
  await expect(a).rejects.toThrow();
  expect(fetch.mock.calls[1][1].signal?.aborted).toBe(false);
  lifetime.abort();
  await expect(b).rejects.toThrow();
  expect(frameError({status:429,message:'private',failure:{code:'RATE_LIMITED',retry_after_ms:300,reason:'hidden'}}))
    .toEqual({status:429,error:true,failure:{code:'RATE_LIMITED',retry_after_ms:300}});
});
