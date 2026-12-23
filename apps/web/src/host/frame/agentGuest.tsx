import { useLayoutEffect, useSyncExternalStore } from 'react';
import type { AgentPorts } from '@agistack/agent-runtime-ui/ports';
import type { HostRuntimeBridgeApi,HostViewContext } from '@agistack/plugin-ui-sdk';
import { draftWorkspace,restoreWorkspace } from '@/plugins/packages/WorkspaceSnapshot';
import { restoreStage } from '../restoreStage';
import { guestPage } from './guestPage';
import { agentAnchors } from './agentAnchors';
import { bindChatLinks } from './chatLinks';
import type { AgentState,SessionList,Timeline } from './agentSurface';
import type { GuestEnvironment,GuestExtension } from './channel';
import type { guestAgentTransport } from './agentTransportGuest';

type Agent = typeof import('@agistack/agent-runtime-ui');

// Removing a focused iframe on keydown can strand the key release in the
// parent document. Only the same control may complete a plain Escape press.
export function bindMenuEscape(target:Window,close:()=>void) {
  let armed:EventTarget|null=null;
  let composing=false;
  const eligible=(event:KeyboardEvent)=>event.key==='Escape' && !event.defaultPrevented &&
    !event.isComposing && !composing && event.keyCode!==229 &&
    !event.altKey && !event.ctrlKey && !event.metaKey && !event.shiftKey;
  target.addEventListener('compositionstart',()=>{composing=true;armed=null;});
  target.addEventListener('compositionend',()=>{composing=false;});
  target.addEventListener('blur',()=>{armed=null;composing=false;});
  target.addEventListener('keydown',event=>{
    if (event.repeat) return;
    armed=eligible(event)?event.target:null;
    if (armed) event.preventDefault();
  });
  target.addEventListener('keyup',event=>{
    const finish=armed && event.target===armed && eligible(event);
    armed=null;
    if (finish) close();
  });
}

function auxiliary(env:GuestEnvironment,plugin:Agent):GuestExtension {
  const {sdk,send,boot,request}=env;
  if (boot.channel==='agent-preferences') {
    const store=plugin.useTimelinePreferences;
    store.setState(env.getState() as Timeline);
    return {Component(){
      useLayoutEffect(()=>store.subscribe(value=>send('preferences',value)),[]);
      return <plugin.TimelineSettings/>;
    }};
  }
  if (boot.channel==='agent-menu') {
    const actions={
      handleRenameSession:(_id:string,title:string)=>request<void>('rename',title),
      handleDeleteSession:()=>request<void>('delete'),
      handleUpdateSessionMeta:(_id:string,meta:unknown)=>request<void>('meta',meta),
    };
    const close=()=>queueMicrotask(()=>send('close'));
    bindMenuEscape(window,close);
    const {id,summary}=env.getState() as {id:string;summary:SessionList['sessionSummaries'][string]};
    return {Component:()=> <div className="session-action-panel" style={{position:'static',width:'100%',height:'100%'}}>
      <plugin.SessionActions id={id} actions={actions} snapshot={summary} close={close}/>
    </div>};
  }
  if (boot.channel!=='agent-sidebar') return {};
  const read=()=>env.getState() as SessionList;
  const actions={
    search:(query:string)=>request<Awaited<ReturnType<ReturnType<Agent['useSessionNavigation']>['search']>>>('search',query),
    handleNewSession:()=>request<void>('new'),
    selectAndHydrate:(id:string)=>request<void>('select',id),
    SessionMenu:({id}:{id:string})=><button type="button" className="session-action-btn"
      aria-label={sdk.ui.translate('session.manage',{name:read().sessionSummaries[id]?.title||id})}
      onClick={event=>{const box=event.currentTarget.getBoundingClientRect();send('menu',id,box.right,box.bottom);}}>...</button>,
  };
  return {Component:()=> <plugin.SessionNavigator sdk={sdk} actions={{...read(),...actions}} openChat={()=>{}}/>};
}

