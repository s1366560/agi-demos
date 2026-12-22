import { act, cleanup, renderHook } from '@testing-library/react';
import { afterEach, expect, it, vi } from 'vitest';
import type { UiLeaseDto } from '@/generated/UiLeaseDto';
import { createPluginUiSdk, disposePluginUiSdk } from '@/host/PluginUiSdk';
import { useSkillsCommands } from './SkillsCommands';

const id = 'agistack.skills-rules';
function fixture() {
  const lease = { plugin_id:id, lease_id:crypto.randomUUID(), generation:'a',
    graph:{plugins:[{plugin_id:id}]}} as UiLeaseDto;
  const sdk = createPluginUiSdk(id, { lease, generation:lease.generation, pageLease:true,
    getActivePlugins:()=>[id], getPrincipal:()=>null, navigate:vi.fn(), notify:vi.fn() });
  return {sdk,lease};
}
afterEach(() => { cleanup(); vi.unstubAllGlobals(); });

it('pins slash suggestions to the current skills lease and serializes only selected, mounted folders', async () => {
  const {sdk,lease} = fixture();
  const fetch = vi.fn(async (_url:string, _init:RequestInit) => Response.json([{name:'example'}]));
  vi.stubGlobal('fetch',fetch);
  const {result,rerender} = renderHook((ticket:UiLeaseDto) => useSkillsCommands(sdk,ticket),{initialProps:lease});
  const folder = {source_root:'/repo',path:'/repo',branch:'main',head:null};
  const draft = {workspace_id:'group',revision:4,folders:[folder]};
  const {listSkills} = result.current;
  expect(await listSkills(null)).toEqual([{name:'example'}]);
  await listSkills(null,null);
  await listSkills(null,{...draft,folders:[{...folder,mode:'new'}]});
  await listSkills(null,{...draft,folders:[folder,{...folder,mode:'new'}]});
  expect(fetch.mock.calls.map(([url])=>url)).toEqual(['','?workspace=none','?workspace=none',
    '?' + new URLSearchParams({selection:JSON.stringify(draft)})].map(query=>'/api/v1/p/'+id+'/skills'+query));
  for (const [,init] of fetch.mock.calls) {
    expect(new Headers(init.headers).get('x-agistack-ui-lease')).toBe(lease.lease_id);
  }
  expect(await listSkills('unrelated')).toEqual([]);
  rerender({...lease,lease_id:'other'});
  expect(await result.current.listSkills(null)).toEqual([]);
  expect(fetch).toHaveBeenCalledTimes(4);
});

it('refreshes the current session on skills.changed and unsubscribes on replacement', async () => {
  const {sdk,lease} = fixture();
  const stop = vi.fn();
  const subscribe = vi.spyOn(sdk.events,'subscribe').mockReturnValue(stop);
  vi.spyOn(sdk.scope,'getSnapshot').mockReturnValue({...sdk.scope.getSnapshot(),sessionId:'S&A'});
  const fetch = vi.fn(async (_url:string, _init:RequestInit) => Response.json([{name:'current'}]));
  vi.stubGlobal('fetch',fetch);
  const {result,rerender} = renderHook((ticket?:UiLeaseDto) => useSkillsCommands(sdk,ticket),{initialProps:lease});
  expect(subscribe.mock.calls[0][0]).toBe('skills.changed');
  const first = result.current.skillsRevision;
  act(()=>subscribe.mock.calls[0][1]({} as never));
  expect(result.current.skillsRevision).toBe(first+1);
  expect(await result.current.listSkills('S&A')).toEqual([{name:'current'}]);
  expect(fetch.mock.calls[0][0]).toBe('/api/v1/p/'+id+'/skills?session_id=S%26A');
  rerender({...lease,generation:'replacement'});
  expect(stop).toHaveBeenCalledOnce();
  disposePluginUiSdk(sdk);
});
