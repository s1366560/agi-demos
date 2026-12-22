import { afterEach,expect,it,vi } from 'vitest';
import type { PluginUiSdk } from '@agistack/plugin-ui-sdk';
import { agentSurface } from './agentSurface';
import { agentRecovery } from './agentRecovery';
import { placement } from '@/plugins/packages/ChatSurface';

afterEach(()=>{localStorage.clear();vi.unstubAllGlobals();});

it('drops stale navigation replies and detaches the projected session on disconnect',async()=>{
  const chat=agentSurface(()=>null)!;
  const first=new AbortController();
  const next=new AbortController();
  const post=vi.fn();
  chat.connect(post,first.signal);
  chat.sessions({activeSessionId:'s',sessions:['s'],sessionSummaries:{s:{title:'one'}},sessionStatusById:{s:'running'}});
  chat.project({sessionId:'s',projections:{},teamTasks:[]});
  expect(chat.activeSession.getWorkspaceSummary()?.title).toEqual('one');
  expect(chat.read().sessionStatusById.s).toBe('running');
  const old=chat.invoke('select','s');
  first.abort();
  await expect(old).rejects.toThrow();
  expect(chat.activeSession.getSnapshot().sessionId).toBeNull();
  expect(chat.read().sessions).toEqual([]);
  chat.connect(post,next.signal);
  const current=chat.invoke('search','q');
  chat.result(post.mock.calls[0][0].id,true,['stale']);
  chat.result(post.mock.calls[1][0].id,true,['live']);
  await expect(current).resolves.toEqual(['live']);
  next.abort();
});

it('persists only validated timeline choices and keeps existing settings',()=>{
  localStorage.setItem('agistack.timeline.density','compact');
  const chat=agentSurface(()=>null)!;
  expect(chat.timeline().timelineDensity).toBe('compact');
  chat.preferences({timelineDensity:'verbose',autoCollapseTurns:false,foldedReplies:'unsafe',other:'value'});
  expect(chat.timeline()).toEqual({timelineDensity:'verbose',autoCollapseTurns:false,foldedReplies:'all',collapseTiming:'on_completion'});
  expect(localStorage.getItem('agistack.timeline.other')).toBeNull();
  expect(agentSurface(()=>null)?.timeline()).toEqual(chat.timeline());
});

it('keeps style, document and callback fields outside the placement contract',()=>{
  expect(placement({left:10,top:4,width:22,position:'fixed',zIndex:9999,draftMode:'other'}))
    .toEqual({left:10,top:4,width:22});
  for(const width of [NaN,Infinity,-1,'200px',32768]) expect(()=>placement({top:0,left:0,width})).toThrow();
});

it('binds recovery to the authenticated owner and stores only supported operation fields',async()=>{
  const recovery=vi.fn().mockResolvedValue({draft:'',operations:[{id:'op',kind:'send'}]});
  vi.stubGlobal('agistackDesktop',{recovery});
  const sdk={pluginId:'agistack.agent-runtime',auth:{getPrincipal:()=>({tenant_id:'t',user_id:'u'})}} as PluginUiSdk;
  expect(()=>agentRecovery({...sdk,pluginId:'another'},['load','s'])).toThrow();
  expect(()=>agentRecovery(sdk,['remember','s',{kind:'other',id:'op'}])).toThrow();
  expect(recovery).not.toHaveBeenCalled();
  await agentRecovery(sdk,['remember','s',{id:'op',kind:'send',text:'draft',owner:'other',irrelevant:true},true]);
  expect(recovery).toHaveBeenCalledWith(JSON.stringify([JSON.stringify(['t','u','default']),sdk.pluginId,'s']),
    {put:{id:'op',kind:'send',text:'draft'},clearMatchingDraft:true});
});
