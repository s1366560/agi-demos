import { cleanup, renderHook } from '@testing-library/react';
import { afterEach, expect, it, vi } from 'vitest';
import type { PrincipalDto } from '@/generated/PrincipalDto';
import type { UiAssemblyDto } from '@/generated/UiAssemblyDto';
import type { UiLeaseDto } from '@/generated/UiLeaseDto';
import { NotificationStore } from '../notifications/store';
import { useHostPluginSdk } from '../useHostPluginSdk';
import { forSettingsEditor } from '../PluginUiSdk';
import { skillsFrame, useSkillsPage } from './skillsPage';

const id = 'agistack.skills-rules';
const assembly: UiAssemblyDto = {
  active_plugins:[id],plugin_generations:{[id]:'live'},views:[],slots:[],commands:[],settings_sections:[],
  notification_policies:{[id]:{granted:true,types:['notice'],actions:['open_record'],reasons:[]}},
};
const lease = {plugin_id:id,generation:'page',lease_id:crypto.randomUUID(),assembly,
  graph:{plugins:[{plugin_id:id}]}} as UiLeaseDto;
const pages = new Map([[id,lease]]);
const issue = {id:'skills-workspace',title:'Refresh',action:{id:'open_record',label:'Open',run:vi.fn()}};

function fixture() {
  const store = new NotificationStore();
  store.configure(assembly,()=>true);
  const open = vi.fn();
  const render = renderHook((user:string)=>{
    const principal:PrincipalDto = {tenant_id:'team',user_id:user,email:'',role:'member',permissions:[],auth_method:'jwt'};
    const make = useHostPluginSdk([id],principal,vi.fn(),vi.fn(),vi.fn(),assembly.plugin_generations,
      undefined,undefined,pages,undefined,store);
    const sdk = make(id);
    useSkillsPage(sdk,open);
    return sdk;
  },{initialProps:'alice'});
  return {store,open,...render};
}

afterEach(()=>{cleanup();vi.unstubAllGlobals();});

it('drops pending writes, old actions and history on account switch even when the lease id did not change', async () => {
  const {store,open,result,rerender} = fixture();
  const old = skillsFrame(result.current,'slot','SkillsPanel',new AbortController().signal)!;
  let fail!:(error:Error)=>void;
  const writing = old.write(()=>new Promise((_,reject)=>{fail=reject;}));
  await Promise.resolve();
  old.publish(issue);
  const action = store.read().current[0].action!;
  rerender('bob');
  fail(Error('delayed'));
  await expect(writing).rejects.toThrow('delayed');
  expect(old.publish(issue)).toBe(false);
  await action.run();
  expect(open).not.toHaveBeenCalled();
  expect(store.read()).toEqual({current:[],recent:[]});
  const frame = skillsFrame(result.current,'slot','SkillsPanel',new AbortController().signal)!;
  frame.publish(issue);
  await store.read().current[0].action!.run();
  expect(open).toHaveBeenCalledOnce();
  expect(issue.action.run).not.toHaveBeenCalled();
});

it('coalesces repeated issues, respects mute and permission revocation, and never replays stale warnings', async () => {
  const {store,open,result} = fixture();
  const controller = new AbortController();
  const slot = skillsFrame(result.current,'slot','SkillsPanel',controller.signal)!;
  const editor = skillsFrame(forSettingsEditor(result.current),'settings','skills',controller.signal)!;
  vi.stubGlobal('fetch',vi.fn(async()=>Response.json([])));
  for (let n=0;n<40;n++) {
    slot.publish(issue);
    editor.publish(issue);
    expect(store.read().current).toHaveLength(1);
    await Promise.all([editor.scan(),editor.routes.fetch('/rules',{method:'GET'})]);
    expect(store.read().current).toHaveLength(0);
  }
  expect(store.read().recent).toHaveLength(30);
  editor.publish(issue);
  const previous = store.read().current[0].action!;
  store.configure(assembly,()=>false);
  editor.publish(issue);
  await previous.run();
  expect(open).not.toHaveBeenCalled();
  expect(store.read()).toEqual({current:[],recent:[]});
  store.configure(assembly,()=>true);
  expect(store.read().current).toHaveLength(0);
  const policy = assembly.notification_policies![id];
  store.configure({...assembly,notification_policies:{[id]:{...policy,granted:false}}},()=>true);
  slot.publish(issue);
  store.configure(assembly,()=>true);
  expect(store.read().current).toHaveLength(0);
});

it('serializes concurrent rescan requests and verifies only the most recent unresolved issue', async () => {
  const {store,result} = fixture();
  const slot = skillsFrame(result.current,'slot','SkillsPanel',new AbortController().signal)!;
  const editor = skillsFrame(forSettingsEditor(result.current),'settings','skills',new AbortController().signal)!;
  let finish!:()=>void;
  const run = vi.fn(()=>new Promise<void>(resolve=>{finish=resolve;}));
  const first = slot.write(run);
  const attempts = await Promise.allSettled(Array.from({length:32},()=>editor.write(run)));
  expect(attempts.every(value=>value.status==='rejected')).toBe(true);
  expect(run).toHaveBeenCalledOnce();
  finish();
  await first;
  let complete!:(r:Response)=>void;
  vi.stubGlobal('fetch',vi.fn().mockResolvedValueOnce(Response.json([]))
    .mockReturnValueOnce(new Promise<Response>(resolve=>{complete=resolve;})));
  editor.publish(issue);
  await slot.scan();
  const second = slot.routes.fetch('/rules',{method:'GET'});
  editor.publish({...issue,title:'Newer failure'});
  complete(Response.json([]));
  await second;
  expect(store.read().current.map(n=>n.title)).toEqual(['Newer failure']);
  expect(store.read().recent).toHaveLength(0);
});
