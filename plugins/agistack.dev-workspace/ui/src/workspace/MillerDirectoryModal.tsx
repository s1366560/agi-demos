import { SlotHost } from '@agistack/plugin-ui-sdk';
import type { SwitchWorkspaceResponse } from '@agistack/dev-workspace-contracts/generated/SwitchWorkspaceResponse';
import type { WorkspaceInfoDto } from '@agistack/dev-workspace-contracts/generated/WorkspaceInfoDto';
import { DirectoryDialog } from './DirectoryDialog';

export interface MillerDirectoryModalProps {
  open: boolean;
  mode?: 'workspace' | 'add-folder';
  initialPath?: string;
  targetWorkspaceRoot?: string;
  mountedFolders?: string[];
  recentWorkspaces: string[];
  onClose: () => void;
  onSwitched?: (res: SwitchWorkspaceResponse) => void;
  onWorkspaceUpdated?: (info: WorkspaceInfoDto) => void;
  onNotify: (msg: string) => void;
}

export function MillerDirectoryModal(props: MillerDirectoryModalProps): React.JSX.Element | null {
  if (!props.open) return null;
  return (
    <SlotHost name="workspace.directoryFlow" props={{ mode: props.mode, onClose: props.onClose }}>
      <DirectoryDialog {...props} />
    </SlotHost>
  );
}
