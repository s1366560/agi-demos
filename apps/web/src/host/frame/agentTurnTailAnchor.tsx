import { useLayoutEffect, useRef } from 'react';
import type { GuestEnvironment } from './channel';
import { box, intersect, type Box } from './layoutGeometry';

// A fixed reservation avoids scroll jumps when a session extension loads.
export const turnTailHeight=160;
type Observer=(node:HTMLElement,read:(menu?:Box)=>void)=>()=>void;

export function turnTailAnchor(send:GuestEnvironment['send'],observe:Observer) {
  return function TurnTail({ticket,value}:{ticket:string;value:unknown}) {
    const ref=useRef<HTMLDivElement>(null);
    const turn=(value as {turn?:{turn?:unknown}})?.turn?.turn;
    const valid=typeof turn==='number' && Number.isSafeInteger(turn) && turn>=0;
    useLayoutEffect(()=>{
      const node=ref.current;
      const viewport=node?.closest('.chat-scroll-pane');
      if (!node || !viewport || !valid) return;
      let last='';
      let mounted=false;
      const stop=observe(node,menu=>{
        const area=box(node.getBoundingClientRect());
        const pane=box(viewport.getBoundingClientRect());
        const visible=intersect(pane,area);
        const next=visible.width>0 && visible.height>0 ? {area,pane,menu} : false;
        const key=next ? JSON.stringify(next) : '';
        if (key===last) return;
        last=key;
        mounted=true;
        // The original turn may contain private text, tool data and callbacks.
        // Its number is the sole identity needed by the host slot.
        send('tail',ticket,turn,next);
      });
      return ()=>{stop();if(mounted)send('tail',ticket,turn,null);};
    },[ticket,turn,valid]);
    return valid ? <div ref={ref} data-host-slot="turnTail"
      style={{width:'100%',height:turnTailHeight,flex:'none'}}/> : null;
  };
}
