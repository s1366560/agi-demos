import { afterEach, expect, it, vi } from 'vitest';
import type { PluginUiSdk } from '@agistack/plugin-ui-sdk';
import { agentTransport } from './agentTransport';
import { guestAgentTransport } from './agentTransportGuest';
import { frameRoutes } from './frameRoutes';
import { guestRoutes, type Request } from './guestRoutes';
import { connectFrame } from './bridge';

class Socket {
  static OPEN = 1;
  static all:Socket[] = [];
  readyState = 0;
  onopen?:()=>void;
  onclose?:()=>void;
  onmessage?:(event:{data:string})=>void;
  constructor(readonly url:string) { Socket.all.push(this); }
  open() { this.readyState=1; this.onopen?.(); }
  close() { this.readyState=3; this.onclose?.(); }
  send=vi.fn((_data:string)=>{});
}
const subscribe = {type:'subscribe',session_id:'one',after_seq:12} as const;
const command = {type:'steer',session_id:'one',operation_id:'op',message:'private',expected_turn:1} as const;
const pluginId = 'agistack.agent-runtime';
function setup() {
  vi.stubGlobal('WebSocket',Socket);
  const principal={tenant_id:'test',user_id:'one',permissions:[pluginId+':read',pluginId+':write']};
  const sdk={pluginId,auth:{getPrincipal:()=>principal},execution:{id:'lease',generation:'one'},routes:{},ui:{}} as unknown as PluginUiSdk;
  const lifecycle=new AbortController();
  const frame=vi.fn(),status=vi.fn(),gesture=vi.fn(()=>true);
  const host=agentTransport(sdk,lifecycle.signal,message=>guest.receive(message),gesture);
  const request:Request=vi.fn(async (method,...args)=>{
    if (method!=='agentTransport') throw Error();
    return host(args);
  }) as Request;
  const guest=guestAgentTransport(request,request);
  const socket=guest.createSocket(frame,status);
  socket.connect();
  return {guest,host,socket,frame,status,gesture,lifecycle,sdk,principal};
}

