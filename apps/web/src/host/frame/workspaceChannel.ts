import type { PluginUiSdk } from '@agistack/plugin-ui-sdk';
import type { WorkspacePorts } from '@agistack/dev-workspace-ui/runtime';
import type { WorkspaceTreeSidebarProps } from '@agistack/dev-workspace-ui/sidebar';
import type { ComponentProps } from 'react';
import type { AgentPorts } from '@agistack/agent-runtime-ui/ports';
import { workspaceTerminal } from './workspaceTerminal';
import { workspacePopup } from './workspacePopup';
import type { FrameChannel } from './channel';
import type { WorkspaceController } from './workspaceController';

export type SelectorProps = ComponentProps<NonNullable<NonNullable<AgentPorts['workspace']>['WorkspaceSelector']>>;
export type SidebarProps = Omit<WorkspaceTreeSidebarProps,'navigation'> & {
  navigation:Omit<WorkspaceTreeSidebarProps['navigation'],'SessionMenu'> & {
    openSessionMenu?:(id:string,x:number,y:number)=>void;
  };
};
export type WorkspaceRole = 'controller'|'selector'|'sidebar'|'terminal'|'panel';
export type WorkspaceState = {
  role:WorkspaceRole;
  mcp?:number;
  picker:boolean;
  folders:boolean;
  open:boolean;
  sessionWorkspace?:WorkspacePorts['sessionWorkspace'];
  selection?:Pick<SelectorProps,'value'|'session'|'disabled'>;
  navigation?:Pick<SidebarProps['navigation'],'sessions'|'activeSessionId'|'sessionSummaries'>;
};
type Options = {
  sdk:PluginUiSdk;
  state:WorkspaceState;
  name?:string;
  controller:WorkspaceController;
  mcp:WorkspacePorts['mcp'];
  selector?:SelectorProps;
  sidebar?:SidebarProps;
  active?:()=>boolean;
  acceptReview?:()=>boolean;
};

function path(value:unknown):value is string {
  return typeof value === 'string' && value.length > 0 && value.length < 8192 && !/[\r\n\0]/.test(value);
}

