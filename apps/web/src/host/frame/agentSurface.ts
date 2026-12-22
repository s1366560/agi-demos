import type { ComponentType } from 'react';
import type { PluginUiSdk } from '@agistack/plugin-ui-sdk';
import type { AgentPorts } from '@agistack/agent-runtime-ui/ports';
import type { WorkspaceInfoDto } from '@agistack/dev-workspace-contracts/generated/WorkspaceInfoDto';
import type { FrameChannel } from './channel';

type Agent = typeof import('@agistack/agent-runtime-ui');
type Source = Agent['activeSession'];
type Navigation = ReturnType<Agent['useSessionNavigation']>;
export type SessionList = Pick<Navigation,'activeSessionId'|'sessions'|'sessionSummaries'|'sessionStatusById'>;
export type Timeline = ReturnType<Agent['useTimelinePreferences']['getState']>;
export type AgentState = Pick<AgentPorts,'workspaceRevision'|'skillsRevision'|'mode'|'todoCount'|'pendingApproval'> & {
  workspaceInfo?:WorkspaceInfoDto|null;
  session:string|null;headerWidth:number;
  turnTail?:string;
  plan:boolean; active:boolean; covered:boolean; timeline:Timeline;
  sidebar:boolean; rightbar:boolean; canRight:boolean; canBottom:boolean;
};

function read(key:string) {
  try { return localStorage.getItem('agistack.timeline.'+key); } catch { return null; }
}
function preferences(input:unknown):Timeline {
  const p = (input ?? {}) as Timeline;
  const d = p.timelineDensity;
  return {
    timelineDensity:d==='compact' || d==='detailed' || d==='verbose' ? d : 'standard',
    collapseTiming:p.collapseTiming==='on_next_input'?'on_next_input':'on_completion',
    autoCollapseTurns:p.autoCollapseTurns!==false,
    foldedReplies:p.foldedReplies==='final'?'final':'all',
  };
}

type Frame = ComponentType<{sdk:PluginUiSdk;channel:FrameChannel;[key:string]:unknown}>;
type Post = (data:unknown)=>void;
export type Chat = NonNullable<ReturnType<typeof agentSurface>>;

// One instance per authorized page, including during a rolling package upgrade.
// Auxiliary documents can call a narrow set of actions but never own a socket.
export function agentSurface(component:unknown) {
  if (!component) return;
  let timeline = preferences({timelineDensity:read('density'),collapseTiming:read('collapseTiming'),
    autoCollapseTurns:read('autoCollapse')!=='false',foldedReplies:read('foldedReplies')});
  const listeners = new Set<()=>void>();
  const notify = ()=>listeners.forEach(fn=>fn());
  function subscribe(fn:()=>void) { listeners.add(fn); return ()=>{listeners.delete(fn);}; }
  const empty:SessionList = {activeSessionId:null,sessions:[],sessionSummaries:{},sessionStatusById:{}};
  let list = empty;
  let snapshot:ReturnType<Source['getSnapshot']> = {sessionId:null,projections:undefined,teamTasks:undefined};
  const activeSession:Source = {
    subscribe,getSnapshot:()=>snapshot,
    getWorkspaceSummary:()=>snapshot.sessionId ? list.sessionSummaries[snapshot.sessionId] : undefined,
  };
  let post:Post|undefined;
  const calls = new Map<number,(ok:boolean,value?:unknown)=>void>();
  let serial=0;
  function invoke<T=void>(method:string,...args:unknown[]):Promise<T> {
    return new Promise<T>((resolve,reject)=>{
      if (!post || calls.size>=64) throw Error('Chat unavailable');
      const id=++serial;
      const timer=setTimeout(()=>finish(false),30000);
      function finish(ok:boolean,value?:unknown) {
        clearTimeout(timer);
        calls.delete(id);
        if (ok) resolve(value as T); else reject(Error('Chat action unavailable'));
      }
      calls.set(id,finish);
      post({method,args,id});
    });
  }
  return {
    Frame:component as Frame,activeSession,subscribe,invoke,
    read:()=>list, timeline:()=>timeline,
    preferences(input:unknown) {
      timeline=preferences(input);
      notify();
      try {
        const {timelineDensity:density,autoCollapseTurns:autoCollapse,collapseTiming,foldedReplies}=timeline;
        for (const [key,value] of Object.entries({density,autoCollapse,collapseTiming,foldedReplies})) {
          localStorage.setItem('agistack.timeline.'+key,String(value));
        }
      } catch { /* Live preference changes still apply. */ }
    },
    connect(send:Post, signal:AbortSignal) {
      post=send;
      signal.addEventListener('abort',()=>{
        if (post!==send) return;
        post=undefined;
        calls.forEach(finish=>finish(false));
        list=empty;
        snapshot={sessionId:null,projections:undefined,teamTasks:undefined};
        notify();
      },{once:true});
    },
    send:(method:string,...args:unknown[])=>post?.({method,args}),
    result:(id:unknown,ok:unknown,value:unknown)=>typeof id==='number' && calls.get(id)?.(ok===true,value),
    sessions(value:unknown) {
      const data=value as SessionList;
      if (!Array.isArray(data?.sessions) || !data.sessions.every(s=>typeof s==='string') ||
        !data.sessionSummaries || typeof data.sessionSummaries!=='object') throw Error();
      list={sessions:data.sessions,sessionSummaries:data.sessionSummaries,activeSessionId:data.activeSessionId,
        sessionStatusById:data.sessionStatusById ?? {}};
      notify();
    },
    project(value:unknown) {
      const next=value as typeof snapshot;
      if (!next || (next.sessionId!==null && (typeof next.sessionId!=='string' || next.sessionId.length>128))) throw Error();
      snapshot={sessionId:next.sessionId,projections:next.projections,teamTasks:next.teamTasks};
      notify();
      return snapshot.sessionId;
    },
  };
}