afterEach(()=>{
  Socket.all=[];
  vi.useRealTimers();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

it('reports real synchronous WS acceptance, forwards callbacks and reconnects without replaying writes',async()=>{
  vi.useFakeTimers();
  const {socket,frame,status,lifecycle}=setup();
  const ws=Socket.all[0];
  expect(new URL(ws.url).pathname).toBe('/api/v1/ws');
  expect(await socket.send(subscribe)).toBe(false);
  expect(await socket.send(command)).toBe(false);
  ws.open();
  expect(status).toHaveBeenCalledWith(true);
  expect(ws.send.mock.calls).toEqual([[JSON.stringify(subscribe)]]);
  ws.send.mockImplementationOnce(()=>{throw Error();});
  expect(await socket.send(command)).toBe(false);
  expect(await socket.send(command)).toBe(true);
  expect(JSON.parse(ws.send.mock.calls.at(-1)![0])).toEqual(command);
  const event={wire:'stream_frame',session_id:'one',frame:{delta:'text'}};
  ws.onmessage!({data:JSON.stringify(event)});
  expect(frame).toHaveBeenCalledWith(event);
  ws.close();
  expect(status).toHaveBeenLastCalledWith(false);
  expect(await socket.send(command)).toBe(false);
  await vi.advanceTimersByTimeAsync(1000);
  const next=Socket.all[1];
  next.open();
  expect(next.send).not.toHaveBeenCalled();
  expect(status).toHaveBeenLastCalledWith(true);
  lifecycle.abort();
  expect(next.readyState).toBe(3);
  expect(await socket.send(command)).toBe(false);
  expect(vi.getTimerCount()).toBe(0);
});

it('retires prior sockets and rejects stale, duplicate or malformed commands and changes of owner',async()=>{
  const {guest,socket,host,principal,lifecycle}=setup();
  const ws=Socket.all[0];
  ws.open();
  expect(await socket.send(command)).toBe(true);
  expect(await host(['send',1,1,command])).toBe(false);
  expect(await host(['send',1,2,{...command,type:'other'}])).toBe(false);
  expect(await host(['send',1,3,{...command,operation_id:undefined}])).toBe(false);
  expect(ws.send).toHaveBeenCalledOnce();
  const second=guest.createSocket(vi.fn(),vi.fn());
  second.connect();
  expect(ws.readyState).toBe(3);
  const next=Socket.all[1];
  next.open();
  expect(await socket.send(command)).toBe(false);
  expect(await host(['send',1,4,command])).toBe(false);
  socket.close();
  expect(await second.send(command)).toBe(true);
  principal.permissions.pop();
  expect(await second.send(command)).toBe(false);
  principal.user_id='two';
  expect(await second.send(subscribe)).toBe(false);
  expect(next.send).toHaveBeenCalledOnce();
  expect(next.readyState).toBe(3);
  lifecycle.abort();
});

it('requires an active gesture for host clipboard and download, checks paths, MIME and cancellation',async()=>{
  vi.useFakeTimers();
  const {gesture,sdk,guest,lifecycle}=setup();
  const copy=vi.fn();
  vi.stubGlobal('navigator',{clipboard:{writeText:copy}});
  const fetchBlob=vi.fn(async (_path:string,_signal?:AbortSignal)=>new Blob(['document'],{type:'text/html'}));
  Object.assign(sdk.routes,{fetchBlob});
  const click=vi.spyOn(HTMLAnchorElement.prototype,'click').mockImplementation(()=>{});
  const createObjectURL=vi.fn((_blob:Blob)=>'blob:test');
  vi.stubGlobal('URL',Object.assign(class extends URL {},{createObjectURL,revokeObjectURL:vi.fn()}));
  const {media}=guest;
  gesture.mockReturnValue(false);
  await expect(media.copyText('copy')).rejects.toThrow();
  await expect(media.download('/attachments/att-one','file.txt')).rejects.toThrow();
  gesture.mockReturnValue(true);
  for (const path of ['https://example.test','/sessions/one','/attachments/../file','/sessions/one/export?format=md&x=1']) {
    await expect(media.download(path,'other')).rejects.toThrow();
  }
  expect(fetchBlob).not.toHaveBeenCalled();
  expect(copy).not.toHaveBeenCalled();
  await media.copyText('copy');
  expect(copy).toHaveBeenCalledWith('copy');
  await media.download('/sessions/one/export?format=md','one.md');
  expect(createObjectURL.mock.calls[0][0].type).toBe('application/octet-stream');
  expect(click.mock.instances[0]).toMatchObject({download:'one.md'});
  const late=media.download('/attachments/att-one','file.txt');
  lifecycle.abort();
  await expect(late).rejects.toThrow();
  expect(fetchBlob.mock.calls.at(-1)?.[1]?.aborted).toBe(true);
  expect(click).toHaveBeenCalledOnce();
  vi.advanceTimersByTime(1000);
  expect(URL.revokeObjectURL).toHaveBeenCalledWith('blob:test');
});

it('returns only pagination headers and cancels per-image reads',async()=>{
  const {sdk,lifecycle}=setup();
  const host=frameRoutes(sdk,lifecycle.signal);
  const route:Request=((method,...args)=>host(method,args)) as Request;
  const guest=guestRoutes(route,route);
  const fetchWithHeaders=vi.fn(async()=>({data:[{seq:45}],headers:new Headers({
    'x-has-more':'true','x-oldest-seq':'45','authorization':'private','x-other':'hidden',
  })}));
  const fetchBlob=vi.fn((_path:string,signal:AbortSignal)=>new Promise((_,reject)=>{
    signal.addEventListener('abort',()=>reject(Error()),{once:true});
  }));
  Object.assign(sdk.routes,{fetchWithHeaders,fetchBlob});
  const path='/sessions/one/events?limit=1';
  const page=await guest.fetchWithHeaders!(path);
  expect(page.data).toEqual([{seq:45}]);
  expect([...page.headers]).toEqual([['x-has-more','true'],['x-oldest-seq','45']]);
  await expect(guest.fetchWithHeaders!(path,{method:'POST'})).rejects.toThrow();
  expect(fetchWithHeaders).toHaveBeenCalledOnce();
  const pending=new AbortController();
  const one=guest.fetchBlob!('/attachments/att-one',pending.signal);
  const two=guest.fetchBlob!('/attachments/att-two');
  pending.abort();
  await expect(one).rejects.toThrow();
  expect(fetchBlob.mock.calls[1][1].aborted).toBe(false);
  lifecycle.abort();
  await expect(two).rejects.toThrow();
});

it('keeps the real session socket exclusive to the host-selected main chat channel',async()=>{
  vi.stubGlobal('WebSocket',Socket);
  const lifetime=new AbortController();
  const host={channel:'agent',surface:'views',name:'chat'} as const;
  for (const overrides of [{channel:'agent-sidebar'},{channel:undefined},{surface:'settings'} as const,
      {name:'settings'},{pluginId:'example.ui'},{}]) {
    const port={close:vi.fn()} as unknown as MessagePort;
    const send=vi.fn();
    const sdk={pluginId,ui:{},auth:{getPrincipal:()=>({tenant_id:'t',user_id:'u',permissions:['*']})},
      ...overrides} as unknown as PluginUiSdk;
    connectFrame({...host,...overrides,sdk,props:()=>({}),send,width:vi.fn(),fail:vi.fn()},port,lifetime.signal);
    port.onmessage!(new MessageEvent('message',{data:{id:1,method:'agentTransport',args:['connect',1]}}));
    if (Object.keys(overrides).length) expect(Socket.all).toHaveLength(0);
  }
  expect(Socket.all).toHaveLength(1);
  lifetime.abort();
  expect(Socket.all[0].readyState).toBe(3);
});

it('reports missing acknowledgements as unconfirmed, even when the reply arrives after close',async()=>{
  vi.useFakeTimers();
  const replies:Array<(value:boolean)=>void>=[];
  const request=vi.fn(()=>new Promise<boolean>(resolve=>replies.push(resolve))) as Request;
  const guest=guestAgentTransport(request,vi.fn());
  const socket=guest.createSocket(vi.fn(),vi.fn());
  socket.connect();
  const timedOut=socket.send(command);
  await vi.advanceTimersByTimeAsync(10000);
  expect(await timedOut).toBe(false);
  const stopped=socket.send(command);
  socket.close();
  for (const reply of replies) reply(true);
  expect(await stopped).toBe(false);
  expect(request).toHaveBeenCalledTimes(2);
  expect(vi.getTimerCount()).toBe(0);
});

it('retains only a matching operation id when a supervision request is rejected',async()=>{
  const {sdk,lifecycle}=setup();
  const send=vi.fn();
  const port={close:vi.fn()} as unknown as MessagePort;
  Object.assign(sdk.routes,{fetch:vi.fn().mockRejectedValue({status:409,
    failure:{code:'STALE_OPERATION',operation_id:'one',reason:'hidden'}})});
  connectFrame({sdk,surface:'views',name:'chat',channel:'agent',props:()=>({}),
    fail:vi.fn(),width:vi.fn(),send},port,lifecycle.signal);
  for (const [id,path] of ['/operations/one/review?action=supervision','/operations/other','/snapshot'].entries()) {
    const data={id:id+1,method:'fetch',args:[id+1,path,'POST','{}']};
    port.onmessage!(new MessageEvent('message',{data}));
  }
  await vi.waitFor(()=>expect(send).toHaveBeenCalledTimes(3));
  const failure={code:'STALE_OPERATION'};
  expect(send.mock.calls.map(([reply])=>reply.failure)).toEqual([{...failure,operation_id:'one'},failure,failure]);
  lifecycle.abort();
});
