import { afterEach,expect,it,vi } from 'vitest';
import { renderHook,act } from '@testing-library/react';
import type { PluginUiSdk } from '@agistack/plugin-ui-sdk';
import { agentSurface } from './agentSurface';
import { agentRecovery } from './agentRecovery';
import { placement, menuClip } from '@/plugins/packages/ChatSurface';
import { useStorageRisks } from '@/host/notifications/storage';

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

it('clips sibling documents under the add menu and the mode picker inside its scrollport',()=>{
  const menu={x:20,y:80,width:300,height:180};
  const box=placement({left:40,top:100,width:100,height:26,menu,limit:120});
  expect(box.limit).toBe(120);
  expect(menuClip('toolbar',box)).toBe('inset(100%)');
  expect(menuClip('mode',box)).toBe("path('M0 0h100v26h-100Z')");
  expect(menuClip('mode',{...box,top:40})).toBe('inset(100%)');
  expect(menuClip('workspace',{...box,top:70})).toBe("path('M0 0h100v10h-100Z')");
  expect(placement({...box,menu:{...menu,y:Infinity},limit:-1}).menu).toBeUndefined();
  expect(placement({...box,limit:'100vw'}).limit).toBeUndefined();
});

it('takes only streaming state from the conversation outlet and clips it to the reserved area',()=>{
  const box = placement({left:10,top:120,width:520,height:96,isStreaming:true,sessionId:'untrusted'});
  expect(box).toMatchObject({isStreaming:true});
  expect(box).not.toHaveProperty('sessionId');
  expect(placement({...box,isStreaming:'true'}).isStreaming).toBeUndefined();
  expect(menuClip('conversation', box)).toBe("path('M0 0h520v96h-520Z')");
  expect(menuClip('conversation', {...box,height:0})).toBe('inset(100%)');
});

it('keeps a growing plan document out of the composer until chat reserves its height',()=>{
  const box={left:18,top:850,width:640};
  for (const name of ['todos','review'] as const) {
    expect(menuClip(name,{...box,height:0})).toBe('inset(100%)');
    expect(menuClip(name,{...box,height:48})).toBe("path('M0 0h640v48h-640Z')");
  }
  expect(menuClip('mode',{...box,height:40})).toBe('inset(100%)');
});

it('reports oversized drafts after earlier writes settle and clears only on a later save',async()=>{
  const recovery=vi.fn().mockResolvedValue({draft:'',operations:[]});
  vi.stubGlobal('agistackDesktop',{recovery});
  const sdk={pluginId:'agistack.agent-runtime',auth:{getPrincipal:()=>({tenant_id:'t',user_id:'u'})}} as PluginUiSdk;
  const view=renderHook(useStorageRisks);
  const risk=()=>view.result.current.find(row=>row.session==='large')?.draft;
  await act(async()=>{
    const previous=agentRecovery(sdk,['draft','large','first']);
    await agentRecovery(sdk,['draft','large','x'.repeat(262145)]);
    await previous;
  });
  expect(recovery).toHaveBeenCalledTimes(1);
  expect(risk()).toBe(true);
  await act(async()=>{await agentRecovery(sdk,['draft','large','x'.repeat(262144)]);});
  expect(recovery).toHaveBeenCalledTimes(2);
  expect(risk()).toBeUndefined();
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
