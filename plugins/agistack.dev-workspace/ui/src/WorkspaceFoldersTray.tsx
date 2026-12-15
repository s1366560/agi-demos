import React from 'react';
import { ChevronRight, Folder, FolderOpen, Plus, Star, X } from 'lucide-react';

import type { PluginUiSdk } from '@agistack/plugin-ui-sdk';

import type { WorkspaceFolderDto } from '@agistack/dev-workspace-contracts/generated/WorkspaceFolderDto';

export interface WorkspaceFoldersTrayProps {
  translate: PluginUiSdk['ui']['translate'];
  workspaceLabel: string;
  folders: WorkspaceFolderDto[];
  collapsed: boolean;
  onToggleCollapsed: () => void;
  onAddFolder: () => void;
  onOpenFolder: (folder: WorkspaceFolderDto) => void;
  onSetPrimary: (folderPath: string) => void;
  onRemoveFolder: (folderPath: string) => void;
}

export function WorkspaceFoldersTray({
  translate: t,
  workspaceLabel,
  folders,
  collapsed,
  onToggleCollapsed,
  onAddFolder,
  onOpenFolder,
  onSetPrimary,
  onRemoveFolder,
}: WorkspaceFoldersTrayProps): React.JSX.Element {
  return (
    <div className="ws-folders-tray" data-testid={`ws-folders-tray-${workspaceLabel}`}>
      <div className="ws-folders-tray-head">
        <button type="button" className="ws-folders-tray-toggle" onClick={onToggleCollapsed}>
          <ChevronRight size={10} className={`tree-chevron ${!collapsed ? 'open' : ''}`} />
          <span>{t('workspace.foldersCount', { count: folders.length })}</span>
        </button>
        <button
          type="button"
          className="ws-folders-tray-add"
          aria-label={t('workspace.addFolderTo', { name: workspaceLabel })}
          title={t('workspace.addFolder')}
          onClick={onAddFolder}
        >
          <Plus size={11} />
        </button>
      </div>

      {!collapsed && (
        <div className="ws-folders-list">
          {folders.map((folder) => (
            <div
              key={folder.path}
              className="ws-folder-row"
              data-testid={`ws-folder-row-${folder.name}`}
            >
              <button
                type="button"
                className="ws-folder-main"
                title={folder.path}
                onClick={() => onOpenFolder(folder)}
              >
                {folder.is_primary ? <FolderOpen size={11} /> : <Folder size={11} />}
                <span className="ws-folder-name">{folder.name}</span>
                {folder.is_primary && (
                  <span className="ws-primary-pill">{t('workspace.primaryBadge')}</span>
                )}
                {!folder.is_primary && folder.git_branch && (
                  <span className="ws-branch-badge">{folder.git_branch}</span>
                )}
              </button>
              <div className="ws-folder-actions">
                {!folder.is_primary && (
                  <button
                    type="button"
                    className="btn ghost icon-only"
                    title={t('workspace.setPrimary')}
                    aria-label={`${t('workspace.setPrimary')}: ${folder.name}`}
                    onClick={() => onSetPrimary(folder.path)}
                  >
                    <Star size={10} />
                  </button>
                )}
                <button
                  type="button"
                  className="btn ghost icon-only"
                  title={t('workspace.removeFolder')}
                  aria-label={`${t('workspace.removeFolder')}: ${folder.name}`}
                  onClick={() => onRemoveFolder(folder.path)}
                >
                  <X size={10} />
                </button>
              </div>
            </div>
          ))}
        </div>
      )}
    </div>
  );
}
