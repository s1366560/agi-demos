import React, { Suspense, useEffect, useMemo, useState } from 'react';
import {
  Archive,
  ArchiveRestore,
  ChevronRight,
  Folder,
  FolderOpen,
  FolderPlus,
  Layers,
  Pencil,
  Pin,
  PinOff,
  Plus,
  Search,
  SquarePen,
  Trash2,
} from 'lucide-react';
import { useShallow } from 'zustand/react/shallow';

import { workspaceClient } from '@/plugins/dev-workspace/workspaceClient';
import { WorkspaceFoldersTray } from '@/components/workspace/WorkspaceFoldersTray';
import {
  defaultSessionWorkspaceRoot,
  folderBasename,
  getWorkspaceProfileFolders,
  normalizeWorkspaceInfo,
  workspaceInfoFromSwitch,
} from '@/components/workspace/workspaceUtils';
import type { HostViewContext, PluginUiSdk } from '@/host/PluginUiSdk';
import { useRightbarStore } from '@/host/rightbar/dockStore';
import { useI18n } from '@/i18n/localeRuntime';
import { useAgentRuntime } from '@/plugins/agent-runtime/AgentRuntimeContext';
import { useSessionStore } from '@/plugins/agent-runtime/sessionStore';
import { resolvePluginRoutes } from '@/plugins/pluginRoutesFallback';
import { PLUGIN_IDS } from '@/services/httpBase';

import type { SessionSearchHitDto } from '@/generated/SessionSearchHitDto';
import type { SessionSummaryDto } from '@/generated/SessionSummaryDto';
import type { SwitchWorkspaceResponse } from '@/generated/SwitchWorkspaceResponse';
import type { WorkspaceFolderDto } from '@/generated/WorkspaceFolderDto';
import type { WorkspaceInfoDto } from '@/generated/WorkspaceInfoDto';

const LazyMillerDirectoryModal = React.lazy(() =>
  import('@/components/workspace/MillerDirectoryModal').then((mod) => ({
    default: mod.MillerDirectoryModal,
  })),
);

export interface WorkspaceTreeSidebarProps {
  sdk?: PluginUiSdk;
  host: HostViewContext;
}

const DEFAULT_WATERMARK = 5;

interface ModalState {
  open: boolean;
  mode: 'workspace' | 'add-folder';
  targetRoot?: string;
  mountedFolders?: string[];
}

