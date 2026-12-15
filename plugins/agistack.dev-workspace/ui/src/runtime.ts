export { WorkspaceProvider, MountedWorkspaceProvider, useWorkspaceRuntime, useWorkspaceRescan } from './WorkspaceProvider';
export { createWorkspaceClient } from './workspaceClient';
export { createWorkspaceStore } from './workspaceStore';
export { commitWorkspaceSelection } from './selection';
export {
  folderBasename, defaultSessionWorkspaceRoot, normalizeWorkspaceInfo,
  getActiveWorkspaceFolders, getWorkspaceProfileFolders, workspaceInfoFromSwitch,
} from './workspaceUtils';
export { useAgentWorkspace } from './agentWorkspace';
export { workspaceScope } from './activeWorkspace';
export { createFileClient } from './fileClient';
export { WorkspacePortsProvider, type WorkspacePorts } from './ports';
