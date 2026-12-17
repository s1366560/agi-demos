import type { ClientUiContributions } from '@agistack/plugin-ui-sdk';
import { TerminalWorkspacesPanel } from './terminal';
import { WorkspaceFoldersSettingsCard } from './WorkspaceFoldersSettingsCard';

import './styles.css';
export { WorkspaceFoldersSettingsCard, WorkspaceFoldersSettingsCard as default } from './WorkspaceFoldersSettingsCard';
export { WorkspaceSwitcher } from './WorkspaceSwitcher';
export { WorkspaceFoldersTray, WorkspaceStagedFolders, useFolderSelection } from './folders';
export { WorkspaceTreeSidebar } from './workspace/WorkspaceTreeSidebar';
export { MillerDirectoryModal } from './workspace/MillerDirectoryModal';
export { FilesExplorerTab } from './files';
export { TerminalWorkspacesPanel, TerminalDockTab } from './terminal';
export { WorkspaceProvider, WorkspacePortsProvider } from './runtime';
export {
  workspaceScope, useAgentWorkspace, useWorkspaceRuntime, useWorkspaceRescan, MountedWorkspaceProvider, createFileClient,
} from './runtime';

export const agistackUi = {
  sdkVersion: 1,
  views: { 'terminal': TerminalWorkspacesPanel },
  settings: { 'workspace-folders': WorkspaceFoldersSettingsCard },
} satisfies ClientUiContributions;