export function WorkspaceTreeSidebar({
  sdk,
  host,
}: WorkspaceTreeSidebarProps): React.JSX.Element {
  const { t, formatRelativeTime } = useI18n();
  const routes = useMemo(() => resolvePluginRoutes(PLUGIN_IDS.AGENT_RUNTIME, sdk), [sdk]);
  const agentRuntime = useAgentRuntime();
  const [searchQuery, setSearchQuery] = useState('');
  const [searchHits, setSearchHits] = useState<SessionSearchHitDto[]>([]);
  const [groupMode, setGroupMode] = useState<'workspace' | 'flat'>('workspace');
  const [showArchived, setShowArchived] = useState(false);
  const [collapsedGroups, setCollapsedGroups] = useState<Record<string, boolean>>({});
  const [collapsedFolderTrays, setCollapsedFolderTrays] = useState<Record<string, boolean>>({});
  const [expandedWatermarks, setExpandedWatermarks] = useState<Record<string, boolean>>({});
  const [editingId, setEditingId] = useState<string | null>(null);
  const [draftTitle, setDraftTitle] = useState('');
  const [modalState, setModalState] = useState<ModalState>({ open: false, mode: 'workspace' });

  const { sessions, sessionSummaries, activeSessionId, workspaceInfo, setWorkspaceInfo } =
    useSessionStore(
      useShallow((s) => ({
        sessions: s.sessions,
        sessionSummaries: s.sessionSummaries,
        activeSessionId: s.activeSessionId,
        workspaceInfo: s.workspaceInfo,
        setWorkspaceInfo: s.setWorkspaceInfo,
      })),
    );

  const normalizedWs = useMemo(
    () => (workspaceInfo ? normalizeWorkspaceInfo(workspaceInfo) : null),
    [workspaceInfo],
  );

  useEffect(() => {
    if (!workspaceInfo) {
      void workspaceClient.getWorkspaceInfo()
        .then(setWorkspaceInfo)
        .catch(() => {});
    }
  }, [workspaceInfo, setWorkspaceInfo]);

  useEffect(() => {
    const q = searchQuery.trim();
    if (!q) {
      setSearchHits([]);
      return;
    }
    const timer = setTimeout(() => {
      const params = new URLSearchParams({ q, limit: '16' });
      void routes
        .fetch<SessionSearchHitDto[]>(`/sessions/search?${params.toString()}`)
        .then(setSearchHits)
        .catch(() => setSearchHits([]));
    }, 180);
    return () => clearTimeout(timer);
  }, [routes, searchQuery]);

  const hitBySession = useMemo(() => {
    const map = new Map<string, SessionSearchHitDto>();
    for (const hit of searchHits) {
      if (!map.has(hit.session_id)) map.set(hit.session_id, hit);
    }
    return map;
  }, [searchHits]);

  const defaultWorkspaceRoot = defaultSessionWorkspaceRoot(normalizedWs);
  const normalizedSessions = useMemo<SessionSummaryDto[]>(() => {
    const q = searchQuery.trim().toLowerCase();
    const list: SessionSummaryDto[] = sessions.map((id) => {
      const existing = sessionSummaries[id];
      return (
        existing ?? {
          session_id: id,
          title: null,
          parent_session_id: null,
          agent_preset: null,
          workspace_root: defaultWorkspaceRoot,
          pinned: false,
          archived: false,
          created_at_ms: 0,
          updated_at_ms: 0,
        }
      );
    });

    return list
      .filter((s) => Boolean(s.archived) === showArchived)
      .filter((s) => {
        if (!q) return true;
        return (
          s.session_id.toLowerCase().includes(q) ||
          (s.title ?? '').toLowerCase().includes(q) ||
          (s.workspace_root ?? '').toLowerCase().includes(q) ||
          hitBySession.has(s.session_id)
        );
      })
      .sort((a, b) => {
        if (a.pinned !== b.pinned) return a.pinned ? -1 : 1;
        return (b.updated_at_ms || 0) - (a.updated_at_ms || 0);
      });
  }, [
    sessions,
    sessionSummaries,
    defaultWorkspaceRoot,
    showArchived,
    searchQuery,
    hitBySession,
  ]);

  const workspaceGroups = useMemo(() => {
    const currentRoot = normalizedWs?.current_root ?? '';
    const recent = normalizedWs?.recent_workspaces ?? [];
    const orderedKeys: string[] = [];
    const pushKey = (k: string): void => {
      if (k && !orderedKeys.includes(k)) orderedKeys.push(k);
    };
    if (currentRoot) pushKey(currentRoot);
    for (const r of recent) pushKey(r);

    const byKey = new Map<string, SessionSummaryDto[]>();
    for (const k of orderedKeys) byKey.set(k, []);

    for (const item of normalizedSessions) {
      const key = item.workspace_root || currentRoot || '__ungrouped__';
      const arr = byKey.get(key) ?? [];
      arr.push(item);
      byKey.set(key, arr);
      if (!orderedKeys.includes(key)) orderedKeys.push(key);
    }

    return orderedKeys
      .map((key) => {
        const folders: WorkspaceFolderDto[] =
          key === '__ungrouped__' ? [] : getWorkspaceProfileFolders(normalizedWs, key);
        return {
          key,
          label: key === '__ungrouped__' ? t('workspace.ungrouped') : folderBasename(key),
          isCurrent: Boolean(currentRoot && key === currentRoot),
          folders,
          gitBranch: folders[0]?.git_branch ?? null,
          items: byKey.get(key) ?? [],
        };
      })
      .filter((g) => g.isCurrent || g.items.length > 0 || !searchQuery.trim());
  }, [normalizedWs, normalizedSessions, searchQuery, t]);

  const handleWorkspaceSwitched = (res: SwitchWorkspaceResponse): void => {
    setWorkspaceInfo(workspaceInfoFromSwitch(res));
    const countSuffix =
      res.folders && res.folders.length > 1
        ? ` · ${t('workspace.foldersCount', { count: res.folders.length })}`
        : '';
    host.onNotify(
      `Switched workspace to ${folderBasename(res.current_root)} (${res.current_root})${countSuffix}`,
    );
  };

  const handleWorkspaceUpdated = (info: WorkspaceInfoDto): void => {
    setWorkspaceInfo(info);
    host.onNotify(
      `${folderBasename(info.current_root)} · ${t('workspace.foldersCount', { count: info.folders.length })}`,
    );
  };

  const handleAddWorkspaceClick = async (): Promise<void> => {
    if (window.agistackDesktop?.pickWorkspaceFolders) {
      const picked = await window.agistackDesktop.pickWorkspaceFolders();
      if (picked.length > 0) {
        try {
          const res = await workspaceClient.switchWorkspace({
            path: picked[0],
            folders: picked.length > 1 ? picked : undefined,
          });
          handleWorkspaceSwitched(res);
        } catch (err) {
          host.onNotify(String(err));
        }
      }
      return;
    }
    if (window.agistackDesktop?.pickWorkspace) {
      const picked = await window.agistackDesktop.pickWorkspace();
      if (picked) {
        try {
          const res = await workspaceClient.switchWorkspace({ path: picked });
          handleWorkspaceSwitched(res);
        } catch (err) {
          host.onNotify(String(err));
        }
      }
      return;
    }
    setModalState({ open: true, mode: 'workspace' });
  };

  const handleAddFolderToWorkspace = async (
    workspaceRoot: string,
    mountedFolders: string[],
  ): Promise<void> => {
    if (window.agistackDesktop?.pickWorkspaceFolders) {
      const picked = await window.agistackDesktop.pickWorkspaceFolders();
      if (picked.length === 0) return;
      try {
        let latest: WorkspaceInfoDto | null = null;
        for (const folderPath of picked) {
          latest = await workspaceClient.addWorkspaceFolder({
            path: folderPath,
            workspace_root: workspaceRoot,
            make_primary: false,
          });
        }
        if (latest) {
          handleWorkspaceUpdated(latest);
        }
      } catch (err) {
        host.onNotify(String(err));
      }
      return;
    }
    setModalState({
      open: true,
      mode: 'add-folder',
      targetRoot: workspaceRoot,
      mountedFolders,
    });
  };

  const handleSetPrimaryFolder = async (
    workspaceRoot: string,
    folders: WorkspaceFolderDto[],
    targetPath: string,
  ): Promise<void> => {
    const reordered = [targetPath, ...folders.map((f) => f.path).filter((p) => p !== targetPath)];
    try {
      const updated = await workspaceClient.updateWorkspaceFolders({
        workspace_root: workspaceRoot,
        folders: reordered,
      });
      setWorkspaceInfo(updated);
      host.onNotify(`Primary folder set to ${folderBasename(targetPath)}`);
    } catch (err) {
      host.onNotify(String(err));
    }
  };

  const handleRemoveFolder = async (workspaceRoot: string, folderPath: string): Promise<void> => {
    try {
      const updated = await workspaceClient.removeWorkspaceFolder(folderPath, workspaceRoot);
      setWorkspaceInfo(updated);
      host.onNotify(`Removed ${folderBasename(folderPath)} from workspace`);
    } catch (err) {
      host.onNotify(String(err));
    }
  };

  const handleSelectWorkspace = async (root: string): Promise<void> => {
    if (!root || root === '__ungrouped__' || root === normalizedWs?.current_root) return;
    try {
      const res = await workspaceClient.switchWorkspace({ path: root });
      handleWorkspaceSwitched(res);
    } catch (err) {
      host.onNotify(String(err));
    }
  };

  const handleOpenFolderInFiles = async (
    workspaceRoot: string,
    folder: WorkspaceFolderDto,
  ): Promise<void> => {
    if (workspaceRoot !== normalizedWs?.current_root) {
      await handleSelectWorkspace(workspaceRoot);
    }
    const sessionKey = activeSessionId ?? 'default';
    useRightbarStore.getState().openTab(sessionKey, {
      id: 'tab:files',
      kind: 'files',
      title: t('rightbar.tab.files'),
      closable: false,
      params: { folderRoot: folder.path },
    });
  };

  useEffect(() => {
    const unsubPicked = window.agistackDesktop?.onWorkspacePicked?.((picked) => {
      if (!picked) return;
      void workspaceClient.switchWorkspace({ path: picked })
        .then((res) => {
          setWorkspaceInfo(workspaceInfoFromSwitch(res));
          host.onNotify(
            `Switched workspace to ${folderBasename(res.current_root)} (${res.current_root})`,
          );
        })
        .catch((err) => {
          host.onNotify(String(err));
        });
    });

    const unsubFolders = window.agistackDesktop?.onFoldersAdded?.((pickedFolders) => {
      if (!pickedFolders || pickedFolders.length === 0) return;
      void (async () => {
        try {
          let latest: WorkspaceInfoDto | null = null;
          for (const folderPath of pickedFolders) {
            latest = await workspaceClient.addWorkspaceFolder({
              path: folderPath,
              make_primary: false,
            });
          }
          if (latest) {
            setWorkspaceInfo(latest);
            host.onNotify(
              `Added ${pickedFolders.map(folderBasename).join(', ')} to workspace`,
            );
          }
        } catch (err) {
          host.onNotify(String(err));
        }
      })();
    });

    return () => {
      unsubPicked?.();
      unsubFolders?.();
    };
  }, [host, setWorkspaceInfo]);

  const commitRename = async (sessionId: string): Promise<void> => {
    const trimmed = draftTitle.trim();
    setEditingId(null);
    if (trimmed) {
      await agentRuntime.handleRenameSession(sessionId, trimmed);
    }
  };

  const renderSessionItem = (
    s: SessionSummaryDto,
    showWorkspaceBadge: boolean,
  ): React.JSX.Element => {
    const isActive = s.session_id === activeSessionId;
    const isEditing = editingId === s.session_id;
    const label = s.title?.trim() || s.session_id;
    const hit = hitBySession.get(s.session_id);

    if (isEditing) {
      return (
        <div key={s.session_id} className="session-edit-row">
          <input
            aria-label="Edit session title"
            className="text-input"
            value={draftTitle}
            autoFocus
            onChange={(e) => setDraftTitle(e.target.value)}
            onBlur={() => void commitRename(s.session_id)}
            onKeyDown={(e) => {
              if (e.key === 'Enter') void commitRename(s.session_id);
              if (e.key === 'Escape') setEditingId(null);
            }}
          />
        </div>
      );
    }

    return (
      <div
        key={s.session_id}
        className={`ws-session-row ${isActive ? 'active' : ''}`}
        data-testid={`session-item-${s.session_id}`}
      >
        <button
          type="button"
          className="ws-session-main"
          onClick={() => {
            void agentRuntime.selectAndHydrate(s.session_id);
            host.onNavigateView('agistack.agent-runtime:chat');
          }}
        >
          <span className="ws-session-title-row">
            {s.pinned && <Pin size={10} className="ws-pin-indicator" />}
            <span className="ws-session-title">{label}</span>
          </span>
          <span className="ws-session-meta">
            {showWorkspaceBadge && s.workspace_root && (
              <span className="ws-mini-tag">{folderBasename(s.workspace_root)}</span>
            )}
            {s.updated_at_ms > 0 && <span>{formatRelativeTime(s.updated_at_ms)}</span>}
          </span>
          {hit && <span className="ws-search-snippet">{hit.snippet}</span>}
        </button>

        <div className="ws-session-actions">
          <button
            type="button"
            className="btn ghost icon-only"
            title={s.pinned ? t('workspace.unpin') : t('workspace.pin')}
            aria-label={s.pinned ? t('workspace.unpin') : t('workspace.pin')}
            onClick={() =>
              void agentRuntime.handleUpdateSessionMeta(s.session_id, { pinned: !s.pinned })
            }
          >
            {s.pinned ? <PinOff size={11} /> : <Pin size={11} />}
          </button>
          <button
            type="button"
            className="btn ghost icon-only"
            title={t('common.rename')}
            aria-label={`Rename ${s.session_id}`}
            onClick={() => {
              setEditingId(s.session_id);
              setDraftTitle(s.title ?? s.session_id);
            }}
          >
            <Pencil size={11} />
          </button>
          <button
            type="button"
            className="btn ghost icon-only"
            title={s.archived ? t('workspace.unarchive') : t('workspace.archive')}
            aria-label={s.archived ? t('workspace.unarchive') : t('workspace.archive')}
            onClick={() =>
              void agentRuntime.handleUpdateSessionMeta(s.session_id, { archived: !s.archived })
            }
          >
            {s.archived ? <ArchiveRestore size={11} /> : <Archive size={11} />}
          </button>
          <button
            type="button"
            className="btn ghost icon-only"
            title={t('common.delete')}
            aria-label={`Delete ${s.session_id}`}
            onClick={() => void agentRuntime.handleDeleteSession(s.session_id)}
          >
            <Trash2 size={11} />
          </button>
        </div>
      </div>
    );
  };

  return (
    <div className="workspace-tree-sidebar" data-testid="workspace-tree-sidebar">
      <div className="ws-sidebar-header">
        <span className="ws-sidebar-label">{t('workspace.title')}</span>
        <div className="ws-sidebar-header-actions">
          <button
            type="button"
            className="btn ghost icon-only"
            aria-label={t('shell.newSession')}
            title={t('shell.newSession')}
            onClick={() => void agentRuntime.handleNewSession()}
          >
            <SquarePen size={13} />
          </button>
        </div>
      </div>

      <div className="sidebar-search">
        <Search size={13} className="sidebar-search-icon" />
        <input
          aria-label="Search sessions (FTS5)"
          className="text-input sidebar-search-input"
          placeholder={t('shell.searchPlaceholder')}
          value={searchQuery}
          onChange={(e) => setSearchQuery(e.target.value)}
        />
      </div>

      <div className="ws-filter-strip">
        <div className="segmented-xs">
          <button
            type="button"
            className={!showArchived ? 'active' : ''}
            onClick={() => setShowArchived(false)}
          >
            {t('workspace.filterAll')}
          </button>
          <button
            type="button"
            className={showArchived ? 'active' : ''}
            onClick={() => setShowArchived(true)}
          >
            {t('workspace.filterArchived')}
          </button>
        </div>
        <div className="segmented-xs">
          <button
            type="button"
            className={groupMode === 'workspace' ? 'active' : ''}
            onClick={() => setGroupMode('workspace')}
          >
            {t('workspace.groupByWorkspace')}
          </button>
          <button
            type="button"
            className={groupMode === 'flat' ? 'active' : ''}
            onClick={() => setGroupMode('flat')}
          >
            {t('workspace.groupFlat')}
          </button>
        </div>
      </div>

      <div className="ws-tree-scroll">
        {groupMode === 'flat' ? (
          normalizedSessions.length === 0 ? (
            <div className="ws-empty">{t('workspace.noMatches')}</div>
          ) : (
            normalizedSessions.map((s) => renderSessionItem(s, true))
          )
        ) : (
          workspaceGroups.map((group) => {
            const isCollapsed = Boolean(collapsedGroups[group.key]);
            const showAll = Boolean(expandedWatermarks[group.key]) || Boolean(searchQuery.trim());
            const visibleItems = showAll ? group.items : group.items.slice(0, DEFAULT_WATERMARK);
            const hiddenCount = group.items.length - visibleItems.length;
            const hasMultiFolders = group.folders.length > 1;
            const trayCollapsed = Boolean(collapsedFolderTrays[group.key]);
            const mountedPaths = group.folders.map((f) => f.path);

            return (
              <div key={group.key} className="ws-group" data-testid={`ws-group-${group.label}`}>
                <div className={`ws-group-header ${group.isCurrent ? 'current' : ''}`}>
                  <button
                    type="button"
                    className="ws-group-toggle"
                    title={
                      hasMultiFolders
                        ? group.folders.map((f) => f.path).join('\n')
                        : group.key
                    }
                    onClick={() => {
                      setCollapsedGroups((prev) => ({ ...prev, [group.key]: !prev[group.key] }));
                      if (group.key !== '__ungrouped__') {
                        void handleSelectWorkspace(group.key);
                      }
                    }}
                  >
                    <ChevronRight
                      size={12}
                      className={`tree-chevron ${!isCollapsed ? 'open' : ''}`}
                    />
                    {group.isCurrent ? <FolderOpen size={13} /> : <Folder size={13} />}
                    <span className="ws-group-name">{group.label}</span>
                    {group.gitBranch && (
                      <span className="ws-branch-badge">{group.gitBranch}</span>
                    )}
                    {hasMultiFolders && (
                      <span
                        className="ws-folder-count-pill"
                        title={t('workspace.foldersCount', { count: group.folders.length })}
                        data-testid={`ws-folder-count-${group.label}`}
                      >
                        <Layers size={10} />
                        {group.folders.length}
                      </span>
                    )}
                    {group.isCurrent && <span className="ws-active-dot" />}
                  </button>

                  {isCollapsed && group.items.length > 0 && (
                    <span className="ws-collapsed-count">
                      {t('workspace.sessionsCount', { count: group.items.length })}
                    </span>
                  )}

                  {group.key !== '__ungrouped__' && (
                    <div className="ws-group-actions">
                      <button
                        type="button"
                        className="btn ghost icon-only ws-group-plus"
                        aria-label={t('workspace.addFolderTo', { name: group.label })}
                        title={t('workspace.addFolderTo', { name: group.label })}
                        data-testid={`ws-add-folder-${group.label}`}
                        onClick={() => void handleAddFolderToWorkspace(group.key, mountedPaths)}
                      >
                        <FolderPlus size={12} />
                      </button>
                      <button
                        type="button"
                        className="btn ghost icon-only ws-group-plus"
                        aria-label={t('workspace.newSessionIn', { name: group.label })}
                        title={t('workspace.newSessionIn', { name: group.label })}
                        onClick={() => void agentRuntime.handleNewSession(group.key)}
                      >
                        <Plus size={12} />
                      </button>
                    </div>
                  )}
                </div>

                {!isCollapsed && (
                  <div className="ws-group-items">
                    {hasMultiFolders && (
                      <WorkspaceFoldersTray
                        workspaceKey={group.key}
                        workspaceLabel={group.label}
                        folders={group.folders}
                        collapsed={trayCollapsed}
                        onToggleCollapsed={() =>
                          setCollapsedFolderTrays((prev) => ({
                            ...prev,
                            [group.key]: !prev[group.key],
                          }))
                        }
                        onAddFolder={() => void handleAddFolderToWorkspace(group.key, mountedPaths)}
                        onOpenFolder={(folder) => void handleOpenFolderInFiles(group.key, folder)}
                        onSetPrimary={(folderPath) =>
                          void handleSetPrimaryFolder(group.key, group.folders, folderPath)
                        }
                        onRemoveFolder={(folderPath) =>
                          void handleRemoveFolder(group.key, folderPath)
                        }
                      />
                    )}

                    {visibleItems.map((s) => renderSessionItem(s, false))}
                    {hiddenCount > 0 && (
                      <button
                        type="button"
                        className="ws-show-more"
                        onClick={() =>
                          setExpandedWatermarks((prev) => ({ ...prev, [group.key]: true }))
                        }
                      >
                        {t('workspace.showMore', { count: hiddenCount })}
                      </button>
                    )}
                    {showAll && group.items.length > DEFAULT_WATERMARK && !searchQuery.trim() && (
                      <button
                        type="button"
                        className="ws-show-more"
                        onClick={() =>
                          setExpandedWatermarks((prev) => ({ ...prev, [group.key]: false }))
                        }
                      >
                        {t('workspace.showLess')}
                      </button>
                    )}
                  </div>
                )}
              </div>
            );
          })
        )}
      </div>

      <div className="ws-add-footer">
        <button
          type="button"
          className="ws-add-btn"
          data-testid="add-workspace-btn"
          onClick={() => void handleAddWorkspaceClick()}
        >
          <FolderPlus size={14} />
          <span>{t('workspace.add')}</span>
        </button>
        {(window.agistackDesktop?.pickWorkspace || window.agistackDesktop?.pickWorkspaceFolders) && (
          <button
            type="button"
            className="btn ghost icon-only"
            title={t('workspace.modalTitle')}
            aria-label={t('workspace.modalTitle')}
            onClick={() => setModalState({ open: true, mode: 'workspace' })}
          >
            <Plus size={13} />
          </button>
        )}
      </div>

      {modalState.open && (
        <Suspense fallback={null}>
          <LazyMillerDirectoryModal
            open={modalState.open}
            mode={modalState.mode}
            initialPath={modalState.targetRoot ?? normalizedWs?.current_root}
            targetWorkspaceRoot={modalState.targetRoot}
            mountedFolders={modalState.mountedFolders}
            recentWorkspaces={normalizedWs?.recent_workspaces ?? []}
            onClose={() => setModalState({ open: false, mode: 'workspace' })}
            onSwitched={handleWorkspaceSwitched}
            onWorkspaceUpdated={handleWorkspaceUpdated}
            onNotify={host.onNotify}
          />
        </Suspense>
      )}
    </div>
  );
}
