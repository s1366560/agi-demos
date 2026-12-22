import { useLayoutEffect, useMemo, useRef, useState, useSyncExternalStore, type ReactNode } from 'react';
import type { AgentPorts,WorkspaceDraft } from '@agistack/agent-runtime-ui/ports';
import type { ClientPluginViewProps } from '@agistack/plugin-ui-sdk';
import type { Chat,AgentState } from '@/host/frame/agentSurface';
import type { Anchor,Placement } from '@/host/frame/agentAnchors';
import { box as rectangle,clip,intersect,valid } from '@/host/frame/layoutGeometry';
import { agentRecovery } from '@/host/frame/agentRecovery';
import { openChatLink } from '@/host/frame/chatLinks';
import { TurnTails, useTurnTails } from '@/host/frame/agentTurnTails';
import { SlotHost } from '@/slots/SlotRegistry';
import { usePackageBindings } from './composition';
import { ModelSelector } from './AgentProvider';
import { useSkillsCommands } from './SkillsCommands';
import { PlanBridge, useSessionExtensions, type PlanPorts } from './sessionExtensions';

type Props = ClientPluginViewProps & {chat:Chat;session:string|null;active:boolean;covered:boolean};
const anchors = ['storage','workspace','mode','model','todos','review','toolbar','conversation'] as const;

export function placement(input:unknown):Placement {
  const box=input as Placement;
  if (!box || ![box.left,box.top,box.width].every(n=>Number.isFinite(n) && Math.abs(n)<32768) || box.width<0) throw Error();
  const {left,top,width,selection,draftMode}=box;
  const draft=draftMode==='execute'||draftMode==='plan'?draftMode:undefined;
  const length=(n?:number)=>n!==undefined && Number.isFinite(n) && n>=0 && n<32768?n:undefined;
  return {left,top,width,draftMode:draft,selection,limit:length(box.limit),height:length(box.height),
    isStreaming:typeof box.isStreaming==='boolean'?box.isStreaming:undefined,
    menu:valid(box.menu)?rectangle(box.menu):undefined};
}

// Sibling documents paint above chat. Keep the mode picker in the scrolling
// add menu, and let the menu cover the other slots without unmounting them.
export function menuClip(name:Anchor,box:Placement) {
  if (!box.width || !box.height) return 'inset(100%)';
  const area={x:box.left,y:box.top,width:box.width,height:box.height};
  if (name==='mode') return box.menu ? clip([intersect(area,box.menu)],[],area) : 'inset(100%)';
  // The controller may report a new height before the chat document has
  // reflowed, especially when an approval gate gives way to the editor.
  // Only the acknowledged placeholder may paint or receive pointer input.
  if (box.menu || name==='todos' || name==='review' || name==='toolbar' || name==='conversation') {
    return clip([area],box.menu?[box.menu]:[],area);
  }
}

function Slot({name,box,chat,children}:{name:Anchor;box:Placement;chat:Chat;children:ReactNode}) {
  const ref=useRef<HTMLDivElement>(null);
  const inline=name==='mode'||name==='toolbar';
  const clipPath=menuClip(name,box);
  const hidden=clipPath==='inset(100%)';
  useLayoutEffect(()=>{
    const element=ref.current!;
    const observer=new ResizeObserver(()=>{
      chat.send('resize',name,{width:element.offsetWidth,height:element.offsetHeight});
    });
    observer.observe(element);
    return ()=>observer.disconnect();
  },[chat,name]);
  return <div ref={ref} data-chat-slot={name} inert={hidden} style={{position:'absolute',display:'flex',gap:4,alignItems:'center',
    left:box.left,top:box.top,maxWidth:box.limit??'100%',width:inline?'max-content':box.width,
    // Keep a measurable browsing context while waiting for its first size.
    clipPath:hidden?undefined:clipPath,opacity:hidden?0:undefined,pointerEvents:hidden?'none':undefined,
    flexWrap:name==='toolbar'?'wrap':undefined,
    height:name==='workspace'?30:undefined}}>
    {children}
  </div>;
}

function draft(value:unknown):value is WorkspaceDraft {
  const d=value as WorkspaceDraft;
  return !!d && typeof d.workspace_id==='string' && Number.isSafeInteger(d.revision) && Array.isArray(d.folders) &&
    d.folders.length>0 && d.folders.every(f=>typeof f?.path==='string' && typeof f.source_root==='string');
}

