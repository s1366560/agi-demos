import {expect,it,vi} from 'vitest';
import type { PluginUiSdk } from '@agistack/plugin-ui-sdk';
import type { WorkspaceInfoDto } from '@agistack/dev-workspace-contracts/generated/WorkspaceInfoDto';
import { workspaceController } from './workspaceController';
import { workspaceChannel,type WorkspaceRole } from './workspaceChannel';
import { draftWorkspace,restoreWorkspace } from '@/plugins/packages/WorkspaceSnapshot';

const folder = {name:'project',path:'/project',is_primary:true,git_branch:'main'};
const nested = {...folder,path:'/project/service',is_primary:false,git_branch:'1234abc'};
const info:WorkspaceInfoDto = {
  revision:8,current_root:folder.path,recent_workspaces:[],folders:[folder,nested],
  workspaces:[{workspace_id:'test',name:'workspace',primary_root:folder.path,folders:[folder,nested]}],
};

function setup(role:WorkspaceRole='controller') {
  const labels = vi.fn();
  const controller = workspaceController(labels);
  const frame = document.createElement('iframe');
  const sdk = {pluginId:'agistack.dev-workspace',execution:{id:'lease'},
    scope:{getSnapshot:()=>({sessionId:'current'}),subscribe:()=>()=>{}}} as unknown as PluginUiSdk;
  const send = vi.fn();
  const abort = new AbortController();
  const mcp = {execdModes:vi.fn(),mountExecd:vi.fn()};
  const channel = workspaceChannel(()=>({controller,mcp,sdk,state:{role,picker:false,folders:false,open:false}}));
  channel.connect!(send,abort.signal,frame);
  return {request:channel.request!,controller,abort,labels,send,mcp};
}

it('keeps the unsent draft synchronous and creates no worktree until prepare crosses the workspace port',async()=>{
  const {controller,request,send,abort} = setup();
  const root = controller.commands.ensureRoot();
  expect(send).not.toHaveBeenCalled();
  request('ready',[{}],false);
  expect(send).toHaveBeenCalledWith({id:1,method:'ensure',args:[]});
  request('result',[1,info],false);
  expect(await root).toBeNull();
  const draft = controller.commands.draft!()!;
  expect(draft).toEqual(draftWorkspace(info));
  expect(draft.folders[1]).toMatchObject({branch:null,head:'1234abc'});
  draft.folders=[{...draft.folders[1],mode:'new',dir_name:'future'}];
  const restored = restoreWorkspace({...info,revision:9},draft);
  expect(restored).toEqual({...draft,revision:9});
  expect(controller.snapshot.source.fileResource('/project/service/file',3)?.params)
    .toMatchObject({path:'file',folderRoot:'/project/service',line:3});
  expect(send).toHaveBeenCalledTimes(1);
  const creating = controller.commands.prepare!(draft);
  expect(send).toHaveBeenLastCalledWith({id:2,method:'prepare',args:[draft]});
  abort.abort();
  await expect(creating).rejects.toThrow('Workspace unavailable');
  expect(controller.commands.draft!()).toBeNull();
  expect(()=>request('result',[2,draft],false)).toThrow();
  await expect(controller.commands.reload()).rejects.toThrow();
});

it('ignores earlier registry revisions and cannot publish an invalid projection from a retired or auxiliary frame',()=>{
  const {controller,request} = setup();
  request('snapshot',[info],false);
  request('snapshot',[{...info,revision:7}],false);
  expect(controller.snapshot.read()).toEqual(info);
  expect(()=>request('snapshot',[{...info,workspaces:[{}]}],false)).toThrow();
  const side=setup('sidebar');
  expect(()=>side.request('snapshot',[info],true)).toThrow();
  expect(()=>side.request('mount',[{}],true)).toThrow();
  expect(()=>side.request('terminal.open',[1,'pty','current'],true)).toThrow();
  expect(()=>side.request('folders',[],true)).toThrow();
});

it('gates mounting execd and checking the projected terminal session by the active lease',()=>{
  const {request,mcp,abort} = setup('terminal');
  expect(()=>request('mount',[{}],false)).toThrow();
  expect(()=>request('terminal.open',[2,'pty','other'],true)).toThrow();
  expect(()=>request('terminal.open',[3,'../pty','current'],true)).toThrow();
  request('mount',[{name:'demo'}],true);
  expect(mcp.mountExecd).toHaveBeenCalledWith({name:'demo'});
  abort.abort();
  expect(()=>request('mount',[{name:'revoked'}],true)).toThrow();
  expect(mcp.mountExecd).toHaveBeenCalledTimes(1);
});
