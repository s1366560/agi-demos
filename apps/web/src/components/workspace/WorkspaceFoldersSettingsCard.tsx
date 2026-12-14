import React, { useEffect, useMemo, useState } from 'react';
import { Folder, FolderOpen, FolderPlus, Layers, Star, X } from 'lucide-react';
import { useShallow } from 'zustand/react/shallow';

import { MillerDirectoryModal } from '@/components/workspace/MillerDirectoryModal';
import {
  folderBasename,
  getActiveWorkspaceFolders,
  normalizeWorkspaceInfo,
  workspaceInfoFromSwitch,
} from '@/components/workspace/workspaceUtils';
import { useI18n } from '@/i18n/localeRuntime';
import type { PluginUiSdk } from '@/host/PluginUiSdk';
import { resolveWorkspaceClient } from '@/plugins/dev-workspace/workspaceClient';
import { useWorkspaceStore } from '@/plugins/dev-workspace/workspaceStore';

import type { WorkspaceInfoDto } from '@/generated/WorkspaceInfoDto';

export interface WorkspaceFoldersSettingsCardProps {
  sdk?: PluginUiSdk;
  onNotify: (message: string) => void;
}

export function WorkspaceFoldersSettingsCard({
  sdk,
  onNotify,
}: WorkspaceFoldersSettingsCardProps): React.JSX.Element {
  const workspaceClient = useMemo(() => resolveWorkspaceClient(sdk), [sdk]);
  const { t } = useI18n();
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

  const normalized = workspaceInfo ? normalizeWorkspaceInfo(workspaceInfo) : null;
  const folders = getActiveWorkspaceFolders(normalized);
  const workspaces = normalized?.workspaces ?? [];
  const mountedPaths = folders.map((f) => f.path);

  const handleAddFolder = async (): Promise<void> => {
    if (window.agistackDesktop?.pickWorkspaceFolders) {
      const picked = await window.agistackDesktop.pickWorkspaceFolders();
      if (picked.length === 0) return;
      setBusy(true);
      try {
        let latest: WorkspaceInfoDto | null = null;
        for (const folderPath of picked) {
          latest = await workspaceClient.addWorkspaceFolder({
            path: folderPath,
            workspace_root: normalized?.current_root,
            make_primary: false,
          });
        }
        if (latest) {
          setWorkspaceInfo(latest);
          onNotify(
            `Added ${picked.map(folderBasename).join(', ')} to workspace`,
          );
        }
      } catch (err) {
        onNotify(String(err));
      } finally {
        setBusy(false);
      }
      return;
    }
    setAddModalOpen(true);
  };

  const handleSetPrimary = async (folderPath: string): Promise<void> => {
    if (!normalized) return;
    const reordered = [folderPath, ...mountedPaths.filter((p) => p !== folderPath)];
    setBusy(true);
    try {
      const updated = await workspaceClient.updateWorkspaceFolders({
        workspace_root: normalized.current_root,
        folders: reordered,
      });
      setWorkspaceInfo(updated);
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
      const updated = await workspaceClient.removeWorkspaceFolder(folderPath, normalized.current_root);
      setWorkspaceInfo(updated);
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
      setWorkspaceInfo(workspaceInfoFromSwitch(res));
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

      <MillerDirectoryModal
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
      />
    </section>
  );
}
