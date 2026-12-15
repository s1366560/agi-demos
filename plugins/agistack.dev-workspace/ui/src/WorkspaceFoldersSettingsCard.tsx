import React, { useEffect, useState } from 'react';
import { Folder, FolderOpen, FolderPlus, Layers, Star, X } from 'lucide-react';
import { useShallow } from 'zustand/react/shallow';

import { usePluginScope, type PluginUiSdk } from '@agistack/plugin-ui-sdk';
import type { WorkspaceInfoDto } from '@agistack/dev-workspace-contracts/generated/WorkspaceInfoDto';
import { folderBasename, getActiveWorkspaceFolders } from './workspaceUtils';
import { useWorkspaceSelection } from './WorkspaceProvider';
import { commitWorkspaceSelection } from './selection';
import './settings.css';

interface WorkspaceFoldersSettingsCardProps {
  sdk: PluginUiSdk;
  pickWorkspaceFolders?: () => Promise<string[]>;
  DirectoryPicker?: React.ComponentType<{
    sdk: PluginUiSdk;
    open: boolean;
    mode: 'add-folder';
    initialPath?: string;
    targetWorkspaceRoot?: string;
    mountedFolders: string[];
    recentWorkspaces: string[];
    onClose: () => void;
    onWorkspaceUpdated: (info: WorkspaceInfoDto) => void;
    onNotify: (message: string) => void;
  }>;
}

