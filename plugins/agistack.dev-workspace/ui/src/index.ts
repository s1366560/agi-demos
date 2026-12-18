import { WorkspacePortsProvider, MountedWorkspaceProvider, workspaceScope, createFileClient, useWorkspaceRuntime, useAgentWorkspace, useWorkspaceRescan } from './runtime';
import { WorkspaceTreeSidebar } from './workspace/WorkspaceTreeSidebar';
import { en, zhCN } from './locale';
import type { ClientUiContributions } from '@agistack/plugin-ui-sdk';
import { TerminalWorkspacesPanel } from './terminal';

import './styles.css';
export { WorkspaceSwitcher } from './WorkspaceSwitcher';
export { WorkspaceFoldersTray, WorkspaceStagedFolders, useFolderSelection } from './folders';
export { MillerDirectoryModal } from './workspace/MillerDirectoryModal';
export { FilesExplorerTab, FilesTabSlot } from './rightbar/FilesExplorerTab';
export { TerminalWorkspacesPanel, TerminalDockTab, TerminalTabSlot } from './terminal';
export { WorkspaceProvider } from './runtime';

export {
    WorkspacePortsProvider, MountedWorkspaceProvider, workspaceScope,
    createFileClient, useWorkspaceRuntime, useAgentWorkspace,
    useWorkspaceRescan, WorkspaceTreeSidebar,
  };

export const agistackUi = {
  sdkVersion: 1,
  ports: { version: 1, bindings: {
    WorkspacePortsProvider, MountedWorkspaceProvider, workspaceScope,
    createFileClient, useWorkspaceRuntime, useAgentWorkspace,
    useWorkspaceRescan, WorkspaceTreeSidebar,
  } },
  translations: { en, 'zh-CN': zhCN },
  views: { 'terminal': TerminalWorkspacesPanel },
} satisfies ClientUiContributions;
