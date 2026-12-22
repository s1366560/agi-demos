import { createContext, useContext, useMemo, useState, type ComponentType } from 'react';
import { createSessionContext, type ClientPluginProviderProps, type PluginUiSdk } from '@agistack/plugin-ui-sdk';
import type { AgentPorts } from '@agistack/agent-runtime-ui/ports';
import type { PlanSnapshot } from '@agistack/plan-todo-ui';
import { planChannel } from '@/host/frame/planChannel';

type Frame = ComponentType<{sdk:PluginUiSdk;planRole:string;[key:string]:unknown}>;
type State = {sdk:PluginUiSdk; channel:ReturnType<typeof planChannel>; snapshot?:PlanSnapshot};
type Mode = 'execute'|'plan';
type TabControls = {visible?:boolean;shortcut?:(event:unknown)=>void};

// A separate context for each lease prevents a parked tab from obtaining
// another session's data. Only the hidden controller has the action port.
export function planSurfaces(component:unknown,onLabels:(input:unknown)=>void) {
  if (!component) return;
  const Surface = component as Frame;
  const local = createContext<State | undefined>(undefined);
  const session = createSessionContext<State>();
  function useCurrent() {
    const value = useContext(local);
    const published = session.useValue();
    return value ?? published;
  }
  function PlanProvider({sdk,children}:ClientPluginProviderProps) {
    const [snapshot,publish] = useState<PlanSnapshot>();
    const channel = useMemo(()=>planChannel(sdk.scope.getSnapshot().sessionId,publish),[sdk]);
    const value = useMemo(()=>({sdk,channel,snapshot}),[sdk,channel,snapshot]);
    return <local.Provider value={value}>
      <div hidden><Surface sdk={sdk} planRole="controller" planChannel={channel} onLabels={onLabels}/></div>
      <session.Publish value={value}/>
      {children}
    </local.Provider>;
  }
  function Panel({role,draftMode,onChangeExecutionMode,visible,shortcut}:TabControls & {
    role:'mode'|'todos'|'review'|'tab'; draftMode?:Mode; onChangeExecutionMode?:(value:Mode)=>void;
  }) {
    const current = useCurrent();
    if (!current?.snapshot) return null;
    const {sdk,channel,snapshot} = current;
    function invoke(method:string,...args:unknown[]) {
      if (method === 'select' && role === 'mode' && (args[0] === 'execute' || args[0] === 'plan')) {
        return onChangeExecutionMode?.(args[0]);
      }
      if (method === 'approve' && ((role !== 'tab' && role !== 'review' && role !== 'todos') ||
          args[1] !== snapshot!.plan?.version || typeof args[0] !== 'boolean')) return;
      if (['approve','changeMode','refreshPlanAndMode','refreshTodos','verifyMode'].includes(method)) {
        return channel.call(method,...args);
      }
    }
    return <Surface sdk={sdk} planRole={role} planSnapshot={snapshot} draftMode={draftMode}
      visible={visible} shortcut={shortcut} planInvoke={invoke}/>;
  }
  function usePorts() {
    const state = useCurrent();
    const channel = state?.channel;
    const snapshot = state?.snapshot;
    const actions = useMemo(()=>{
      if (!channel) return;
      const refreshByTool = new Map(['submit_plan','todo_write'].map((tool,i)=>[tool,
        (id:string)=>channel.call(i ? 'refreshTodos':'refreshPlanAndMode',id).catch(()=>{})]));
      return { refreshByTool, onResume:channel.onResume,
        applyDraftMode:(id:string,mode:Mode)=>channel.call('applyDraftMode',id,mode),
        changeMode:(mode:Mode)=>{ void channel.call('changeMode',mode).catch(()=>{}); },
      };
    },[channel]);
    return useMemo(()=>actions && snapshot ? {
      ...actions,mode:snapshot.mode,pendingApproval:snapshot.plan?.status === 'pending_approval',todoCount:snapshot.todos.length,
    } : undefined,[actions,snapshot]);
  }
  const ModeToggle:AgentPorts['ModeToggle'] = props => <Panel role="mode" {...props}/>;
  return {PlanProvider, usePorts, ModeToggle, PlanReviewCard:()=> <Panel role="review"/>,
    TodoDock:()=> <Panel role="todos"/>, Tab:({visible,shortcut}:TabControls)=> <Panel role="tab" visible={visible} shortcut={shortcut}/>};
}
