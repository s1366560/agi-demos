import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { StrictMode, useState, type ComponentProps } from 'react';
import { afterEach, expect, it, vi } from 'vitest';
import * as planUi from '@agistack/plan-todo-ui';
import type { HostRuntimeBridgeApi } from '@agistack/plugin-ui-sdk';
import type { UiLeaseDto } from '@/generated/UiLeaseDto';
import { createPluginUiSdk } from './PluginUiSdk';
import { SessionPackage, useSessionPackage } from './SessionPackage';

afterEach(() => {cleanup();vi.unstubAllGlobals();});
const id = 'agistack.plan-todo';
const runtime = {notify:vi.fn()} as unknown as HostRuntimeBridgeApi;
type Item = ComponentProps<typeof SessionPackage>['item'];
function item(sid:string):Item {
  const lease = {plugin_id:id,lease_id:sid+'-lease',generation:sid+'-generation',
    graph:{plugins:[{plugin_id:id,rev:'a'.repeat(64)}]}} as UiLeaseDto;
  return {id,lease,bound:true,scoped:true,loaded:{exports:planUi}} as Item;
}

function Chat() {
  const [n,set] = useState(0);
  const current=useSessionPackage(id);
  const {sdk}=planUi.usePlan();
  return <>
    <button type="button" onClick={() => set(n+1)}>draft {n}</button>
    <output>{sdk?.execution?.id}</output>
    <planUi.PlanReviewCard/>
    <planUi.ModeToggle/>
    {current && <planUi.PlanPreviewTab sdk={current.sdk} host={{onOpenFile:vi.fn()}}/>}
  </>;
}

it('shares one authorized SDK across the provider, card and plan tab without remounting the chat',async()=>{
  const fetch = vi.fn(async (path:string, init:RequestInit) => {
    const sid=path.split('/sessions/')[1].split('/')[0];
    const headers = new Headers(init.headers);
    expect(headers.get('x-agistack-ui-lease')).toBe(sid+'-lease');
    expect(headers.get('x-agistack-plugin-generation')).toBe(sid+'-generation');
    if (path.endsWith('/mode')) return Response.json({mode:'plan'});
    if (path.endsWith('/todos')) return Response.json([{id:'1',content:'check '+sid,status:'pending'}]);
    return Response.json({title:sid,session_id:sid,status:'pending_approval',version:7,content_markdown:'read '+sid});
  });
  vi.stubGlobal('fetch',fetch);
  function tree(sid:string) {
    const snapshot={sessionId:sid,projections:{},teamTasks:[]};
    const source = {getSnapshot:()=>snapshot,subscribe:()=>()=>{},getWorkspaceSummary:()=>undefined};
    return <StrictMode><SessionPackage session={sid} item={item(sid)} runtime={runtime}
      makeSdk={(pluginId,lease) => createPluginUiSdk(pluginId,{notify:vi.fn(),navigate:vi.fn(),getPrincipal:()=>null,
        generation:lease?.generation,lease,sources:{session:source}})}>
      <Chat/>
    </SessionPackage></StrictMode>;
  }
  const view=render(tree('A'));
  await waitFor(() => expect(screen.getByTestId('plan-review-card').textContent).toContain('read A'));
  expect(screen.getByTestId('rightbar-plan-tab').textContent).toContain('check A');
  expect(screen.getByText('A-lease')).toBeTruthy();
  fireEvent.click(screen.getByText('draft 0'));
  await act(async()=>view.rerender(tree('B')));
  await waitFor(() => expect(screen.getByTestId('plan-review-card').textContent).toContain('read B'));
  expect(screen.queryByText('A-lease')).toBeNull();
  expect(screen.getByText('B-lease')).toBeTruthy();
  expect(screen.getByText('draft 1')).toBeTruthy();
});
