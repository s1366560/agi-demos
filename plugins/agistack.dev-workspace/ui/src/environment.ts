import type { SessionWorkspaceBindingDto } from '@agistack/plugin-contracts/generated/SessionWorkspaceBindingDto';
import type { SessionWorkspaceFolderDto } from '@agistack/plugin-contracts/generated/SessionWorkspaceFolderDto';
import type { WorkspaceInfoDto } from '@agistack/dev-workspace-contracts/generated/WorkspaceInfoDto';
import type { WorkspaceFolderDto } from '@agistack/dev-workspace-contracts/generated/WorkspaceFolderDto';
import type { CreateWorktreeRequest } from '@agistack/dev-workspace-contracts/generated/CreateWorktreeRequest';
import type { GitOptionsDto } from '@agistack/dev-workspace-contracts/generated/GitOptionsDto';
import type { WorktreeDto } from '@agistack/dev-workspace-contracts/generated/WorktreeDto';
import type { PluginUiSdk } from '@agistack/plugin-ui-sdk';
import { folderBasename } from './workspaceUtils';

export type DraftFolder = SessionWorkspaceFolderDto & Partial<Pick<CreateWorktreeRequest, 'mode' | 'base_ref' | 'dir_name'>>;
export type WorkspaceDraft = Omit<SessionWorkspaceBindingDto, 'folders'> & {folders: DraftFolder[]};

export function draftFolder({path, git_branch}: WorkspaceFolderDto): DraftFolder {
  // The registry shows a short SHA for a detached checkout.
  const detached = git_branch && /^[a-f0-9]{7}$/i.test(git_branch);
  return {source_root:path, path, branch: detached ? null : git_branch ?? null, head:detached ? git_branch : null};
}

export function draftWorkspace(info: WorkspaceInfoDto | null, root?: string): WorkspaceDraft | null {
  const profile = info?.workspaces.find(w => w.primary_root === (root ?? info.current_root));
  if (!profile?.workspace_id || !info?.revision) return null;
  return {workspace_id:profile.workspace_id, revision:info.revision, folders:profile.folders.map(draftFolder)};
}

// Restoring the registry advances its revision even for identical mounts.
// Preserve the explicit ordered subset, including pending worktree names.
export function restoreWorkspace(info: WorkspaceInfoDto | null, draft: WorkspaceDraft): WorkspaceDraft {
  const profile = info?.workspaces.find(w => w.workspace_id === draft.workspace_id);
  if (!profile || !info?.revision || !draft.folders.every(f=>profile.folders.some(p=>p.path === f.source_root))) return draft;
  return {...draft,revision:info.revision};
}

export function previewSelection(draft: WorkspaceDraft): SessionWorkspaceBindingDto {
  return {...draft, folders:draft.folders.filter(f => !f.mode)};
}

export function gitOptions(routes: PluginUiSdk['routes'], draft: WorkspaceDraft, root: string) {
  const query = new URLSearchParams({
    view:'options', workspace_id:draft.workspace_id, folder_root:root, revision:String(draft.revision),
  });
  return routes.fetch<GitOptionsDto>('/worktrees?' + query);
}

export function checkout(source_root: string, tree: WorktreeDto): DraftFolder {
  return {source_root, path:tree.path, branch:tree.branch, head:tree.head || null};
}

export function pendingTree(source_root: string, mode: DraftFolder['mode'], branch: string, base_ref?: string): DraftFolder {
  const label = folderBasename(source_root).replace(/[^a-z0-9_-]/gi, '_').slice(0,40);
  return {source_root, path:source_root, branch, head:null, mode, base_ref, dir_name:'repo-' + label + '-' + crypto.randomUUID()};
}

export function chooseBranch(folder: DraftFolder, branch: string, options: GitOptionsDto): DraftFolder {
  const checked = options.worktrees.find(w => !w.bare && w.branch === branch);
  return checked ? checkout(folder.source_root, checked) : pendingTree(folder.source_root, 'existing', branch);
}

export async function prepareWorkspace(sdk: PluginUiSdk, info: WorkspaceInfoDto | null, draft: WorkspaceDraft) {
  const profile = info?.workspaces.find(w => w.workspace_id === draft.workspace_id);
  const stale = () => new Error(sdk.ui.translate('workspace.refreshSelection'));
  if (!profile || info?.revision !== draft.revision || !draft.folders.length ||
      draft.folders.some(f => !profile.folders.some(p => p.path === f.source_root)) ||
      new Set(draft.folders.map(f=>f.source_root)).size !== draft.folders.length) throw stale();

  // Check all repositories first. Only a user send may materialize the pending worktrees.
  const writing = draft.folders.some(folder=>folder.mode);
  const prepared = await Promise.all(draft.folders.map(async folder => {
    const plain = !folder.branch && !folder.head && !folder.mode && folder.path === folder.source_root;
    if (plain && !writing) return folder;
    const options = await gitOptions(sdk.routes, draft, folder.source_root);
    if (plain) {
      if (options.worktrees.length) throw stale();
      return folder;
    }
    const branch = folder.branch?.trim();
    if (!folder.mode) {
      const tree = options.worktrees.find(w => !w.bare && w.path === folder.path);
      if (!tree || (folder.branch ? tree.branch !== branch : tree.branch ? tree.branch !== folder.head : !tree.head.startsWith(folder.head ?? ''))) throw stale();
      return checkout(folder.source_root, tree);
    }
    if (!branch || !folder.dir_name) throw new Error(sdk.ui.translate('workspace.branchRequired'));
    // The POST may have succeeded before a connection failure. Only reuse our exact target.
    const existing = options.worktrees.find(w => !w.bare && w.branch === branch && folderBasename(w.path) === folder.dir_name);
    if (existing) return checkout(folder.source_root, existing);
    if (folder.mode === 'existing' && (!options.branches.includes(branch) ||
        options.worktrees.some(w=>w.branch === branch))) throw stale();
    if (folder.mode !== 'existing' && !(folder.mode === 'new' && (folder.base_ref === 'HEAD' ||
        options.branches.some(b=>'refs/heads/' + b === folder.base_ref))) &&
        !options.remotes.some(b=>'refs/remotes/' + b === folder.base_ref)) throw stale();
    if (folder.mode === 'remote' && options.branches.includes(branch) && options.upstreams?.[branch] !== folder.base_ref) throw stale();
    if (folder.mode === 'new' && options.branches.includes(branch)) throw new Error(sdk.ui.translate('workspace.branchConflict'));
    return folder;
  }));
  const folders: SessionWorkspaceFolderDto[] = [];
  for (const folder of prepared) {
    if (!folder.mode) {
      folders.push(folder);
      continue;
    }
    const request: CreateWorktreeRequest = {
      folder_root:folder.source_root, workspace_id:draft.workspace_id, revision:draft.revision,
      branch:folder.branch!.trim(), mode:folder.mode, base_ref:folder.base_ref, dir_name:folder.dir_name!,
    };
    const tree = await sdk.routes.fetch<WorktreeDto>('/worktrees', {method:'POST',body:JSON.stringify(request)});
    if (!tree.path || tree.bare || tree.branch !== request.branch) throw stale();
    folders.push(checkout(folder.source_root,tree));
  }
  if (new Set(folders.map(f=>f.path)).size !== folders.length) throw new Error(sdk.ui.translate('workspace.duplicateTarget'));
  return {workspace_id:draft.workspace_id,revision:draft.revision,folders};
}
