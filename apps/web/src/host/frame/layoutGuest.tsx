import { useLayoutEffect, useRef } from 'react';
import type { RightbarLayoutProps, RightbarNavigation, RightbarTabProps } from '@agistack/plugin-ui-sdk';
import type { GuestEnvironment, GuestExtension } from './channel';
import { box, intersect, seatKey, type Layer, type LayoutState, type Region, type Seat, type Surface } from './layoutGeometry';

type Registration = {node:HTMLElement; tab:RightbarTabProps; entry:string; surface:Surface};

/** Destinations, portals and tab models are all private to this opaque document.
 * A seat only asks the shell to show a separately authorized contribution. */
export function layoutGuest({module,boot,getState,send,request}:GuestEnvironment):GuestExtension {
  const Component = module[boot.name];
  if (!Component) throw Error('Missing layout');
  if (boot.slot==='workspace.bottom') {
    const props={mount:()=>{}};
    return {Component:fields=><Component {...fields} props={props}/>};
  }
  const root=document.getElementById('root')!;
  const style=document.createElement('style');
  style.textContent='html,body,#root{overflow:hidden!important;background:transparent!important}';
  document.head.append(style);
  function target(name:string) {
    const node=document.createElement('div');
    node.dataset.layoutRegion=name;
    node.dataset.plugin=boot.plugin;
    node.style.position='fixed';
    document.body.append(node);
    return node;
  }
  const targets={right:target('right'),bottom:target('bottom'),overlay:target('overlay')};
  targets.overlay.style.pointerEvents='none';
  const state=()=>getState() as LayoutState;
  const slots=new Map<string,Registration>();
  let previous='',pending=false,dragging=false;
  const update=()=>{
    pending=false;
    const layers:Layer[]=[];
    const indices=new Map<Element,number>();
    const overlays=Array.from(targets.overlay.querySelectorAll('[data-layout-layer], [role=menu], .rb-panel, .rb-window'));
    overlays.sort((a,b)=>(Number(getComputedStyle(a).zIndex)||0)-(Number(getComputedStyle(b).zIndex)||0));
    for (const [i,node] of overlays.entries()) {
      const kind = node.matches('[role=menu],[data-layout-layer=menu]') ? 'menu' :
        node.matches('.rb-window,[data-layout-layer=window]') ? 'window':'panel';
      indices.set(node,i+1);
      layers.push({...box(node.getBoundingClientRect()),kind,order:i+1,maximized:node.matches('[data-full=true],[data-layout-maximized=true]')});
    }
    const seats:Seat[]=[];
    for (const {node,entry,tab,surface} of slots.values()) {
      const parent=node.closest<HTMLElement>('[data-layout-region]');
      const region=(parent?.dataset.layoutRegion ?? 'overlay') as Region;
      let bounds=box(node.getBoundingClientRect());
      let layer=0;
      for (let el=node.parentElement;el && el!==parent;el=el.parentElement) {
        if (indices.has(el)) layer=indices.get(el)!;
        if (surface!=='body' && getComputedStyle(el).overflow!=='visible') bounds=intersect(bounds,el.getBoundingClientRect());
      }
      const {id,revision,visible,params}=tab;
      seats.push({...bounds,layer,region,entry,surface,tab:{id,revision,params,visible}});
    }
    const handles=Array.from(document.querySelectorAll('[data-layout-resize],.rb-handle,.rb-corner'),
      node=>box(node.getBoundingClientRect()));
    const next={seats,layers,handles,dragging};
    const signature=JSON.stringify(next);
    if (signature!==previous) {
      previous=signature;
      // Only visible overlay creation needs the activation/focus handshake.
      // Ordinary dock geometry and scrolling remain unthrottled.
      send(layers.length ? 'showLayers' : 'snapshot',next);
    }
  };
  const schedule=()=>{
    if (!pending) {pending=true;requestAnimationFrame(update);}
  };
  const resize=new ResizeObserver(schedule);
  // Publish structural changes immediately. Waiting another animation frame
  // leaves the old tab intercepting the first click on a new guide or menu.
  new MutationObserver(update).observe(document.body,{childList:true,subtree:true,attributes:true,characterData:true});
  window.addEventListener('scroll',schedule,true);
  window.addEventListener('resize',schedule);
  // Disable tab hit testing before the first movement. The initial drop
  // target may otherwise be a sibling frame and would never see dragstart.
  let nativeDrag=false;
  document.addEventListener('pointerdown',event=>{
    if (event.button===0 && event.target instanceof Element && event.target.closest('[draggable=true]')) {
      dragging=true;update();
    }
  },true);
  document.addEventListener('dragstart',()=>{dragging=nativeDrag=true;schedule();},true);
  function endDrag() {
    if (dragging) {dragging=nativeDrag=false;schedule();}
  }
  document.addEventListener('pointercancel',()=>{if(!nativeDrag)endDrag();},true);
  for (const name of ['pointerup','dragend','drop']) document.addEventListener(name,endDrag,true);
  window.addEventListener('blur',endDrag);

  function Placeholder({entry,tab,surface}:Omit<Registration,'node'>) {
    const ref=useRef<HTMLSpanElement>(null);
    useLayoutEffect(()=>{
      const id=seatKey(entry,tab.id,surface);
      const node=ref.current!;
      slots.set(id,{node,entry,tab,surface});
      resize.observe(node);
      schedule();
      return ()=>{resize.unobserve(node);slots.delete(id);schedule();};
    },[entry,tab,surface]);
    return <span ref={ref} style={surface==='body'
      ? {display:'block',flex:'1 1 auto',width:'100%',height:'100%',minHeight:1}
      : {display:'block',width:surface==='title'?92:'100%',height:20}}/>;
  }
  let navigation:RightbarNavigation | undefined;
  const aliases=new Map<string,string>();
  const bind:RightbarLayoutProps['bind']=model=>{
    navigation=model;
    send('bind',true);
    return ()=>{if(navigation===model){navigation=undefined;send('bind',false);}};
  };
  const renderTab:RightbarLayoutProps['renderTab']=(entry,tab,surface='body')=>
    <Placeholder {...{entry,tab,surface}}/>;
  const present:RightbarLayoutProps['present']=value=>send(value.fullscreen?'presentFullscreen':'present',value);
  const closed:RightbarLayoutProps['onTabClosed']=(entry,id)=>{
    for (const [key,value] of aliases) if (value===id) aliases.delete(key);
    send('closed',entry,id);
  };
  const saved:RightbarLayoutProps['persisted']={
    ...state().saved,
    savePreferences:value=>request('save','preferences',value),
    saveLayout:value=>{update();return request('save','layout',value);},
  };
  const replace=()=>request<void>('replace');
  function Wrapper(fields:Record<string,unknown>) {
    const {sessionId,storageKey,entries,compact,targets:areas,canReplace}=state();
    useLayoutEffect(()=>{
      for (const key of Object.keys(targets) as Region[]) {
        const rect=areas[key];
        Object.assign(targets[key].style,rect ? {display:'block',left:rect.x+'px',top:rect.y+'px',
          width:rect.width+'px',height:rect.height+'px'} : {display:'none'});
      }
      schedule();
    },[areas]);
    const port:RightbarLayoutProps={
      sessionId,storageKey,compact,entries,persisted:saved,
      right:areas.right ? targets.right:null,bottom:areas.bottom ? targets.bottom:null,overlay:areas.overlay ? targets.overlay:null,
      bind,present,renderTab,onTabClosed:closed,usePublishedLayout:canReplace ? replace : undefined,
    };
    return <Component {...fields} props={port}/>;
  }
  return {Component:Wrapper,receive(data) {
    const {method,args:[a,b]}=data as {method:string;args:any[]};
    const slot=slots.get(a);
    const id=aliases.get(a) ?? a;
    switch(method) {
      case 'openTab': case 'openResource': {
        const opened=navigation?.[method](b);
        if (opened) aliases.set(a,opened);
        break;
      }
      case 'closeTab': case 'focusTab': navigation?.[method](id);break;
      case 'moveTab':navigation?.moveTab(id,b);break;
      case 'toggleRightbar':case 'toggleBottom':navigation?.[method]();break;
      case 'update':slot?.tab.update(b);break;
      case 'focus':slot?.tab.focus?.();break;
      case 'shortcut':slot?.node.dispatchEvent(new KeyboardEvent('keydown',{...b,bubbles:true}));break;
      case 'click':document.elementFromPoint(a,b)?.closest<HTMLElement>('button,[role=tab],[role=menuitem]')?.click();break;
      case 'contextmenu':document.elementFromPoint(a,b)?.dispatchEvent(
        new MouseEvent('contextmenu',{bubbles:true,cancelable:true,button:2,clientX:a,clientY:b}));break;
      case 'outside':root.dispatchEvent(new PointerEvent('pointerdown',{bubbles:true}));break;
    }
  }};
}
