import { useEffect, useLayoutEffect } from 'react';
import type { PluginUiSdk } from '@agistack/plugin-ui-sdk';
import { PlanContext, PlanProvider, usePlan, type Snapshot } from './provider';
import { PlanReviewCard, ModeToggle, TodoDock } from './composer';
import { PlanPreviewTab } from './PlanPreviewTab';

export type PlanSnapshot = Snapshot & { sessionId:string|null; modeUnconfirmed?:boolean };
type Mode = 'execute'|'plan';
type Port = {
  publish:(event:string,value:unknown)=>void;
  bind:(actions:Pick<ReturnType<typeof usePlan>,'applyDraftMode'|'changeMode'|'approve'|'refreshPlanAndMode'|'refreshTodos'|'verifyMode'>)=>()=>void;
  invoke:(method:string,...args:unknown[])=>Promise<void>;
};

// Only the controller owns subscriptions, mode writes and receipt recovery.
// Each other document renders the same lease's data without replaying effects.
function Controller({port}:{port:Port}) {
  const value = usePlan();
  const {mode,plan,todos,failed,deciding,modeUnconfirmed,sdk,onResume} = value;
  const sessionId = sdk?.scope.getSnapshot().sessionId ?? null;
  const {applyDraftMode,changeMode,approve,refreshPlanAndMode,refreshTodos,verifyMode} = value;
  useLayoutEffect(()=>port.bind({applyDraftMode,changeMode,approve,refreshPlanAndMode,refreshTodos,verifyMode}),
    [port,applyDraftMode,changeMode,approve,refreshPlanAndMode,refreshTodos,verifyMode]);
  useLayoutEffect(()=>{
    port.publish('snapshot',{sessionId,mode,plan,todos,failed,deciding,modeUnconfirmed} satisfies PlanSnapshot);
  },[port,sessionId,mode,plan,todos,failed,deciding,modeUnconfirmed]);
  useEffect(()=>onResume(id=>port.publish('resume',id)),[port,onResume]);
  return null;
}

export function PlanSurface({sdk,planRole,planSnapshot,planPort:port,draftMode}:{
  sdk:PluginUiSdk; planRole:string; planSnapshot?:PlanSnapshot; planPort:Port; draftMode?:Mode;
}) {
  if (planRole === 'controller') return <PlanProvider sdk={sdk}><Controller port={port}/></PlanProvider>;
  if (!planSnapshot || planSnapshot.sessionId !== sdk.scope.getSnapshot().sessionId) return null;
  const {invoke} = port;
  return <PlanContext.Provider value={{...planSnapshot,sdk,
    refreshPlanAndMode:id=>invoke('refreshPlanAndMode',id),
    refreshTodos:id=>invoke('refreshTodos',id),
    changeMode:mode=>invoke('changeMode',mode),
    verifyMode:()=>invoke('verifyMode'),
    approve:(accept,version,feedback)=>invoke('approve',accept,version,feedback),
    applyDraftMode:async()=>{ throw Error('Draft belongs to the session controller'); },
    onResume:()=>()=>{},
  }}>
    {planRole === 'review' && <PlanReviewCard/>}
    {planRole === 'todos' && <TodoDock/>}
    {planRole === 'mode' && <ModeToggle draftMode={draftMode} onChangeExecutionMode={mode=>void invoke('select',mode)}/>}
    {planRole === 'tab' && <PlanPreviewTab sdk={sdk}/>}
  </PlanContext.Provider>;
}