export function ChatSurface({chat,session,sdk,host,active,covered}:Props) {
  const {plan,workspace,deliverables,runtimes,pages,skillsSdk}=usePackageBindings();
  const [current,publish]=useState<PlanPorts>();
  const [boxes,place]=useState<Partial<Record<Anchor,Placement>>>({});
  const runtime=runtimes?.get(sdk.pluginId);
  const extensions=current?.module===plan ? current : undefined;
  const refresh=useSessionExtensions(extensions,deliverables);
  const {listSkills,skillsRevision}=useSkillsCommands(skillsSdk,pages?.get('agistack.skills-rules'));
  const selection=workspace?.useAgentWorkspace();
  const commands:AgentPorts['workspace']=selection?.workspace;
  const Selector=commands?.WorkspaceSelector;
  const workspaceInfo=selection && 'workspaceInfo' in selection?selection.workspaceInfo:undefined;
  const timeline=useSyncExternalStore(chat.subscribe,chat.timeline);
  const tails=useTurnTails(active?session:null);
  const connectedTails=useRef(tails);
  connectedTails.current=tails;
  const header=useRef<HTMLDivElement>(null);
  const [headerWidth,measure]=useState(88);
  useLayoutEffect(()=>{
    const node=header.current;
    if (!node) return;
    const observer=new ResizeObserver(()=>measure(node.offsetWidth));
    observer.observe(node);
    return ()=>observer.disconnect();
  },[active]);
  const state=useMemo<AgentState>(()=>({
    session,headerWidth,active,covered,sidebar:host.sidebarOpen,rightbar:host.rightbarOpen,canBottom:!!host.onToggleBottom,canRight:!!host.onToggleRightbar,
    workspaceInfo,workspaceRevision:selection?.workspaceRevision,skillsRevision,timeline,turnTail:tails?.ticket,
    plan:!!extensions?.applyDraftMode,mode:extensions?.mode??'unknown',todoCount:extensions?.todoCount??0,
    pendingApproval:!!extensions?.pendingApproval,
  }),[session,headerWidth,active,covered,host.sidebarOpen,host.rightbarOpen,host.onToggleBottom,host.onToggleRightbar,workspaceInfo,
    selection?.workspaceRevision,skillsRevision,timeline,extensions,tails]);
  useLayoutEffect(()=>runtime?.onMenuCommand?.(command=>chat.send('command',command)),[chat,runtime]);
  useLayoutEffect(()=>runtime?.onReconnect?.(()=>chat.send('reconnect')),[chat,runtime]);
  useLayoutEffect(()=>extensions?.onResume(id=>chat.send('resume',id)),[chat,extensions?.onResume]);
  useLayoutEffect(()=>()=>{runtime?.setRuntimeError(null);runtime?.setActiveScopeKey(null);},[chat]);
  function render(name:Anchor,box:Placement) {
    switch(name) {
      // The chat document reserves space but never receives approvals,
      // recommendations, their callbacks or the session plugin's document.
      case 'conversation':return <div style={{width:'100%',maxHeight:'30vh',overflow:'auto'}}>
        <SlotHost name="conversation.composer" props={{sessionId:session,isStreaming:box.isStreaming===true}}/>
      </div>;
      case 'toolbar':return <SlotHost name="composer.toolbar" props={{sessionId:session}}/>;
      case 'storage':return host.storageWarning;
      case 'workspace':return Selector && box.selection && <Selector session={chat.activeSession.getWorkspaceSummary()??null}
        disabled={!!box.selection.disabled} value={draft(box.selection.value)?box.selection.value:null}
        onCopy={d=>chat.send('copy',d)} onChange={d=>chat.send('change',d)}/>;
      case 'mode':return plan && <plan.ModeToggle draftMode={box.draftMode} onChangeExecutionMode={mode=>chat.send('selectMode',mode)}/>;
      case 'model':return <ModelSelector onOpenModelsSettings={()=>host.onOpenSettings('models')}/>;
      case 'todos':return plan && <plan.TodoDock/>;
      case 'review':return plan && <plan.PlanReviewCard/>;
    }
  }
  return <>
    {plan && <PlanBridge module={plan} publish={publish}/>}
    <div data-chat-surface="" style={{display:active?'flex':'none',flex:'1 1 auto',minWidth:0,minHeight:0,
      position:'relative',overflow:'clip',isolation:'isolate'}}>
      <chat.Frame sdk={sdk} channel={{kind:'agent',state,connect(post,signal) {
        chat.connect(post,signal);
        signal.addEventListener('abort',()=>{place({});connectedTails.current?.clear();runtime?.setRuntimeError(null);runtime?.setActiveScopeKey(null);},{once:true});
      },request(method,args,gesture) {
        const [a,b,c]=args;
        switch (method) {
          case 'sessions':return chat.sessions(a);
          case 'project':return runtime?.setActiveScopeKey(chat.project(a));
          case 'result':return chat.result(a,b,c);
          case 'connected':if(typeof a==='boolean') return runtime?.setConnectionStatus(a);break;
          case 'error':return runtime?.setRuntimeError(a===true?'agent':null);
          case 'navigate':if(a===sdk.pluginId+':chat') return runtime?.navigate(a);break;
          case 'recovery':return agentRecovery(sdk,args);
          case 'tail':
            if (tails && chat.activeSession.getSnapshot().sessionId===tails.session) tails.place(a,b,c);
            return;
          case 'place': {
            const key=anchors.find(key=>key===a);
            if(!key) break;
            const box=b===null?undefined:placement(b);
            return place(prev=>({...prev,[key]:box}));
          }
          case 'skills':if((a===null||typeof a==='string') && (b==null||draft(b))) return listSkills(a,b);break;
          case 'restore':
            if (typeof a==='string' && ['history','workspace','configuration','sessions','creation'].includes(a) &&
                typeof b==='string' && ['ready','stalled','failed'].includes(b) && typeof c==='number' &&
                Number.isSafeInteger(c) && c>=0 && c<=300000) return window.agistackDesktop?.reportRestore?.(a,b,c);
            break;
          case 'root':return commands?.ensureRoot().then(root=>({root,
            info:workspace && 'controller' in workspace ? workspace.controller.snapshot.read():null}));
          case 'reload':return commands?.reload();
          case 'prepare':if(commands?.prepare && draft(a)) return commands.prepare(a);break;
          case 'files':if(commands && typeof a==='string' && a.length<8192 && (b==null||draft(b))) return commands.files(new URLSearchParams(a),b);break;
          case 'refresh':if(typeof a==='string' && typeof b==='string' && b===sdk.scope.getSnapshot().sessionId) return refresh.get(a)?.(b);break;
          case 'draftMode':if(extensions?.applyDraftMode && typeof a==='string' && (b==='plan'||b==='execute')) return extensions.applyDraftMode(a,b);break;
          case 'changeMode':if(a==='plan'||a==='execute') return extensions?.changeMode?.(a);break;
        }
        if (!gesture || !active || covered) throw Error();
        switch(method) {
          case 'externalLink':return openChatLink(a);
          case 'right':return host.onToggleRightbar?.();
          case 'bottom':return host.onToggleBottom?.();
          case 'sidebar':return host.onToggleSidebar();
          case 'palette':return host.onOpenCommandPalette();
          case 'file':if(typeof a==='string' && (b===undefined||typeof b==='number')) return host.onOpenFile(a,b);break;
          case 'changes':if(a===undefined||typeof a==='string') return host.onOpenChanges(a);break;
          case 'settings':
            if(a==='models'||a==='network'||a==='general') return host.onOpenSettings(a);
            if(a==='agent-loop') return host.onOpenSettings(a,{viewId:sdk.pluginId+':permissions-config',tab:'permissions'});
        }
        throw Error('Invalid chat action');
      }}}/>
      {tails && <TurnTails source={tails}/>}
      {active && <div ref={header} data-chat-slot="header" style={{position:'absolute',zIndex:1,right:16,top:0,
        display:'flex',alignItems:'center',gap:4,height:48,maxWidth:'50%'}}>
        <SlotHost name="header.actions" props={{}}/>{host.notificationButton}
      </div>}
      {active && anchors.map(name=>{
        const box=boxes[name];
        return box && <Slot key={name} name={name} box={box} chat={chat}>{render(name,box)}</Slot>;
      })}
    </div>
  </>;
}
