import type { WorkspaceInfoDto } from '@agistack/dev-workspace-contracts/generated/WorkspaceInfoDto';
import type { workspaceScope } from '@agistack/dev-workspace-ui/runtime';
import type { WorkspaceDraft } from '@agistack/agent-runtime-ui/ports';
export type { WorkspaceDraft };

// A projection for two synchronous Agent hooks. All Git operations, including
// worktree creation, must still pass through the leased workspace document.
export function draftWorkspace(info:WorkspaceInfoDto|null, root?:string):WorkspaceDraft|null {
  const profile = info?.workspaces.find(w => w.primary_root === (root ?? info.current_root));
  if (!profile?.workspace_id || !info?.revision) return null;
  return { workspace_id:profile.workspace_id, revision:info.revision,
    folders: profile.folders.map(({path,git_branch}) => {
      const detached = git_branch && /^[a-f0-9]{7}$/i.test(git_branch);
      return {source_root:path,path,branch:detached ? null : git_branch ?? null,head:detached ? git_branch : null};
    }) };
}

export function restoreWorkspace(info:WorkspaceInfoDto|null, draft:WorkspaceDraft):WorkspaceDraft {
  const profile = info?.workspaces.find(w => w.workspace_id === draft.workspace_id);
  if (!profile || !info?.revision || !draft.folders.every(f=>profile.folders.some(p=>p.path === f.source_root))) return draft;
  return {...draft,revision:info.revision};
}

export function workspaceSnapshot() {
  let info:WorkspaceInfoDto|null = null;
  const listeners = new Set<()=>void>();
  let scope:ReturnType<typeof workspaceScope.getSnapshot> = {revision:undefined,folderCount:0};
  const subscribe = (listen:()=>void) => { listeners.add(listen); return () => { listeners.delete(listen); }; };
  const source:typeof workspaceScope = {
    subscribe, getSnapshot:() => scope,
    fileResource(path,line,folderRoot,sessionRoots) {
      const clean = folderRoot ? path : path.trim().replace(/^@/,'');
      const absolute = /^(?:[A-Za-z]:)?[\\/]/.test(clean);
      const folders = sessionRoots ?? info?.folders.map(folder=>folder.path) ?? [];
      const prefix = (root:string) => root.replace(/[\\/]+$/,'');
      const contains = (root:string) => clean.startsWith(prefix(root)+'/') || clean.startsWith(prefix(root)+'\\');
      const root = folderRoot ?? (absolute
        ? folders.filter(contains).sort((a,b)=>b.length-a.length)[0] : folders[0]);
      const relative = (root && contains(root) ? clean.slice(prefix(root).length + 1) : clean).replace(/^(?:\.[\\/])+/,'');
      return {entryId:'agistack.dev-workspace:files',contentId:JSON.stringify([root ?? '',relative]),
        title:relative.split(/[\\/]/).pop() || clean,params:{path:relative,line,folderRoot:root}};
    },
  };
  return { source, subscribe, read:()=>info, set(value:WorkspaceInfoDto|null) {
    if (value && info?.revision != null && (value.revision == null || value.revision < info.revision)) return;
    if (JSON.stringify(value) === JSON.stringify(info)) return;
    info = value;
    scope = Object.freeze({revision:info?.revision,folderCount:info?.folders.length ?? 0});
    listeners.forEach(listener=>listener());
  }};
}
