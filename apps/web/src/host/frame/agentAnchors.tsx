import { useLayoutEffect, useRef, useState, type ComponentProps } from 'react';
import type { AgentPorts } from '@agistack/agent-runtime-ui/ports';
import type { GuestEnvironment } from './channel';
import type { SelectorProps } from './workspaceChannel';
import { box as rectangle, type Box } from './layoutGeometry';
import { composerHeight } from './composerPopup';
import { turnTailAnchor } from './agentTurnTailAnchor';

export type Anchor = 'model'|'mode'|'todos'|'review'|'workspace'|'storage'|'toolbar'|'conversation';
export type Placement = {
  left:number;top:number;width:number;
  height?:number;menu?:Box;limit?:number;
  selection?:Pick<SelectorProps,'session'|'value'|'disabled'>;
  draftMode?:'execute'|'plan';
  isStreaming?:boolean;
};
type Size = {width:number;height:number};
type Mode = ComponentProps<AgentPorts['ModeToggle']>;

function toolbarLimit(node:HTMLElement) {
  const row=node.closest<HTMLElement>('.composer-environment');
  if (!row) return;
  const style=getComputedStyle(row);
  const width=row.clientWidth-parseFloat(style.paddingLeft)-parseFloat(style.paddingRight);
  return Math.floor(row.querySelector('.composer-workspace') ? width/2 : width);
}

// Each host-owned surface has one placeholder. Its measured size flows back
// to the guest so a growing review card participates in normal chat layout.
export function agentAnchors(env:GuestEnvironment) {
  const sizes = new Map<Anchor,(size:Size)=>void>();
  let workspace:SelectorProps|undefined;
  let mode:Mode|undefined;
  // Coalesce geometry reads across sibling surfaces. Idle chat
  // windows must not sample the DOM continuously while waiting for input.
  const readers=new Set<(menu?:Box)=>void>();
  const menuRect=()=>{
    // File and slash suggestions occupy the same space as the add menu.
    const menu=document.querySelector('.composer-popover');
    return menu ? rectangle(menu.getBoundingClientRect()) : undefined;
  };
  let frame=0;
  const schedule=()=>{
    if (frame || !readers.size) return;
    frame=requestAnimationFrame(()=>{
      frame=0;
      const menu=menuRect();
      readers.forEach(read=>read(menu));
    });
  };
  const changes=new MutationObserver(schedule);
  const resize=new ResizeObserver(schedule);
  function observe(node:HTMLElement,read:(menu?:Box)=>void) {
    if (!readers.size) {
      changes.observe(document.body,{subtree:true,attributes:true,childList:true,characterData:true});
      window.addEventListener('resize',schedule);
      window.addEventListener('scroll',schedule,true);
      window.addEventListener('transitionend',schedule,true);
      document.fonts?.addEventListener('loadingdone',schedule);
    }
    readers.add(read);
    resize.observe(node);
    read(menuRect());
    return ()=>{
      resize.unobserve(node);
      readers.delete(read);
      if (readers.size) return;
      changes.disconnect();
      window.removeEventListener('resize',schedule);
      window.removeEventListener('scroll',schedule,true);
      window.removeEventListener('transitionend',schedule,true);
      document.fonts?.removeEventListener('loadingdone',schedule);
      cancelAnimationFrame(frame);
      frame=0;
    };
  }
  function AnchorBox({name,selection,draftMode,isStreaming}:{
    name:Anchor;selection?:SelectorProps;draftMode?:Mode['draftMode'];isStreaming?:boolean;
  }) {
    const ref=useRef<HTMLSpanElement>(null);
    const inline=name==='model'||name==='mode'||name==='toolbar';
    const [size,resize]=useState<Size>({width:name==='model'?160:0,
      height:name==='workspace'?30:inline?composerHeight[name]:0});
    const fields=JSON.stringify({selection,draftMode,isStreaming});
    useLayoutEffect(()=>{
      sizes.set(name,resize);
      return ()=>{sizes.delete(name);env.send('place',name,null);};
    },[name]);
    useLayoutEffect(()=>{
      const element=ref.current!;
      let last='';
      return observe(element,menu=>{
        const box=element.getBoundingClientRect();
        const next={left:Math.round(box.left),top:Math.round(box.top),width:Math.round(box.width),
          limit:name==='toolbar'?toolbarLimit(element):undefined,
          height:Math.round(box.height),menu};
        const key=JSON.stringify(next);
        if (key!==last) {
          last=key;
          env.send('place',name,{...next,...JSON.parse(fields)});
        }
      });
    },[fields,name]);
    return <span ref={ref} data-host-slot={name} style={{display:inline?'inline-block':'block',
      flex:'none',width:inline?size.width:'100%',height:size.height,minWidth:0,
      maxWidth:name==='model'?'min(25cqw,160px)':'100%'}}/>;
  }
  function WorkspaceSelector(props:SelectorProps) {
    workspace=props;
    return <AnchorBox name="workspace" selection={props}/>;
  }
  function ModeToggle(props:Mode) {
    useLayoutEffect(()=>{mode=props;return ()=>{mode=undefined;};},[props]);
    return <AnchorBox name="mode" draftMode={props.draftMode}/>;
  }
  return {
    TurnTail:turnTailAnchor(env.send,observe),
    Conversation:({isStreaming}:{isStreaming:boolean})=><AnchorBox name="conversation" isStreaming={isStreaming}/>,
    WorkspaceSelector,ModeToggle,TodoDock:()=> <AnchorBox name="todos"/>,
    PlanReviewCard:()=> <AnchorBox name="review"/>,ModelSelector:()=> <AnchorBox name="model"/>,
    toolbar:<AnchorBox name="toolbar"/>,
    storageWarning:<AnchorBox name="storage"/>,
    resize:(key:Anchor, size:Size)=>sizes.get(key)?.(size),
    change:(value:SelectorProps['value'])=>value && workspace?.onChange(value),
    copy:(value:SelectorProps['value'])=>value && workspace?.onCopy(value),
    select:(value:'plan'|'execute')=>mode?.onChangeExecutionMode?.(value),
  };
}
