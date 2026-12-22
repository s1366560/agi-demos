import { focusSurface } from '@/host/frame/focus';
import { useLayoutEffect, useMemo, useRef, useState, type ComponentType } from 'react';
import { flushSync } from 'react-dom';
import type { PluginUiSdk, RightbarLayoutProps, RightbarNavigation, RightbarOpen, RightbarPresentation } from '@agistack/plugin-ui-sdk';
import type { FrameChannel } from '../frame/channel';
import { box, clip, empty, intersect, place, seatKey, snapshot, type Box, type LayoutState, type Region, type Seat } from '../frame/layoutGeometry';
import { layoutAccess } from '../frame/layoutAccess';
import { layoutStorage } from './layoutStorage';

type Props={Frame:ComponentType<any>;sdk:PluginUiSdk;props:RightbarLayoutProps; local?:boolean};
const bottom:FrameChannel={kind:'layout'};
export function BottomFrame({Frame,sdk,props}:{Frame:ComponentType<any>;sdk:PluginUiSdk;props:{mount:(node:HTMLDivElement|null)=>void}}) {
  return <div ref={props.mount} style={{width:'100%',height:'100%',overflow:'hidden'}}>
    <Frame sdk={sdk} channel={bottom}/>
  </div>;
}

function useRegions(port:RightbarLayoutProps, root:HTMLDivElement|null, local?:boolean) {
  const {right,bottom,overlay}=port;
  const [regions,setRegions]=useState<{targets:LayoutState['targets'];protected:Box[]}>();
  useLayoutEffect(()=>{
    if (!root) return;
    function measure(){
      const parent=root!.getBoundingClientRect();
      const relative=(r:Box)=>({...box(r),x:r.x-parent.left,y:r.y-parent.top});
      function area(node:HTMLElement|null) {
        if (!node) return null;
        const r=relative(node.getBoundingClientRect());
        const controls=node.querySelector(':scope > .host-panel-tools')?.getBoundingClientRect();
        if (controls) {r.y+=controls.height;r.height=Math.max(0,r.height-controls.height);}
        return r;
      }
      const targets={right:area(right),bottom:area(bottom),overlay:area(overlay)};
      // Reserve shell chrome even when the main view and its bell live in
      // another opaque frame. A floating window cannot claim this strip.
      if (targets.overlay && !local) {
        const inset=Math.max(0,46-targets.overlay.y);
        targets.overlay.y+=inset;
        targets.overlay.height=Math.max(0,targets.overlay.height-inset);
      }
      const reserved=Array.from(document.querySelectorAll('.host-bell,.host-panel-tools'),node=>{
        const main=node.closest('main.main-workspace');
        const control=relative(node.getBoundingClientRect());
        return main ? intersect(control,relative(main.getBoundingClientRect())) : control;
      })
        .filter(r=>r.width>0 && r.height>0);
      const next={targets,protected:reserved};
      setRegions(prev=>JSON.stringify(next)===JSON.stringify(prev) ? prev:next);
    }
    measure();
    const resize=new ResizeObserver(measure);
    const mutations=new MutationObserver(measure);
    for (const node of [right,bottom,overlay,root]) if (node) {
      resize.observe(node);
      mutations.observe(node,{childList:true,attributes:true,attributeFilter:['style','class']});
    }
    window.addEventListener('resize',measure);
    return ()=>{resize.disconnect();mutations.disconnect();window.removeEventListener('resize',measure);};
  },[right,bottom,overlay,root,local]);
  return regions;
}

