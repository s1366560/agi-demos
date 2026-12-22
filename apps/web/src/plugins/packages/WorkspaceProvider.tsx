import { createContext, useContext, useMemo, useRef, useSyncExternalStore, type ComponentType } from 'react';
import type { ClientPluginProviderProps, PluginUiSdk } from '@agistack/plugin-ui-sdk';
import type { FrameChannel } from '@/host/frame/channel';
import { workspaceController } from '@/host/frame/workspaceController';
import { workspaceChannel, type WorkspaceState, type SidebarProps, type SelectorProps } from '@/host/frame/workspaceChannel';
import { usePackageBindings } from './composition';
import { mcpCommands } from './McpCommands';

type Frame = ComponentType<{sdk:PluginUiSdk;channel:FrameChannel} & Record<string,unknown>>;
type Input = {
  sdk:PluginUiSdk; Frame:Frame; role:WorkspaceState['role']; name?:string;
  selector?:SelectorProps;sidebar?:SidebarProps;active?:()=>boolean;
  frameProps?:Record<string,unknown>;
};
const idle = () => () => {};
const Page = createContext<PluginUiSdk|null>(null);

function Surface({sdk,Frame,role,name,selector,sidebar,active,frameProps}:Input) {
  const {workspace,chat,agent,mcpSdk,pages} = usePackageBindings();
  const controller = workspace && 'controller' in workspace ? workspace.controller : undefined;
  const lease = pages?.get('agistack.mcp');
  const generation = useSyncExternalStore(mcpSdk?.scope.subscribe ?? idle,
    ()=>mcpSdk?.scope.getSnapshot().capabilityGeneration);
  const mcp = useMemo(()=>role === 'terminal' ? mcpCommands(sdk.pluginId,mcpSdk,lease) : null,
    [role,sdk.pluginId,mcpSdk,lease,generation]);
  const source = chat?.activeSession ?? agent?.activeSession;
  const summary = useSyncExternalStore(source?.subscribe ?? idle,()=> source?.getWorkspaceSummary?.());
  const desktop = window.agistackDesktop;
  const navigation = sidebar?.navigation;
  const state = useMemo<WorkspaceState>(()=>({
    role, mcp:mcp ? generation ?? 0 : undefined,
    picker:!!desktop?.pickWorkspace,folders:!!desktop?.pickWorkspaceFolders,open:!!desktop?.openPathInApp,
    sessionWorkspace:(role === 'panel' || role === 'terminal' || role === 'sidebar') && summary ? {
      session_id:summary.session_id,workspace_root:summary.workspace_root,workspace_binding:summary.workspace_binding,
    } : undefined,
    selection:selector && {value:selector.value,session:selector.session,disabled:selector.disabled},
    navigation:navigation && {sessions:navigation.sessions,sessionSummaries:navigation.sessionSummaries,
      activeSessionId:navigation.activeSessionId},
  }),[role,mcp,generation,desktop,summary,selector?.value,selector?.session,selector?.disabled,
    navigation?.sessions,navigation?.sessionSummaries,navigation?.activeSessionId]);
  // The background document may surface a workspace review only after the
  // user invokes that notice from the host. A guest message cannot grant it.
  const approval = useRef(0);
  const pageSdk = useMemo<PluginUiSdk>(()=>role !== 'controller' ? sdk : {...sdk,ui:{...sdk.ui,
    publishNotice(input) {
      const action = input.action;
      if (action?.id !== 'open_record') return sdk.ui.publishNotice?.(input);
      sdk.ui.publishNotice?.({...input,action:{...action,run:()=>{
        approval.current = performance.now()+1500;
        return action.run();
      }}});
    },
  }},[sdk,role]);
  const acceptReview = () => {
    const active = approval.current > performance.now();
    approval.current = 0;
    return active;
  };
  const current = useRef({sdk,state,controller:controller!,mcp,selector,sidebar,name,active,acceptReview});
  current.current = {sdk,state,controller:controller!,mcp,selector,sidebar,name,active,acceptReview};
  const channel = useMemo(()=>workspaceChannel(()=>current.current),[controller,sdk,role,name]);
  if (!controller || !sdk.execution || sdk.pluginId !== 'agistack.dev-workspace') return null;
  return <Frame {...frameProps} sdk={pageSdk} channel={{...channel,state}}/>;
}

// Hooks shared with the Agent never execute the workspace package. They read
// one isolated controller's data and issue narrow commands to that same lease.
export function workspacePorts(component:unknown,labels:(dictionary:unknown)=>void) {
  if (!component) return;
  const Frame = component as Frame;
  const controller = workspaceController(labels);
  function WorkspaceSelector(selector:SelectorProps) {
    const sdk = useContext(Page);
    return sdk && <Surface sdk={sdk} Frame={Frame} role="selector" selector={selector}/>;
  }
  function WorkspaceTreeSidebar(sidebar:SidebarProps) {
    const sdk = useContext(Page);
    return sdk && <Surface sdk={sdk} Frame={Frame} role="sidebar" sidebar={sidebar}/>;
  }
  const commands = {...controller.commands,WorkspaceSelector};
  return {controller,Frame,WorkspaceTreeSidebar,
    Terminal:({sdk,viewMounted}:{sdk:PluginUiSdk;viewMounted?:boolean})=><Surface sdk={sdk} Frame={Frame} role="terminal" frameProps={{visible:viewMounted}}/>,
    workspaceScope:controller.snapshot.source,
    useWorkspaceRuntime:()=>useContext(Page),
    useAgentWorkspace(){
      const info = useSyncExternalStore(controller.snapshot.subscribe,controller.snapshot.read);
      return {workspace:commands, workspaceInfo:info,workspaceRevision:info?.revision,
        defaultWorkspaceRoot:info?.folders.length === 1 ? info.current_root : null};
    },
    useWorkspaceRescan:()=>controller.rescan,
  };
}

export function WorkspaceProvider({sdk,hostRuntime,children}:ClientPluginProviderProps) {
  const {workspace} = usePackageBindings();
  if (!workspace || !('Frame' in workspace)) return children;
  return <Page.Provider value={sdk}>
    <div style={{position:'fixed',width:1,height:1,left:-8,top:-8,overflow:'clip'}}><Surface sdk={sdk} Frame={workspace.Frame} role="controller" active={hostRuntime.isViewActive}/></div>
    {children}
  </Page.Provider>;
}

export function WorkspacePanel({sdk,Frame,name,...props}:{sdk:PluginUiSdk;Frame:unknown;name:string} & Record<string,unknown>) {
  return <Surface sdk={sdk} Frame={Frame as Frame} role="panel" name={name} frameProps={props}/>;
}
