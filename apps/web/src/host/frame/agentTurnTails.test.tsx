import { act, fireEvent, render, screen } from '@testing-library/react';
import { afterEach, expect, it, vi } from 'vitest';
import type { EventStreamFrameDto } from '@/generated/EventStreamFrameDto';
import { hostApiClient } from '@/services/hostApiClient';
import { SlotHost, SlotRegistry, SlotRegistryProvider } from '@/slots/SlotRegistry';
import { useSessionDynamicPlugins } from '../useSessionDynamicPlugins';
import { TurnTails, useTurnTails } from './agentTurnTails';
import { turnTailAnchor, turnTailHeight } from './agentTurnTailAnchor';

const approve = vi.spyOn(hostApiClient,'approveSessionPlugin').mockResolvedValue({});
const notify=vi.fn();
const refresh=vi.fn(async()=>{});
const tail='conversation.chat.turnTail';
const row=(y:number)=>({area:{x:40,y,width:420,height:turnTailHeight},
  pane:{x:0,y:48,width:600,height:460}});

afterEach(()=>vi.clearAllMocks());

function setup(){
  const registry = new SlotRegistry();
  registry.defineSlot('conversation.composer','chain');
  registry.defineSlot(tail,'list');
  let send!:(frame:EventStreamFrameDto)=>void;
  let source:ReturnType<typeof useTurnTails>;
  function Harness({session}:{session:string|null}) {
    send=useSessionDynamicPlugins(true,session,registry,notify,refresh,true);
    source=useTurnTails(session);
    return <><SlotHost name="conversation.composer" props={{sessionId:session}}/>
      {source && <TurnTails source={source}/>}</>;
  }
  const ui=(session:string|null)=><SlotRegistryProvider registry={registry}><Harness session={session}/></SlotRegistryProvider>;
  const view=render(ui('A'));
  return {
    source:()=>source,select:(id:string|null)=>view.rerender(ui(id)),
    event:(status:string,session='A',sender='host',rev='1')=>act(()=>send({
      seq:1,event_id:'proposal',trace_id:'trace',timestamp_ms:0,
      source_plugin:sender,topic:'host.session_plugin.'+status,tenant_id:'default',
      payload:{plugin_id:'example.panel',rev,session_id:session,title:'Example',tools:[],
        ui_slot:{slot:tail,entry_id:'info',html:'<p>Only '+session+' v'+rev+'</p>',order:100}},
    })),
  };
}

it('keeps approval on the host and projects only mounted, session-scoped tails',()=>{
  const h=setup();
  expect(h.source()).toBeUndefined();
  h.event('mounted','A','example.panel');
  h.event('mounted','B');
  h.event('proposed');
  expect(h.source()).toBeUndefined();
  fireEvent.click(screen.getByTestId('session-plugin-approve-btn'));
  expect(approve).toHaveBeenCalledWith('A',{plugin_id:'example.panel',rev:'1',reason:null});
  expect(h.source()).toBeUndefined();
  h.event('mounted');
  const current=h.source()!;
  expect(current).toBeDefined();
  const place=(n:number,p:unknown)=>act(()=>current.place(current.ticket,n,p));
  place(4,row(30));
  place(5,row(240));
  const panels=()=>screen.queryAllByTestId('session-plugin-iframe');
  expect(panels()).toHaveLength(2);
  expect(panels()[0]).toHaveAttribute('sandbox','allow-scripts');
  expect(panels()[0]).toHaveAttribute('srcdoc','<p>Only A v1</p>');
  expect(panels()[0].closest('[data-chat-slot]')?.getAttribute('style')).toContain('M0 18');
  const original=panels()[0];
  place(4,false);
  expect(original.closest('[inert]')).not.toBeNull();
  place(4,row(60));
  expect(panels()[0]).toBe(original);
  place(4,null);
  expect(panels()).toHaveLength(1);
  h.event('mounted','A','host','2');
  expect(panels()[0]).toHaveAttribute('srcdoc','<p>Only A v2</p>');
  h.select('B');
  const other=h.source()!;
  expect(panels()).toHaveLength(0);
  act(()=>other.place(current.ticket,5,row(60)));
  expect(panels()).toHaveLength(0);
  act(()=>other.place(other.ticket,5,row(60)));
  expect(panels()[0]).toHaveAttribute('srcdoc','<p>Only B v1</p>');
  h.event('disposed','B');
  expect(h.source()).toBeUndefined();
  expect(panels()).toHaveLength(0);
  h.select(null);
  expect(h.source()).toBeUndefined();
});

it('bounds the tail layer and rejects malformed or out-of-pane rectangles',()=>{
  const h=setup();
  h.event('mounted');
  const source=h.source()!;
  act(()=>{
    source.place(source.ticket,-2,row(60));
    source.place(source.ticket,1,row(600));
    source.place(source.ticket,2,row(NaN));
    source.place(source.ticket,3,{...row(70),menu:{x:0,y:60,width:600,height:200}});
  });
  expect(screen.queryByTestId('session-plugin-iframe')).toBeNull();
  act(()=>{for(let i=0;i<80;i++)source.place(source.ticket,i,row(60));});
  expect(screen.queryAllByTestId('session-plugin-iframe').length).toBeLessThanOrEqual(32);
  act(()=>source.clear());
  expect(screen.queryByTestId('session-plugin-iframe')).toBeNull();
});

it('sends only the turn number and visible geometry from the opaque chat document',()=>{
  const send=vi.fn();
  let read!:()=>void;
  const Anchor=turnTailAnchor(send,(_node,measure)=>{read=measure;return ()=>{};});
  const view=render(<div className="chat-scroll-pane">
    <Anchor ticket="a" value={{turn:{turn:7,body:'private',callback:()=>{}}}}/>
  </div>);
  const marker=view.container.querySelector<HTMLElement>('[data-host-slot="turnTail"]')!;
  vi.spyOn(marker,'getBoundingClientRect').mockReturnValue(row(120).area as DOMRect);
  vi.spyOn(marker.parentElement!,'getBoundingClientRect').mockReturnValue(row(120).pane as DOMRect);
  read();
  read();
  expect(send).toHaveBeenCalledExactlyOnceWith('tail','a',7,row(120));
  view.unmount();
  expect(send).toHaveBeenLastCalledWith('tail','a',7,null);
});