function TabSurface({seat,shown,post,render}:{
  seat:Seat; shown:boolean; post:(method:string,...args:unknown[])=>void; render:RightbarLayoutProps['renderTab'];
}) {
  const {entry,surface,tab}=seat;
  const key=seatKey(entry,tab.id,surface);
  // During a viewport change the shell and the layout iframe can report
  // different modes until their next resize. Let an already attached tab
  // finish that handoff, without extending painting or input by a frame.
  const [attached,setAttached]=useState(shown);
  useLayoutEffect(()=>{
    if (shown || !tab.visible) {setAttached(shown);return;}
    if (!attached) return;
    const timeout=window.setTimeout(()=>setAttached(false),200);
    return ()=>window.clearTimeout(timeout);
  },[shown,attached,tab.visible]);
  const props={...tab,visible:tab.visible && (surface!=='body' || shown || attached),
    update:(changes:unknown)=>post('update',key,changes),
    focus:()=>post('focus',key),
    shortcut:(event:unknown)=>post('shortcut',key,event),
  };
  return render(entry,props,surface);
}

export function LayoutFrame({Frame,sdk,props:port,local}:Props) {
  const [root,setRoot]=useState<HTMLDivElement|null>(null);
  const regions=useRegions(port,root,local);
  const [scene,setScene]=useState(empty);
  const link=useRef<(data:unknown)=>void>(()=>{});
  const unbind=useRef<()=>void>(undefined);
  const tabs=useRef(new Map<string,string>());
  const host=useRef(port);
  host.current=port;
  const {sessionId,storageKey,entries,compact,persisted,usePublishedLayout}=port;
  const storage=useMemo(()=>layoutStorage(port),[storageKey,sessionId,persisted]);
  const access=useMemo(()=>layoutAccess(storage.layout),[storage]);
  const state=useMemo<LayoutState|undefined>(()=>regions && ({
    targets:regions.targets,sessionId,storageKey,entries,
    compact:compact || !!local && (regions.targets.right?.width ?? 0)<768,canReplace:!!usePublishedLayout,
    saved:{preferences:storage.preferences,layout:access.layout},
  }),[regions,sessionId,storageKey,entries,compact,storage,usePublishedLayout,local,access]);

  function post(method:string,...args:unknown[]) { link.current({method,args}); }
  const navigation=useMemo<RightbarNavigation>(()=>{
    // Keep the SDK's synchronous handle across the async document boundary.
    // Only this connection resolves the handle to the layout's actual tab id.
    function open(method:string,spec:RightbarOpen) {
      const entry=host.current.entries.find(item=>item.id===spec.entryId);
      if (!entry || spec.location && !entry.locations.includes(spec.location)) return;
      access.navigate(spec.entryId);
      const id=crypto.randomUUID();
      post(method,id,spec);
      return id;
    }
    return {
      toggleRightbar:()=>{access.navigate();post('toggleRightbar');},
      toggleBottom:()=>{access.navigate();post('toggleBottom');},
      openTab:spec=>open('openTab',spec),openResource:spec=>open('openResource',spec),
      focusTab:id=>post('focusTab',id),closeTab:id=>post('closeTab',id),
      moveTab:(id,location)=>post('moveTab',id,location),
    };
  },[access]);
  const liveMenu=useRef(false);
  const channel:FrameChannel={kind:'layout',state,
    connect(send,signal,frame) {
      link.current=send;
      const outside=(event:Event)=>{if(liveMenu.current && event.target!==frame)post('outside');};
      // Chromium can target the iframe element itself during a compositor
      // transition. Relay trusted clicks only to this clipped document.
      const relay=(event:MouseEvent)=>{
        if (!event.isTrusted || event.target!==frame) return;
        event.preventDefault();
        const {x,y}=frame.getBoundingClientRect();
        focusSurface(frame);
        post(event.type,event.clientX-x,event.clientY-y);
      };
      frame.addEventListener('contextmenu',relay,{signal});
      frame.addEventListener('click',relay,{signal});
      window.addEventListener('pointerdown',outside,{capture:true,signal});
      window.addEventListener('focus',event=>{if(document.activeElement!==frame)outside(event);},{capture:true,signal});
      signal.addEventListener('abort',()=>{
        if (link.current!==send) return;
        unbind.current?.();unbind.current=undefined;
        tabs.current.clear();
        link.current=()=>{};
        setScene(empty);
      },{once:true});
    },
    request(method,[a,b],gesture) {
      if (!state) throw Error('Layout unmounted');
      switch(method) {
        case 'bind':
          unbind.current?.();
          unbind.current=a===true ? port.bind(navigation):undefined;
          return;
        case 'presentFullscreen':
        case 'present': {
          const view=a as RightbarPresentation;
          if (!view || typeof view.expanded!=='boolean' || typeof view.fullscreen!=='boolean' ||
            !Number.isFinite(view.width) || !Number.isFinite(view.bottomHeight)) break;
          const fullscreen=access.present(view.expanded,view.fullscreen,view.bottomHeight,gesture);
          port.present({expanded:view.expanded,fullscreen,
            width:Math.min(8192,Math.max(240,view.width)),bottomHeight:port.bottom ?
              Math.min(window.innerHeight*0.72,Math.max(0,view.bottomHeight)) : 0});
          return;
        }
        case 'showLayers':
        case 'snapshot': {
          const next=snapshot(a,state,gesture,access,liveMenu.current);
          if (!next) break;
          liveMenu.current=next.layers.some(layer=>layer.kind==='menu');
          for (const {tab,entry,surface} of next.seats) if (surface==='body') tabs.current.set(tab.id,entry);
          // Commit changes to hit testing in the same task as the message.
          flushSync(()=>setScene(previous=>place(previous,next)));
          return;
        }
        case 'closed':
          if (typeof b==='string' && typeof a==='string' && tabs.current.get(b)===a) {
            access.close(a,b);
            tabs.current.delete(b);
            port.onTabClosed?.(a,b);
          }
          return;
        case 'replace':
          if (gesture && port.usePublishedLayout && !scene.seats.some(s=>s.surface==='body')) return port.usePublishedLayout();
          break;
        case 'save':
          if ((a==='layout'||a==='preferences') && typeof b==='string' && b.length<=1048576) {
            const parsed=JSON.parse(b);
            if (parsed && typeof parsed==='object' && !Array.isArray(parsed))
              return a==='layout'?storage.saveLayout(access.encode(parsed)):storage.savePreferences(b);
          }
          break;
      }
      throw Error('Unsupported layout operation');
    },
  };
  const docks=state ? [state.targets.right,state.targets.bottom].filter((r):r is Box=>!!r) : [];
  const protectedAreas=regions?.protected ?? [];
  const areas=[...docks,...scene.layers];
  return <div ref={setRoot} data-host-layout={sdk.pluginId}
    data-layout-menu={scene.layers.some(layer=>layer.kind==='menu')} data-layout-dragging={scene.dragging} style={{
    position:local?'absolute':'fixed',inset:0,zIndex:43,pointerEvents:'none',overflow:'clip',
  }}>
    {state && <div style={{position:'absolute',inset:0,clipPath:clip(areas,protectedAreas),pointerEvents:'auto'}}>
      <Frame sdk={sdk} channel={channel}/>
    </div>}
    {state && scene.seats.map(seat=>{
      const {entry,surface,tab,layer}=seat;
      const key=seatKey(entry,tab.id,surface);
      const target=seat.region==='overlay' ? scene.layers.find(l=>l.order===layer && l.kind!=='menu') :
        state.targets[seat.region as Region];
      const shown=target && intersect(seat,target);
      const body=surface==='body';
      const visible=!!shown && shown.width>0 && shown.height>0 && (!body || tab.visible);
      const mask=[...protectedAreas,...(scene.handles ?? []),...scene.layers.filter(l=>l.order>layer)];
      return <div key={key} data-host-tab={entry} data-host-region={seat.region} data-host-surface={surface}
        data-visible={visible} inert={!visible} style={{position:'absolute',left:seat.x,top:seat.y,width:seat.width,height:seat.height,
          overflow:'clip',display:visible?'flex':'none',flexDirection:'column',clipPath:clip(shown?[shown]:[],mask,seat),
          pointerEvents:body && !scene.dragging?'auto':'none',zIndex:layer+1}}>
        <TabSurface seat={seat} shown={visible} post={post} render={port.renderTab}/>
      </div>;
    })}
  </div>;
}
