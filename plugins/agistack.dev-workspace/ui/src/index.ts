import type { ClientUiContributions } from '@agistack/plugin-ui-sdk';
import { TerminalWorkspacesPanel } from './terminal';

import './styles.css';
export { WorkspaceSwitcher } from './WorkspaceSwitcher';
export { WorkspaceFoldersTray, WorkspaceStagedFolders, useFolderSelection } from './folders';
export { WorkspaceTreeSidebar } from './workspace/WorkspaceTreeSidebar';
export { MillerDirectoryModal } from './workspace/MillerDirectoryModal';
export { FilesExplorerTab, FilesTabSlot } from './rightbar/FilesExplorerTab';
export { TerminalWorkspacesPanel, TerminalDockTab, TerminalTabSlot } from './terminal';
export { WorkspaceProvider, WorkspacePortsProvider } from './runtime';
export {
  workspaceScope, useAgentWorkspace, useWorkspaceRuntime, useWorkspaceRescan, MountedWorkspaceProvider, createFileClient,
} from './runtime';

export const agistackUi = {
  sdkVersion: 1,
  views: { 'terminal': TerminalWorkspacesPanel },
} satisfies ClientUiContributions;
