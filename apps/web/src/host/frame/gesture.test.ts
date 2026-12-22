import { afterEach, expect, it, vi } from 'vitest';
import type { PluginUiSdk } from '@agistack/plugin-ui-sdk';
import { connectFrame } from './bridge';
import { frameGestures } from './gesture';
import { openChatLink } from './chatLinks';

function setup(channel='agent-sidebar') {
  vi.useFakeTimers();
  const activation={isActive:true};
  vi.stubGlobal('navigator',{userActivation:activation});
  const lifetime=new AbortController();
  const port={close:vi.fn()} as unknown as MessagePort;
  const frame=document.createElement('iframe');
  document.body.append(frame);
  const endpoint=vi.fn();
  const sdk={pluginId:'agistack.agent-runtime',auth:{getPrincipal:()=>null},ui:{}} as unknown as PluginUiSdk;
  connectFrame({sdk,surface:'views',name:'chat',channel,endpoint,props:()=>({}),send:vi.fn(),
    width:vi.fn(),fail:vi.fn(),gesture:()=>document.activeElement===frame && activation.isActive},port,lifetime.signal);
  const request=(name:string)=>port.onmessage!(new MessageEvent('message',{data:{method:'channel',args:[name,[]]}}));
  return {request,endpoint,frame,lifetime,activation};
}

afterEach(()=>{
  vi.useRealTimers();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  document.querySelectorAll('iframe').forEach(frame=>frame.remove());
});

it('defers chat links until the initiating agent frame has focus',()=>{
  const {request,endpoint,frame}=setup('agent');
  request('externalLink');
  expect(endpoint).not.toHaveBeenCalled();
  frame.focus();
  vi.advanceTimersByTime(60);
  expect(endpoint).toHaveBeenCalledWith('externalLink',[],true);
});

it('opens absolute web links without a referrer or opener and rejects other destinations',()=>{
  const open=vi.spyOn(window,'open').mockReturnValue(null);
  for (const href of [null,{},'','/relative','#section','//example.org','http://','file:///test',
    'data:text/plain,example','javascript:void(0)','https://user@example.org','https://example.org/\n']) {
    openChatLink(href);
  }
  expect(open).not.toHaveBeenCalled();
  openChatLink('https://example.org/guide?q=a#b');
  openChatLink('http://example.org/');
  expect(open.mock.calls).toEqual([
    ['https://example.org/guide?q=a#b','_blank','noopener,noreferrer'],
    ['http://example.org/','_blank','noopener,noreferrer'],
  ]);
});

it('reveals a measured composer popup only after focus and never after the following close',()=>{
  const {frame,activation,lifetime}=setup();
  const focused=()=>document.activeElement===frame && activation.isActive;
  const deliver=frameGestures(lifetime.signal,focused);
  const popover=vi.fn();
  for (const height of [200,240,0]) deliver('popup',height,()=>popover(height,focused()),vi.fn());
  expect(popover).not.toHaveBeenCalled();
  frame.focus();
  vi.advanceTimersByTime(120);
  expect(popover.mock.calls).toEqual([[200,true],[240,true],[0,true]]);
});

it('handles a cross-process click arriving just before focus, without holding independent messages',()=>{
  const {request,endpoint,frame}=setup();
  request('select');
  request('search');
  expect(endpoint.mock.calls).toEqual([['search',[],false]]);
  frame.focus();
  vi.advanceTimersByTime(60);
  expect(endpoint).toHaveBeenLastCalledWith('select',[],true);
});

it('delivers a menu action before its close even when both precede focus',()=>{
  const {request,endpoint,frame}=setup('agent-menu');
  request('rename');
  request('close');
  expect(endpoint).not.toHaveBeenCalled();
  frame.focus();
  vi.advanceTimersByTime(60);
  expect(endpoint.mock.calls).toEqual([['rename',[],true],['close',[],true]]);
});

it('waits for the layout gesture before saving, while leaving dock measurements alone',()=>{
  const {request,endpoint,frame}=setup('layout');
  request('snapshot');
  request('showLayers');
  request('save');
  expect(endpoint.mock.calls).toEqual([['snapshot',[],false]]);
  frame.focus();
  vi.advanceTimersByTime(60);
  expect(endpoint.mock.calls.slice(1)).toEqual([['showLayers',[],true],['save',[],true]]);
});

it('does not acquire activation after receipt, retry after timeout or forward after disposal',()=>{
  const {request,endpoint,lifetime,activation,frame}=setup();
  activation.isActive=false;
  request('select');
  activation.isActive=true;
  expect(endpoint).toHaveBeenLastCalledWith('select',[],false);
  request('new');
  vi.advanceTimersByTime(120);
  expect(endpoint).toHaveBeenLastCalledWith('new',[],false);
  request('menu');
  activation.isActive=false;
  frame.focus();
  vi.advanceTimersByTime(60);
  expect(endpoint).toHaveBeenLastCalledWith('menu',[],false);
  frame.blur();
  activation.isActive=true;
  request('select');
  lifetime.abort();
  frame.focus();
  vi.advanceTimersByTime(60);
  expect(endpoint).toHaveBeenCalledTimes(3);
  expect(vi.getTimerCount()).toBe(0);
});
