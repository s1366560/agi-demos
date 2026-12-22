import { useEffect, useLayoutEffect, useMemo, useState } from 'react';
import type { HostRuntimeBridgeApi, HostViewContext, PluginUiSdk } from '@agistack/plugin-ui-sdk';
import type { WorkspacePorts } from '@agistack/dev-workspace-ui/runtime';
import type { GuestEnvironment, GuestExtension } from './channel';
import type { WorkspaceState } from './workspaceChannel';

type WorkspaceModule = typeof import('@agistack/dev-workspace-ui');
type Runtime = NonNullable<ReturnType<WorkspaceModule['useWorkspaceRuntime']>>;
type Selection = NonNullable<ReturnType<WorkspaceModule['useAgentWorkspace']>['workspace']>;

export function workspaceGuest(env:GuestEnvironment):GuestExtension {
  const {sdk,module,boot,send,request} = env;
  const state = () => env.getState() as WorkspaceState;
  const role = state().role;
  const ui = module.agistackUi;
  const ports = (ui?.ports?.version === 1 ? ui.ports.bindings : undefined) as WorkspaceModule;
  if (!ports?.MountedWorkspaceProvider || !ports?.WorkspacePortsProvider || !ports?.createFileClient ||
      !ports.useWorkspaceRuntime || !ports.useAgentWorkspace || !ports.useWorkspaceRescan || !ports.WorkspaceTreeSidebar ||
      sdk.pluginId !== 'agistack.dev-workspace') throw Error('Unsupported workspace');
  const {MountedWorkspaceProvider:Provider, WorkspacePortsProvider:Ports, WorkspaceTreeSidebar:Sidebar} = ports;
  const Tab = module[boot.name];
  const Terminal = ui.views?.terminal;
  const isPanel = role === 'panel';
  const isController = role === 'controller';
  // Concurrent documents share metadata errors. The controller owns an
  // unavailable registry. The sidebar keeps its own unconfirmed edit inline.
  let needsCheck = false;
  const providerSdk:PluginUiSdk = isController ? sdk : {...sdk,ui:{...sdk.ui,publishNotice(input) {
    if (input.id === 'workspace' && !(role === 'sidebar' && needsCheck)) return;
    sdk.ui.publishNotice?.(input);
  }}};
  const root = document.getElementById('root')!;
  const files = ports.createFileClient(sdk);
  const hostRuntime = {isViewActive:()=>true,navigate:sdk.ui.navigate,notify:sdk.ui.notify} as HostRuntimeBridgeApi;
  const picker = () => request<string|null>('pick');
  const folders = () => request<string[]>('folders');
  const search = (q:string) => request<Awaited<ReturnType<import('@agistack/dev-workspace-ui/sidebar').WorkspaceTreeSidebarProps['navigation']['search']>>>('search',q);
  const openFolder = (...args:Parameters<WorkspacePorts['openFolder']>)=>send('folder',...args);
  const selectAndHydrate = (id:string) => request<void>('select',id);
  const handleNewSession = (path?:string) => request<void>('new',path);
  const openPathInApp = (path:string)=>request<boolean>('openPath',path);
  const copyPath = (path:string)=>request<void>('copyPath',path);
  let picked:((path:string,selected?:string[])=>void)|undefined;
  let added:((paths:string[])=>void)|undefined;
  const desktop = {
    onWorkspacePicked(f:typeof picked) {picked=f;return ()=>{picked=undefined;};},
    onFoldersAdded(f:typeof added) {added=f;return ()=>{added=undefined;};},
  };
  let seq = 0;
  let live:((data:Record<string,unknown>)=>void)|undefined;
  const terminal:WorkspacePorts['terminal'] = (id,receive,status,session) => {
    const token = ++seq;
    return {
      connect() {
        live = data=>{
          if (data.terminal !== token) return;
          if (typeof data.status === 'boolean') status(data.status);
          else if (data.frame) receive(data.frame as Parameters<typeof receive>[0]);
        };
        void request('terminal.open',token,id,session).catch(()=>{if(seq===token) status(false);});
      },
      send:frame=>send('terminal.send',token,frame),
      close() { if(seq===token) live=undefined; send('terminal.close',token); },
    };
  };
  let api:{runtime:Runtime; workspace:Selection; rescan?:()=>Promise<void>}|undefined;
  async function execute(id:number,method:string,args:unknown[]) {
    try {
      if (!api) throw Error();
      const {runtime,workspace,rescan} = api;
      const invoke = () => {
        switch (method) {
          case 'ensure': return runtime.ensure();
          case 'prepare': return workspace.prepare(args[0] as Parameters<Selection['prepare']>[0]);
          case 'files': return workspace.files(new URLSearchParams(String(args[0])),args[1] as Parameters<Selection['files']>[1]);
          case 'reload': return runtime.reload();
          case 'rescan': if (rescan) return rescan(); break;
        }
        throw Error('Unsupported workspace operation');
      };
      send('result',id,await invoke());
    } catch (error) { send('result',id,undefined,error instanceof Error && error.message || true); }
  }

  function SessionMenu({id}:{id:string}) {
    const name = state().navigation?.sessionSummaries[id]?.title || id;
    const label = sdk.ui.translate('session.manage',{name});
    return <button type="button" className="ws-icon" aria-label={label !== 'session.manage' ? label :
      (sdk.scope.getSnapshot().locale.startsWith('zh') ? '管理会话 ' : 'Manage ')+name}
      onClick={event=>{
        const box = event.currentTarget.getBoundingClientRect();
        send('menu',id,box.right,box.bottom);
      }}>⋯</button>;
  }
  function Content(props:Record<string,unknown>) {
    const runtime = ports.useWorkspaceRuntime()!;
    const {workspace} = ports.useAgentWorkspace();
    const rescan = ports.useWorkspaceRescan();
    const [ready,setReady] = useState(false);
    const current = state();
    const mcp = useMemo<WorkspacePorts['mcp']>(()=> current.mcp == null ? null : {
      execdModes:()=>request('modes'),mountExecd:value=>request('mount',value),
    },[current.mcp]);
    useLayoutEffect(()=>{
      let watching = true;
      const stop = runtime.store.subscribe((next,previous)=>{
        needsCheck = next.check;
        if (next.workspaceInfo === previous.workspaceInfo) return;
        if (isController) send('snapshot',next.workspaceInfo);
        else if (next.workspaceInfo?.revision != null) send('revision',next.workspaceInfo.revision);
      });
      if (isController && workspace) {
        api = {runtime,workspace,rescan};
        send('ready',ui.translations);
      }
      void runtime.ensure().then(()=>{if(watching)setReady(true);});
      return ()=>{watching=false;stop();api=undefined;};
    },[runtime,workspace,rescan]);

    useEffect(()=>{
      if (!isController && role !== 'selector' && role !== 'sidebar') return;
      let previous = 'close';
      function changed() {
        const mode = document.querySelector('dialog[open],[role=dialog]:not(.ws-env-panel)') ? 'dialog'
          : document.querySelector('.ws-env-panel') ? 'menu' : 'close';
        if (mode === previous) return;
        previous = mode;
        if (mode === 'close') root.style.justifyContent = '';
        send('popup',mode);
      }
      const observer = new MutationObserver(changed);
      observer.observe(document.body,{childList:true,subtree:true,attributes:true,attributeFilter:['open']});
      changed();
      return ()=>observer.disconnect();
    },[]);

    if (!ready || isController) return null;
    const value:WorkspacePorts = {
      sessionWorkspace:current.sessionWorkspace, mcp, files, terminal, openFolder,
      pickWorkspace:current.picker ? picker : undefined,
      pickWorkspaceFolders:current.folders ? folders : undefined,
      openPathInApp:current.open ? openPathInApp : undefined,copyPath,
    };
    const Selector = workspace?.WorkspaceSelector;
    return <Ports value={value}>
      {role === 'terminal' && props.visible !== false && <Terminal sdk={sdk}/>}
      {isPanel && <Tab {...props}/>}
      {role === 'sidebar' && current.navigation && <Sidebar
        host={{...props.host as HostViewContext,onNavigateView:()=>{}}}
        navigation={{...current.navigation,SessionMenu,search,selectAndHydrate,handleNewSession}}/>}
      {role === 'selector' && Selector && current.selection && <Selector {...current.selection}
        onChange={draft=>send('change',draft)} onCopy={draft=>send('copy',draft)}/>}
    </Ports>;
  }
  if (role === 'selector') {
    const style = document.createElement('style');
    style.textContent = 'html,body,#root{background:transparent!important;overflow:hidden!important}.ws-environment{width:100%;margin:0 auto!important;flex-wrap:nowrap!important;}';
    document.head.append(style);
  }
  return {
    Component:props=><Provider sdk={providerSdk} hostRuntime={hostRuntime}
      panel={isPanel || role === 'selector'} {...(isController ? {desktop} : {})}>
      <Content {...props}/>
    </Provider>,
    receive(value) {
      const data = value as {method:string;id:number;args:unknown[];terminal?:number;bottom?:boolean};
      if (data.terminal) return live?.(data);
      if (data.method === 'dismiss') {
        document.body.dispatchEvent(new PointerEvent('pointerdown',{bubbles:true}));
        document.querySelector('dialog[open]')?.dispatchEvent(new Event('cancel',{cancelable:true}));
      }
      if (data.method === 'position') {
        root.style.justifyContent = data.bottom ? 'end' : '';
        window.dispatchEvent(new Event('resize'));
      }
      if (!isController) return;
      if (data.method === 'refresh') { void api?.runtime.refresh(); return; }
      if (data.method === 'picked') return picked?.(data.args[0] as string,data.args[1] as string[]|undefined);
      if (data.method === 'added') return added?.(data.args[0] as string[]);
      if (data.id) void execute(data.id,data.method,data.args);
    },
  };
}
