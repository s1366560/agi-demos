import { expect, it, vi } from 'vitest';
import { createTestUiSdk } from '@agistack/plugin-testkit/ui';
import { createWorkspaceStore, createWorkspaceClient } from './runtime';
import { commitWorkspaceSelection } from './selection';
import { chooseBranch, draftWorkspace, prepareWorkspace, previewSelection, restoreWorkspace } from './environment';

const folders = [
  {name:'web',path:'/src/web',git_branch:'main',is_primary:true},
  {name:'docs',path:'/docs',is_primary:false},
];
const profile = {workspace_id:'team',name:'Web',primary_root:'/src/web',folders};
const info = {revision:7,workspace_id:'other',current_root:'/other',folders:[],recent_workspaces:[],workspaces:[profile]};
const tree = {branch:'fix',path:'/trees/fix',head:'a'.repeat(40),bare:false};
const options = {branches:['main','fix','test'],remotes:['origin/dev'],upstreams:{},worktrees:[tree]};
it('appends a batch once at the version seen by the picker, preserving prior order', async () => {
  const fetch = vi.fn().mockResolvedValue(info);
  const {sdk} = createTestUiSdk('agistack.dev-workspace',{fetch});
  const store = createWorkspaceStore();
  store.getState().setWorkspaceInfo(info);
  await commitWorkspaceSelection(createWorkspaceClient(sdk,store), ['/docs','/app','/api','/api'],{
    mode:'add-folder',root:profile.primary_root,mounted:new Set(['/src/web','/docs']),revision:6,
  });
  expect(fetch).toHaveBeenCalledTimes(1);
  expect(fetch.mock.calls[0][1].method).toBe('PUT');
  expect(JSON.parse(fetch.mock.calls[0][1].body)).toEqual({revision:6,workspace_root:'/src/web',folders:['/src/web','/docs','/app','/api']});
});
it('preselects all roots of a non-active profile and reuses worktrees without switching', async () => {
  const draft = draftWorkspace(info,profile.primary_root)!;
  expect(draft.folders.map(f=>f.path)).toEqual(['/src/web','/docs']);
  draft.folders[0] = chooseBranch(draft.folders[0], 'fix', options);
  expect(draft.folders[0].path).toEqual(tree.path);
  const fetch = vi.fn().mockResolvedValue(options);
  const {sdk} = createTestUiSdk('agistack.dev-workspace',{fetch});
  const result = await prepareWorkspace(sdk,info,draft);
  expect(result.folders[0].path).toEqual('/trees/fix');
  expect(fetch.mock.calls.every(([path, init])=>path.startsWith('/worktrees?') && !init?.method)).toBe(true);
});
it('previews only existing folders and recovers after a lost worktree response', async () => {
  const draft = draftWorkspace(info,profile.primary_root)!;
  draft.folders[0] = chooseBranch(draft.folders[0], 'test', options);
  expect(previewSelection(draft).folders.map(f=>f.path)).toEqual(['/docs']);
  const fetch = vi.fn().mockResolvedValueOnce(options).mockResolvedValueOnce({worktrees:[]}).mockRejectedValueOnce(new Error('offline'));
  const {sdk} = createTestUiSdk('agistack.dev-workspace',{fetch});
  await expect(prepareWorkspace(sdk, info,draft)).rejects.toThrow('offline');
  const request = JSON.parse(fetch.mock.calls[2][1].body);
  expect(request).toMatchObject({workspace_id:'team',revision:7,folder_root:'/src/web',mode:'existing',branch:'test'});
  const created = {...tree, branch:'test',path:'/trees/'+request.dir_name};
  fetch.mockResolvedValueOnce({...options,worktrees:[created]}).mockResolvedValueOnce({worktrees:[]});
  const result = await prepareWorkspace(sdk, info,draft);
  expect(result.folders[0].path).toBe(created.path);
  expect(fetch.mock.calls.filter(([path])=>path==='/worktrees')).toHaveLength(1);
  await expect(prepareWorkspace(sdk,{...info,revision:8},draft)).rejects.toThrow();
});

it('restores the exact subset across restart only while all source paths still belong to this profile', () => {
  const draft = draftWorkspace(info,profile.primary_root)!;
  draft.folders = [chooseBranch(draft.folders[0],'test',options)];
  expect(restoreWorkspace({...info,revision:8},draft)).toEqual({...draft,revision:8});
  expect(restoreWorkspace({...info,revision:8,workspaces:[{...profile,folders:folders.slice(1)}]},draft)).toBe(draft);
});