export function workspaceChannel(read:()=>Options):FrameChannel {
  let terminal:ReturnType<typeof workspaceTerminal>|undefined;
  let popup:ReturnType<typeof workspacePopup>|undefined;
  let element:HTMLIFrameElement|undefined;
  let lifetime:AbortSignal|undefined;
  return {
    kind:'workspace',
    connect(post,signal,frame) {
      const {sdk,state,controller,name} = read();
      const role = state.role;
      if (sdk.pluginId !== 'agistack.dev-workspace' || !sdk.execution) throw Error('Workspace lease required');
      element = frame;
      lifetime = signal;
      frame.dataset.workspaceRole = role;
      if (role === 'terminal' || (role === 'panel' && name === 'terminal')) terminal = workspaceTerminal(sdk,post,signal);
      if (role === 'sidebar' || role === 'selector' || role === 'controller') popup = workspacePopup(frame,post,signal);
      if (role !== 'controller') return;
      frame.tabIndex = -1;
      controller.connect(post,signal,frame);
      const dispatch = (method:string,...args:unknown[]) => {
        if (!signal.aborted && read().active?.() !== false) post({method,args});
      };
      const desktop = window.agistackDesktop;
      const picked = desktop?.onWorkspacePicked?.((...args)=>dispatch('picked',...args));
      const added = desktop?.onFoldersAdded?.((...args)=>dispatch('added',...args));
      signal.addEventListener('abort',()=>{ picked?.(); added?.(); },{once:true});
    },
    request(method,args,gesture) {
      const {sdk,state,controller,mcp,selector,sidebar,name} = read();
      if (!lifetime || lifetime.aborted || !element || !sdk.execution || sdk.pluginId !== 'agistack.dev-workspace') throw Error();
      const {role,sessionWorkspace} = state;
      const desktop = window.agistackDesktop;
      const [a,b,c] = args;
      if (role === 'controller') {
        if (method === 'popup' && popup) return popup(a, a === 'dialog' && read().acceptReview?.() === true,false);
        return controller.receive(method,args);
      }
      if (method === 'revision') return controller.invalidate(a);
      if (method.startsWith('terminal.') && terminal) return terminal(method,args);
      if (role === 'terminal' && mcp) {
        if (method === 'modes') return mcp.execdModes();
        if (method === 'mount' && gesture && a && typeof a === 'object') {
          return mcp.mountExecd(a as Parameters<typeof mcp.mountExecd>[0]);
        }
      }
      if (popup && method === 'popup') return popup(a,gesture,role === 'selector');
      if (role === 'sidebar' && sidebar) {
        const {navigation,host} = sidebar;
        if (method === 'search' && typeof a === 'string' && a.length <= 4096) return navigation.search(a);
        if (gesture && method === 'new' && (a == null || (path(a) &&
            controller.snapshot.read()?.workspaces.some(w=>w.primary_root === a)))) {
          return navigation.handleNewSession(a ?? undefined);
        }
        if (gesture && typeof a === 'string' && navigation.sessions.includes(a)) {
          if (method === 'select') {
            const result = navigation.selectAndHydrate(a);
            host.onNavigateView('agistack.agent-runtime:chat');
            return result;
          }
          if (method === 'menu' && typeof b === 'number' && typeof c === 'number' && Number.isFinite(b) && Number.isFinite(c)) {
            const box = element.getBoundingClientRect();
            return navigation.openSessionMenu?.(a,box.x+Math.min(box.width,Math.max(0,b)),box.y+Math.min(box.height,Math.max(0,c)));
          }
        }
        if (method === 'folder' && a === (sdk.scope.getSnapshot().sessionId ?? 'default') && path(b)) {
          const allowed = sessionWorkspace?.workspace_binding?.folders.map(f=>f.path) ??
            controller.snapshot.read()?.workspaces.flatMap(w=>w.folders.map(f=>f.path));
          if (allowed?.includes(b)) return sdk.rightbar?.openResource({
            entryId:sdk.pluginId+':files',contentId:'guide',title:sdk.ui.translate('rightbar.tab.files'),params:{folderRoot:b},
          });
        }
      }
      if (role === 'selector' && selector && !selector.disabled && a && typeof a === 'object' &&
          'folders' in a && Array.isArray(a.folders) && a.folders.length && 'workspace_id' in a &&
          path(a.workspace_id) && 'revision' in a && Number.isSafeInteger(a.revision) &&
          a.folders.every(f=>f && path(f.path) && path(f.source_root))) {
        // Choosing a new directory can complete after the initiating gesture.
        // This changes only the unsent draft, never an existing session.
        const draft = a as Parameters<SelectorProps['onChange']>[0];
        if (method === 'change' && !selector.session) return selector.onChange(draft);
        if (method === 'copy' && selector.session && gesture) return selector.onCopy(draft);
      }
      if (gesture && (role === 'sidebar' || role === 'selector')) {
        if (method === 'pick' && state.picker) return desktop?.pickWorkspace?.();
        if (method === 'folders' && state.folders) return desktop?.pickWorkspaceFolders?.();
      }
      if (gesture && role === 'panel' && name === 'files' && path(a)) {
        if (method === 'copyPath') return navigator.clipboard.writeText(a);
        if (method === 'openPath' && state.open && !/(^|[\\/])\.\.([\\/]|$)/.test(a)) {
          const roots = sessionWorkspace?.workspace_binding?.folders.map(f=>f.path) ??
            (sessionWorkspace?.workspace_root ? [sessionWorkspace.workspace_root] :
              controller.snapshot.read()?.folders.map(f=>f.path) ?? []);
          if (roots.some(root=>a.startsWith(root.replace(/[\\/]+$/,'')+'/'))) return desktop?.openPathInApp?.(a);
        }
      }
      throw Error('Unavailable workspace operation');
    },
  };
}
