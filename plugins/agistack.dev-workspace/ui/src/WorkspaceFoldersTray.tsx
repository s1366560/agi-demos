import { Folder, FolderOpen } from 'lucide-react';
import type { PluginUiSdk } from '@agistack/plugin-ui-sdk';
import type { WorkspaceFolderDto } from '@agistack/dev-workspace-contracts/generated/WorkspaceFolderDto';

export interface WorkspaceFoldersTrayProps {
  translate: PluginUiSdk['ui']['translate'];
  workspaceLabel: string;
  folders: WorkspaceFolderDto[];
  onOpenFolder: (folder: WorkspaceFolderDto) => void;
}

export function WorkspaceFoldersTray({
  translate: t, workspaceLabel, folders, onOpenFolder,
}: WorkspaceFoldersTrayProps) {
  return (
    <div className="ws-folders-tray" data-testid={`ws-folders-tray-${workspaceLabel}`}>
      {folders.map(folder => (
        <button key={folder.path} type="button" className="ws-folder-row"
          data-testid={`ws-folder-row-${folder.name}`} title={folder.path} onClick={() => onOpenFolder(folder)}>
          {folder.is_primary ? <FolderOpen size={12} /> : <Folder size={12} />}
          <span className="ws-folder-name">{folder.name}</span>
          {folder.git_branch && <span title={folder.git_branch} className="ws-branch-badge">{folder.git_branch}</span>}
          {folder.is_primary && <span className="ws-primary-pill">{t('workspace.primaryBadge')}</span>}
        </button>
      ))}
    </div>
  );
}
