import type { RightbarOpen } from '@agistack/plugin-ui-sdk';
import { getActiveWorkspaceFolders } from './workspaceUtils';
import { createWorkspaceStore } from './workspaceStore';

// File, terminal, and workspace sidebar views share one mounted selection.
export const useWorkspaceStore = createWorkspaceStore();

function readScope() {
  const workspace = useWorkspaceStore.getState().workspaceInfo;
  return Object.freeze({ revision: workspace?.revision, folderCount: getActiveWorkspaceFolders(workspace).length });
}

let current = readScope();
useWorkspaceStore.subscribe((state, previous) => {
  if (state.workspaceInfo !== previous.workspaceInfo) current = readScope();
});

// Resolve a link against the same selection as the tree. Paths outside a
// mounted root stay absolute for the server to check. Never collapse '..'.
function fileResource(path: string, line?: number, folderRoot?: string, sessionRoots?: readonly string[]): RightbarOpen {
  const clean = folderRoot ? path : path.trim().replace(/^@/, '');
  const absolute = /^(?:[A-Za-z]:)?[\\/]/.test(clean);
  const folders = sessionRoots?.map(path=>({path})) ?? getActiveWorkspaceFolders(useWorkspaceStore.getState().workspaceInfo);
  const prefix = (root: string) => root.replace(/[\\/]+$/, '');
  const contains = (root: string) => clean.startsWith(prefix(root) + '/') || clean.startsWith(prefix(root) + '\\');
  const root = folderRoot ?? (absolute
    ? folders.filter(f => contains(f.path)).sort((a, b) => b.path.length - a.path.length)[0]?.path
    : folders[0]?.path);
  const relative = (root && contains(root) ? clean.slice(prefix(root).length + 1) : clean)
    .replace(/^(?:\.[\\/])+/, '');
  return {
    entryId: 'agistack.dev-workspace:files',
    contentId: JSON.stringify([root ?? '', relative]),
    title: relative.split(/[\\/]/).pop() || clean,
    params: { path: relative, line, folderRoot: root },
  };
}

/** Scope snapshots never expose the list of mounted paths. */
export const workspaceScope = {
  fileResource,
  getSnapshot: () => current,
  subscribe: (listener: () => void) => useWorkspaceStore.subscribe(listener),
};
