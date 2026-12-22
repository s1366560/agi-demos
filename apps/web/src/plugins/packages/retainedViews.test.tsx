import { cleanup, render, screen } from '@testing-library/react';
import { afterEach, expect, it, vi } from 'vitest';
import type { PluginUiSdk } from '@agistack/plugin-ui-sdk';
import type { UiLeaseDto } from '@/generated/UiLeaseDto';
import { guestHydration } from '@/host/frame/guestHydration';
import { RetainedViews, retainedView, tabMessages, toolHydration } from './retainedViews';

afterEach(cleanup);

const id = 'demo.changes';
const lease = {plugin_id:id,lease_id:'lease-a',assembly:{slots:[
  {plugin_id:id,slot:'rightbar.tab.body',title:'rightbar.tab.changes',description:'rightbar.description.changes'},
  {plugin_id:'other',slot:'rightbar.tab.body',title:'rightbar.tab.other',description:'rightbar.description.other'},
]}} as unknown as UiLeaseDto;

it('keeps private providers alive while detaching their offscreen views',()=>{
  const sdk = {pluginId:id} as PluginUiSdk;
  const Frame = ({sdk:owner,viewMounted}:{sdk:PluginUiSdk;viewMounted:boolean}) => {
    expect(owner).toBe(sdk);
    return <article>{viewMounted && <span>Changes</span>}</article>;
  };
  const view = retainedView({id,loaded:{component:Frame},lease},'changes',{mountWhenVisible:true})!;
  const tree = (active:string) => <RetainedViews views={[view]} active={active} makeSdk={()=>sdk} onReconnect={undefined}/>;
  const ui = render(tree('host:plugins'));
  const background = screen.getByRole('article',{hidden:true});
  expect(screen.queryByText('Changes')).toBeNull();
  ui.rerender(tree(view.view));
  expect(screen.getByRole('article')).toBe(background);
  expect(screen.getByText('Changes')).toBeVisible();
  ui.rerender(tree('host:plugins'));
  expect(screen.queryByText('Changes')).toBeNull();
  expect(background.isConnected).toBe(true);
});

it('forwards only the active session invalidation across late boot and lease rotation',async()=>{
  let sessionId = 'B';
  const sdk = {scope:{getSnapshot:()=>({sessionId})}} as PluginUiSdk;
  const refresh = vi.fn(async (_session:string)=>{});
  const bindings = { useHydration:()=>new Map([['present_deliverable',refresh]]) };
  const {Hydration,hydrate} = guestHydration({sdkVersion:1,ports:{version:1,bindings}},'useHydration',sdk);
  const source = toolHydration('present_deliverable');
  const invalidate = source.useDeliverablesHydration().get('present_deliverable')!;
  await invalidate('A');
  await invalidate('B');
  const stop = source.onHydrate(hydrate);
  expect(refresh).not.toHaveBeenCalled();
  const ui = render(<Hydration/>);
  expect(refresh.mock.calls).toEqual([['B']]);
  sessionId = 'C';
  await invalidate('B');
  hydrate('other','C');
  expect(refresh).toHaveBeenCalledOnce();
  await invalidate('C');
  expect(refresh.mock.calls).toEqual([['B'],['C']]);
  stop();
  await invalidate('C');
  expect(refresh).toHaveBeenCalledTimes(2);
  ui.unmount();
});

it('accepts only bounded tab labels belonging to the page lease',()=>{
  expect(tabMessages(lease,{en:{
    'rightbar.tab.changes':'Changes','rightbar.description.changes':'a'.repeat(161),
    'rightbar.tab.other':'Other','notice.error':'Error',
  }})).toEqual({en:{'rightbar.tab.changes':'Changes'}});
});