export function agentGuest(env:GuestEnvironment, transport?:ReturnType<typeof guestAgentTransport>):GuestExtension {
  const {sdk,send,request,boot}=env;
  const plugin=env.module as Agent;
  const ui=plugin.agistackUi;
  if (sdk.pluginId!=='agistack.agent-runtime' || boot.name!=='chat' || ui?.ports?.version!==1 ||
    !plugin.useAgentRuntime || !plugin.SessionActions || !plugin.useTimelinePreferences || !ui.views?.chat) return {};
  if (!transport) return auxiliary(env,plugin);
  const {AgentPortsProvider:Ports,AgentRuntimeProvider:Provider,RecoveryProvider,activeSession}=ui.ports.bindings;
  const Chat=ui.views.chat;
  const state=()=>env.getState() as AgentState;
  const anchors=agentAnchors(env);
  const resume=new Set<(id:string)=>void>();
  const menus=new Set<(command:string)=>void>();
  const reconnect=new Set<()=>void>();
  const runtime:HostRuntimeBridgeApi={
    onMenuCommand:fn=>{menus.add(fn);return ()=>menus.delete(fn);},
    onReconnect:fn=>{reconnect.add(fn);return ()=>reconnect.delete(fn);},
    isViewActive:()=>!state().covered,
    notify:sdk.ui.notify,navigate:id=>send('navigate',id),
    setConnectionStatus:online=>send('connected',online),setRuntimeError:error=>send('error',!!error),
    // The projection observer publishes the scope and its source atomically.
    setActiveScopeKey:()=>{},
  };
  const recovery=guestPage(request,send).recovery;
  const workspace:AgentPorts['workspace']={
    async ensureRoot(){
      const {root,info}=await request<{root:string|null;info:AgentState['workspaceInfo']}>('root');
      if ((info?.revision??0)>=(state().workspaceInfo?.revision??0)) state().workspaceInfo=info;
      return root;
    },prepare:draft=>request('prepare',draft),
    draft:root=>draftWorkspace(state().workspaceInfo??null,root),
    restoreDraft:draft=>restoreWorkspace(state().workspaceInfo??null,draft),
    files:(params,draft)=>request('files',params.toString(),draft),
    reload:()=>request('reload'),WorkspaceSelector:anchors.WorkspaceSelector,
  };
  const common:AgentPorts={
    ...anchors,createSocket:transport.createSocket,media:transport.media,defaultWorkspaceRoot:null,
    restoreStage:(stage,work)=>restoreStage(stage,work,(name,result,ms)=>send('restore',name,result,ms)),
    listSkills:(session,draft)=>request('skills',session,draft),
    refreshByTool:new Map(['submit_plan','todo_write','present_deliverable'].map(tool=>[tool,
      (session:string)=>request<void>('refresh',tool,session).catch(()=>{})])),
    onResume:fn=>{resume.add(fn);return ()=>resume.delete(fn);},
    mode:'unknown',todoCount:0,pendingApproval:false,
  };
  // The composer must not submit a draft until the original controller
  // acknowledges the switch. Plan owns failed-write notices and recovery.
  const changeMode=(mode:string)=>request<void>('changeMode',mode).catch(()=>{});
  const applyDraftMode=(id:string,mode:string)=>request<void>('draftMode',id,mode);
  const right=()=>send('right');
  const bottom=()=>send('bottom');
  const host:HostViewContext={
    principal:boot.principal,sidebarOpen:false,rightbarOpen:false,
    storageWarning:anchors.storageWarning,
    onToggleSidebar:()=>send('sidebar'),onOpenSettings:category=>send('settings',category),
    onOpenChanges:path=>send('changes',path),onOpenFile:(path,line)=>send('file',path,line),
    onOpenCommandPalette:()=>send('palette'),onNotify:sdk.ui.notify,
    onNavigateView:runtime.navigate,onAssemblyChanged:async()=>{},
  };
  window.addEventListener('keydown',event=>{
    if (event.defaultPrevented || event.isComposing || !(event.metaKey||event.ctrlKey) || event.shiftKey) return;
    const key=event.key.toLowerCase();
    if (event.altKey && (key==='b'||event.code==='KeyB')) right();
    else if (event.altKey) return;
    else if (key==='k') send('palette');
    else if (key===',') send('settings','general');
    else if (key==='n') menus.forEach(fn=>fn('new-session'));
    else return;
    event.preventDefault();
  });
  let navigation:ReturnType<Agent['useSessionNavigation']>|undefined;
  let actions:ReturnType<Agent['useAgentRuntime']>|undefined;
  function Publish() {
    const nav=plugin.useSessionNavigation(sdk);
    const current=plugin.useAgentRuntime();
    const {activeSessionId,sessions,sessionSummaries,sessionStatusById}=nav;
    useLayoutEffect(()=>{navigation=nav;actions=current;});
    useLayoutEffect(()=>send('sessions',{activeSessionId,sessions,sessionSummaries,sessionStatusById}),
      [activeSessionId,sessions,sessionSummaries,sessionStatusById]);
    useLayoutEffect(()=>{
      let last:ReturnType<typeof activeSession.getSnapshot>|undefined;
      function update() {
        const snapshot=activeSession.getSnapshot();
        if (last && last.sessionId===snapshot.sessionId && last.projections===snapshot.projections &&
            last.teamTasks===snapshot.teamTasks) return;
        last=snapshot;
        send('project',snapshot);
      }
      update();
      return activeSession.subscribe(update);
    },[]);
    return null;
  }
  const currentSession=()=>activeSession.getSnapshot().sessionId;
  function Component() {
    const bound=useSyncExternalStore(activeSession.subscribe,currentSession)===state().session;
    const {timeline,active,sidebar,rightbar,canRight,canBottom,plan,workspaceInfo,workspaceRevision,
      skillsRevision,mode,todoCount,pendingApproval}=state();
    useLayoutEffect(()=>plugin.useTimelinePreferences.setState(timeline),[timeline]);
    useLayoutEffect(()=>bindChatLinks(href=>send('externalLink',href)),[]);
    const ports:AgentPorts={...common,workspace:workspaceInfo===undefined?undefined:workspace,workspaceRevision,
      skillsRevision,mode,todoCount,pendingApproval,changeMode:plan?changeMode:undefined,applyDraftMode:plan?applyDraftMode:undefined};
    return <RecoveryProvider value={recovery}><Ports value={ports}><Provider sdk={sdk} hostRuntime={runtime}>
      <Publish/>
      {active && <Chat sdk={sdk} host={{...host,sidebarOpen:sidebar,rightbarOpen:rightbar,
        notificationButton:<span style={{display:'inline-block',width:state().headerWidth}}/>,
        onToggleRightbar:bound&&canRight?right:undefined,onToggleBottom:bound&&canBottom?bottom:undefined}}/>}
    </Provider></Ports></RecoveryProvider>;
  }
  async function execute(method:string,[a,b]:any[]) {
    switch (method) {
      case 'resize':return anchors.resize(a,b);
      case 'change':return anchors.change(a);
      case 'copy':return anchors.copy(a);
      case 'selectMode':return anchors.select(a);
      case 'resume':return resume.forEach(fn=>fn(a));
      case 'command':return menus.forEach(fn=>fn(a));
      case 'reconnect':return reconnect.forEach(fn=>fn());
      case 'new':return actions?.handleNewSession(a);
      case 'select':return actions?.selectAndHydrate(a);
      case 'search':return navigation?.search(a)??[];
      case 'rename':return actions?.handleRenameSession(a,b);
      case 'delete':return actions?.handleDeleteSession(a);
      case 'meta':return actions?.handleUpdateSessionMeta(a,b);
      default:throw Error();
    }
  }
  const Outlet:NonNullable<GuestExtension['Outlet']>=({name,props,children,fallback})=>{
    if (name==='composer.toolbar') return anchors.toolbar;
    const content=children??fallback??null;
    if (name==='conversation.chat.turnTail') {
      const {session,turnTail}=state();
      return turnTail && session===currentSession() ?
        <anchors.TurnTail ticket={turnTail} value={props}/> : content;
    }
    if (name==='conversation.composer') {
      const streaming=!!props && typeof props==='object' && 'isStreaming' in props && props.isStreaming===true;
      return <><anchors.Conversation isStreaming={streaming}/>{content}</>;
    }
    return content;
  };
  return {Component,Outlet,receive(data){
    const {method,args,id}=data as {method:string;args:unknown[];id?:number};
    void execute(method,args).then(value=>{if(id) send('result',id,true,value);},
      ()=>{if(id) send('result',id,false);});
  }};
}
