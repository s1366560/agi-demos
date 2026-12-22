import { useCallback, useMemo, useSyncExternalStore } from 'react';
import { SlotHost, useSlotRegistry } from '@/slots/SlotRegistry';
import { box, clip, intersect, valid, type Box } from './layoutGeometry';
import { turnTailHeight } from './agentTurnTailAnchor';
import './agentTurnTails.css';

const slot='conversation.chat.turnTail';
const maxMounted=32;
type Position={area:Box;clipPath:string};

function position(data:unknown):Position|undefined {
  const {area,pane,menu}=(data??{}) as {area:Box;pane:Box;menu?:Box};
  if (!valid(area) || !valid(pane) || area.height!==turnTailHeight ||
      (menu!==undefined && !valid(menu))) return;
  // Never cover the host's header. Keep the panel inside the scrollport,
  // including while the add menu is open or a turn is partially visible.
  const visible=intersect(intersect(area,pane),{x:0,y:48,width:100000,height:100000});
  const clipPath=clip([visible],menu?[menu]:[],area);
  if (clipPath!=='inset(100%)') return {area:box(area),clipPath};
}

function channel(session:string) {
  const ticket=crypto.randomUUID();
  const listeners=new Set<()=>void>();
  let seats=new Map<number,Position|null>();
  function update(next:typeof seats) {
    seats=next;
    listeners.forEach(listener=>listener());
  }
  return {
    ticket,session,
    read:()=>seats,
    subscribe(fn:()=>void){listeners.add(fn);return ()=>{listeners.delete(fn);};},
    clear:()=>update(new Map()),
    place(owner:unknown,turn:unknown,data:unknown) {
      if (owner!==ticket || typeof turn!=='number' || !Number.isSafeInteger(turn) || turn<0) return;
      const current=position(data);
      if (!current && !seats.has(turn)) return;
      const next=new Map(seats);
      if (data===null) next.delete(turn);
      else {
        // Keep a scrolled-out document alive, without letting a long session
        // create an unbounded number of live browsing contexts.
        if (!next.has(turn) && next.size>=maxMounted) {
          const parked=[...next].find(([,seat])=>!seat);
          if (!parked) return;
          next.delete(parked[0]);
        }
        next.set(turn,current??null);
      }
      update(next);
    },
  };
}

export function useTurnTails(session:string|null) {
  const registry=useSlotRegistry();
  const subscribe=useCallback((listener:()=>void)=>registry.subscribeSlot(slot,listener),[registry]);
  const enabled=useSyncExternalStore(subscribe,()=>!!session &&
    !!registry.getBucket(slot)?.entries.some(entry=>entry.boundSessionId===session));
  return useMemo(()=>enabled && session ? channel(session) : undefined,[registry,session,enabled]);
}

export function TurnTails({source}:{source:ReturnType<typeof channel>}) {
  const seats=useSyncExternalStore(source.subscribe,source.read);
  return <>{[...seats].map(([turn,seat])=>
    <div key={source.ticket+turn} data-chat-slot="turnTail" data-turn={turn} inert={!seat}
      style={{position:'absolute',display:seat?'block':'none',left:seat?.area.x,top:seat?.area.y,
        width:seat?.area.width,height:turnTailHeight,overflow:'auto',clipPath:seat?.clipPath}}>
      <SlotHost name={slot} props={{sessionId:source.session}}/>
    </div>)}</>;
}