export function WorkspaceFoldersSettingsCard({
  sdk, pickWorkspaceFolders, DirectoryPicker,
}: WorkspaceFoldersSettingsCardProps): React.JSX.Element {
  const { client: workspaceClient, store: useWorkspaceStore } = useWorkspaceSelection(sdk);
  usePluginScope(sdk);
  const { translate: t, notify: onNotify } = sdk.ui;
  const [draft, setDraft] = useState('');
  const [busy, setBusy] = useState(false);
  const [addModalOpen, setAddModalOpen] = useState(false);

  const { workspaceInfo, setWorkspaceInfo } = useWorkspaceStore(
    useShallow((s) => ({
      workspaceInfo: s.workspaceInfo,
      setWorkspaceInfo: s.setWorkspaceInfo,
    })),
  );

  useEffect(() => {
    if (!workspaceInfo) {
      void workspaceClient
        .getWorkspaceInfo()
        .then(setWorkspaceInfo)
        .catch(() => {});
    }
  }, [workspaceInfo, setWorkspaceInfo, workspaceClient]);

  const normalized = workspaceInfo;
  const folders = getActiveWorkspaceFolders(normalized);
  const workspaces = normalized?.workspaces ?? [];
  const mountedPaths = folders.map((f) => f.path);

  const handleAddFolder = async (paths?: string[]): Promise<void> => {
    if (!paths && !pickWorkspaceFolders) {
      setAddModalOpen(true);
      return;
    }
    setBusy(true);
    try {
      const picked = paths ?? await pickWorkspaceFolders?.();
      if (!picked?.length) return;
      const result = await commitWorkspaceSelection(workspaceClient, picked, {
        mode: 'add-folder', root: normalized?.current_root, mounted: new Set(mountedPaths),
      });
      if (result) {
        setAddModalOpen(false);
        setDraft('');
        onNotify(`Added ${picked.map(folderBasename).join(', ')} to workspace`);
      }
    } catch (err) {
      onNotify(String(err));
    } finally {
      setBusy(false);
    }
  };

  const handleSetPrimary = async (folderPath: string): Promise<void> => {
    if (!normalized) return;
    const reordered = [folderPath, ...mountedPaths.filter((p) => p !== folderPath)];
    setBusy(true);
    try {
      await workspaceClient.updateWorkspaceFolders({
        workspace_root: normalized.current_root,
        folders: reordered,
      });
      onNotify(`Primary folder set to ${folderBasename(folderPath)}`);
    } catch (err) {
      onNotify(String(err));
    } finally {
      setBusy(false);
    }
  };

  const handleRemoveFolder = async (folderPath: string): Promise<void> => {
    if (!normalized || folders.length <= 1) return;
    setBusy(true);
    try {
      await workspaceClient.removeWorkspaceFolder(folderPath, normalized.current_root);
      onNotify(`Removed ${folderBasename(folderPath)} from workspace`);
    } catch (err) {
      onNotify(String(err));
    } finally {
      setBusy(false);
    }
  };

  const handleSwitchWorkspace = async (primaryRoot: string): Promise<void> => {
    if (!primaryRoot || primaryRoot === normalized?.current_root) return;
    setBusy(true);
    try {
      const res = await workspaceClient.switchWorkspace({ path: primaryRoot });
      onNotify(`Switched workspace to ${folderBasename(res.current_root)}`);
    } catch (err) {
      onNotify(String(err));
    } finally {
      setBusy(false);
    }
  };

  return (
    <section className="settings-group ws-settings-section" data-testid="workspace-folders-settings">
      <div className="ws-settings-group-head">
        <h3 className="settings-group-title">{t('workspace.manageFolders')}</h3>
        <button
          type="button"
          className="btn ghost sm"
          disabled={busy}
          onClick={() => void handleAddFolder()}
          data-testid="settings-add-folder-btn"
        >
          <FolderPlus size={13} />
          {t('workspace.addFolder')}
        </button>
      </div>

      <div className="settings-card">
        <p className="ws-settings-desc">{t('workspace.manageFoldersDesc')}</p>

        <div className="ws-settings-folder-list">
          {folders.map((folder) => (
            <div key={folder.path} className="ws-settings-folder-row">
              <div className="ws-settings-folder-main">
                <div className="ws-settings-folder-title">
                  {folder.is_primary ? <FolderOpen size={14} /> : <Folder size={14} />}
                  <span className="ws-settings-folder-name">{folder.name}</span>
                  {folder.is_primary && (
                    <span className="ws-primary-pill">{t('workspace.primaryBadge')}</span>
                  )}
                  {folder.git_branch && (
                    <span className="ws-branch-badge">{folder.git_branch}</span>
                  )}
                </div>
                <span className="mono ws-settings-folder-path" title={folder.path}>
                  {folder.path}
                </span>
              </div>

              <div className="ws-settings-folder-actions">
                {!folder.is_primary && (
                  <button
                    type="button"
                    className="btn ghost sm"
                    disabled={busy}
                    title={t('workspace.setPrimary')}
                    onClick={() => void handleSetPrimary(folder.path)}
                  >
                    <Star size={12} />
                    {t('workspace.setPrimary')}
                  </button>
                )}
                <button
                  type="button"
                  className="btn ghost icon-only sm"
                  disabled={busy || folders.length <= 1}
                  title={
                    folders.length <= 1
                      ? t('workspace.cannotRemoveLast')
                      : t('workspace.removeFolder')
                  }
                  aria-label={`${t('workspace.removeFolder')} ${folder.name}`}
                  onClick={() => void handleRemoveFolder(folder.path)}
                >
                  <X size={13} />
                </button>
              </div>
            </div>
          ))}
        </div>

        {workspaces.length > 1 && (
          <div className="ws-settings-saved-block">
            <span className="ws-settings-sublabel">{t('workspace.savedWorkspaces')}</span>
            <div className="ws-settings-saved-list">
              {workspaces.map((ws) => {
                const isCurrent = ws.primary_root === normalized?.current_root;
                return (
                  <button
                    key={ws.primary_root}
                    type="button"
                    className={`ws-saved-chip ${isCurrent ? 'active' : ''}`}
                    disabled={busy || isCurrent}
                    title={ws.folders.map((f) => f.path).join('\n')}
                    onClick={() => void handleSwitchWorkspace(ws.primary_root)}
                  >
                    <Folder size={12} />
                    <span>{ws.name}</span>
                    {ws.folders.length > 1 && (
                      <span className="ws-folder-count-pill">
                        <Layers size={10} />
                        {ws.folders.length}
                      </span>
                    )}
                  </button>
                );
              })}
            </div>
          </div>
        )}
      </div>

      {addModalOpen && !DirectoryPicker && (
        <form onSubmit={event => {
          event.preventDefault();
          void handleAddFolder([draft]);
        }}>
          <input className="text-input" aria-label={t('workspace.addFolder')}
            value={draft} onChange={event => setDraft(event.target.value)} />
          <button type="submit" className="btn" disabled={busy || !draft.trim()}>
            {t('workspace.addFolder')}
          </button>
          <button type="button" className="btn" onClick={() => setAddModalOpen(false)}>
            {t('common.cancel')}
          </button>
        </form>
      )}
      {DirectoryPicker && addModalOpen && <DirectoryPicker
        sdk={sdk}
        open={addModalOpen}
        mode="add-folder"
        initialPath={normalized?.current_root}
        targetWorkspaceRoot={normalized?.current_root}
        mountedFolders={mountedPaths}
        recentWorkspaces={normalized?.recent_workspaces ?? []}
        onClose={() => setAddModalOpen(false)}
        onWorkspaceUpdated={(info) => {
          setWorkspaceInfo(info);
          onNotify(t('workspace.foldersCount', { count: info.folders.length }));
        }}
        onNotify={onNotify}
      />}
    </section>
  );
}
