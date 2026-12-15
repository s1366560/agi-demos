import { SlotHost } from '@/slots/SlotRegistry';
import type { PluginUiSdk } from '@/host/PluginUiSdk';
import type { SwitchWorkspaceResponse } from '@/generated/SwitchWorkspaceResponse';
import type { WorkspaceInfoDto } from '@/generated/WorkspaceInfoDto';
import { DirectoryDialog } from './DirectoryDialog';

export interface MillerDirectoryModalProps {
  sdk?: PluginUiSdk;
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
