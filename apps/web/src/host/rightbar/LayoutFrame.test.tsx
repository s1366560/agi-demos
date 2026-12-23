import { act, cleanup, render } from '@testing-library/react';
import { afterEach, expect, it, vi } from 'vitest';
import type { PluginUiSdk, RightbarEntry, RightbarLayoutProps } from '@agistack/plugin-ui-sdk';
import type { FrameChannel } from '../frame/channel';
import { LayoutFrame } from './LayoutFrame';

afterEach(()=>{
  cleanup();
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

it('retains an attached stream across a resize without keeping hidden seats interactive',()=>{
  vi.useFakeTimers();
  vi.stubGlobal('ResizeObserver',class { observe() {} disconnect() {} });
  const right=document.createElement('div');
  right.getBoundingClientRect=()=>new DOMRect(0,0,360,400);
  let endpoint:FrameChannel['request'];
  function Frame({channel}:{channel:FrameChannel}) {
    endpoint=channel.request;
    return null;
  }
  const entry={id:'sample:terminal',locations:['right']} as RightbarEntry;
  const port:RightbarLayoutProps={
    storageKey:'test',sessionId:'one',entries:[entry],right,bottom:null,overlay:null,
    bind:()=>()=>{},present:()=>{},
    renderTab:(_,props)=><output data-attached={props.visible}/>,
  };
  const sdk={pluginId:'example.layout'} as PluginUiSdk;
  const {container}=render(<LayoutFrame Frame={Frame} sdk={sdk} props={port}/>);
  function report(width:number,visible=true) {
    const seat={x:0,y:0,width,height:300,entry:entry.id,region:'right',layer:0,surface:'body',
      tab:{id:'a',revision:1,visible}};
    act(()=>{endpoint!('snapshot',[{seats:[seat],layers:[]}],false);});
  }
  report(0);
  const output=container.querySelector('output')!;
  expect(output.dataset.attached).toBe('false');
  report(320);
  expect(output.dataset.attached).toBe('true');
  report(0);
  expect(output.closest('[data-host-tab]')).toHaveAttribute('inert');
  expect(output.dataset.attached).toBe('true');
  act(()=>{vi.advanceTimersByTime(50);});
  report(280);
  act(()=>{vi.advanceTimersByTime(300);});
  expect(output.isConnected).toBe(true);
  expect(output.dataset.attached).toBe('true');
  report(0);
  act(()=>{vi.advanceTimersByTime(300);});
  expect(output.dataset.attached).toBe('false');
  report(300);
  report(300,false);
  expect(output.dataset.attached).toBe('false');
});
