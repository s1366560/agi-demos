import { cleanup, renderHook, waitFor } from '@testing-library/react';
import { afterEach, expect, it, vi } from 'vitest';
import type { PluginUiSdk } from '@agistack/plugin-ui-sdk';
import type { UiAssemblyDto } from '@/generated/UiAssemblyDto';
import * as http from '@/services/httpBase';
import { NotificationStore } from '../notifications/store';
import { pendingClient, usePendingNotifications } from '../notifications/pending';
import { connectFrame } from './bridge';

afterEach(() => { cleanup(); vi.restoreAllMocks(); });

function bridge(surface: 'settings'|'views'|'slot', ui = {}, props = {}) {
  const lifecycle = new AbortController();
  const port = { close: vi.fn() } as unknown as MessagePort;
  const send = vi.fn();
  connectFrame({
    surface, name:'records', props:()=>props, send, width:vi.fn(),fail:vi.fn(),
    sdk:{pluginId:'demo',ui} as PluginUiSdk,
  },port,lifecycle.signal);
  const message = (method:string,...args:unknown[]) =>
    port.onmessage!(new MessageEvent('message',{data:{method,args}}));
  return { close:()=>lifecycle.abort(), message, send };
}

const assembly: UiAssemblyDto = {
  active_plugins: ['demo'], plugin_generations: {demo:'g1'}, sandbox_plugins: ['demo'],
  notification_policies: {demo:{
    granted:false, types:['action_required'], actions:['open_record'], reasons:['check'], pending_source:'/pending',
  }},
  views:['records','other'].map(id=>({
    plugin_id:'demo',plugin_name:'Demo',full_view_id:'demo:'+id,asset_url:null,module_url:null,
    view:{id,title:id,description:'',icon:'',nav_group:'',order:1,chrome:'standard',
      renderer:'client_module',entry:'ui/client.mjs',declarative_spec:null},
  })),commands:[],slots:[],settings_sections:[],
};

it('only dispatches the selected host record to its matching live view and never on re-registration',async()=>{
  const store = new NotificationStore();
  const lifetime = new AbortController();
  const sdk = pendingClient(store,'demo','g1',lifetime.signal);
  const fetch = vi.spyOn(http,'pluginFetch').mockResolvedValue({
    items:['records','other'].map((name,i)=>({
      id:'opaque-'+i,sequence:i,revision:3,reason:'check',view_id:'demo:'+name,
    })),
  });
  const navigate = vi.fn();
  renderHook(()=>usePendingNotifications(assembly,{
    tenant_id:'t',user_id:'u',permissions:['demo:read'],email:'',role:'viewer',auth_method:'local',
  },store,navigate));
  await waitFor(()=>expect(store.read().current).toHaveLength(2));
  const frame = bridge('views',sdk);
  const other = bridge('slot',sdk);
  const row = (id:string)=>store.read().current.find(item=>item.viewId==='demo:'+id)!;
  frame.message('pendingListen',1);
  frame.message('pendingListen',2);
  frame.message('pendingStop',1);
  other.message('pendingListen',3);
  other.message('pendingVisible',3,['opaque-1']);
  frame.message('pendingVisible',2,['opaque-0','opaque-1']);
  expect(row('records').suppressWhenVisible).toBe(true);
  expect(row('other').suppressWhenVisible).toBe(false);
  await row('other').action!.run();
  expect(navigate).toHaveBeenCalledWith('demo:other');
  expect(frame.send).not.toHaveBeenCalled();
  const original = row('records').action!;
  const failed = original.run();
  expect(frame.send).toHaveBeenCalledWith({type:'pending',token:2,request:1,args:['opaque-0',3]});
  frame.message('pendingResult',1,1,true);
  frame.message('pendingResult',2,1,false);
  await expect(failed).rejects.toThrow('Pending record unavailable');
  const retry = original.run();
  frame.message('pendingResult',2,1,false);
  frame.message('pendingResult',2,2,true);
  await retry;
  vi.useFakeTimers();
  try {
    const timeout = expect(original.run()).rejects.toThrow('Pending record unavailable');
    await vi.advanceTimersByTimeAsync(30000);
    await timeout;
    expect(store.read().current).toHaveLength(2);
    const stale = original.run();
    frame.close();
    frame.message('pendingResult',2,4,false);
    await stale;
    expect(vi.getTimerCount()).toBe(0);
  } finally {
    vi.useRealTimers();
  }
  await original.run();
  expect(frame.send).toHaveBeenCalledTimes(4);
  expect(other.send).not.toHaveBeenCalled();
  expect(row('records').suppressWhenVisible).toBe(false);
  expect(fetch).toHaveBeenCalledOnce();
  other.close();
  lifetime.abort();
});

it('only forwards typed setting status changes, host-injected open and current view close',()=>{
  const reportIssue = vi.fn(), open = vi.fn(), onCloseView = vi.fn();
  const props = {host:{onCloseView},reportIssue,open};
  for (const surface of ['views','settings','slot'] as const) {
    const frame = bridge(surface,{},props);
    frame.message('reportIssue','write',true);
    frame.message('reportIssue','write',false);
    frame.message('reportIssue','other',true);
    frame.message('reportIssue','read','payload');
    frame.message('open');
    frame.message('close');
    frame.close();
    frame.message('open');
    frame.message('close');
  }
  expect(reportIssue.mock.calls).toEqual([['write',true],['write',false]]);
  expect(open).toHaveBeenCalledOnce();
  expect(onCloseView).toHaveBeenCalledOnce();
});

it('only focuses the originating tab once after a user opens its notification',()=>{
  const publishNotice = vi.fn(), focus = vi.fn();
  const frame = bridge('slot',{publishNotice},{focus});
  frame.message('publish',{id:'failure',title:'Failed',action:{id:'open_record',label:'Open tab',token:7}});
  expect(publishNotice).toHaveBeenCalledOnce();
  frame.message('focus',7);
  expect(focus).not.toHaveBeenCalled();
  publishNotice.mock.calls[0][0].action.run();
  frame.message('focus',5);
  expect(focus).not.toHaveBeenCalled();
  frame.message('focus',7,'other');
  frame.message('focus',7);
  expect(focus.mock.calls).toEqual([[]]);
  frame.close();
});
