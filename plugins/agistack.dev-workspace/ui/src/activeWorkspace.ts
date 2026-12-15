import { getActiveWorkspaceFolders } from './workspaceUtils';
import { createWorkspaceStore } from './workspaceStore';

// File, terminal, and workspace settings views share one mounted selection.
export const useWorkspaceStore = createWorkspaceStore();

function readScope() {
  const workspace = useWorkspaceStore.getState().workspaceInfo;
  return Object.freeze({ revision: workspace?.revision, folderCount: getActiveWorkspaceFolders(workspace).length });
}

let current = readScope();
useWorkspaceStore.subscribe((state, previous) => {
  if (state.workspaceInfo !== previous.workspaceInfo) current = readScope();
});

/** The shell needs an invalidation token and a count, never the mounted paths. */
export const workspaceScope = {
  getSnapshot: () => current,
  subscribe: (listener: () => void) => useWorkspaceStore.subscribe(listener),
};
