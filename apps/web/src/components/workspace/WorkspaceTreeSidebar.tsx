import React, { Suspense, useEffect, useMemo, useState } from 'react';
import {
  Archive,
  ArchiveRestore,
  ChevronRight,
  Folder,
  FolderOpen,
  FolderPlus,
  Pencil,
  Pin,
  PinOff,
  Plus,
  Search,
  SquarePen,
  Trash2,
} from 'lucide-react';
import { useShallow } from 'zustand/react/shallow';

import type { HostViewContext, PluginUiSdk } from '@/host/PluginUiSdk';
import { useI18n } from '@/i18n/localeRuntime';
import { useAgentRuntime } from '@/plugins/agent-runtime/AgentRuntimeContext';
import { useSessionStore } from '@/plugins/agent-runtime/sessionStore';
import { resolvePluginRoutes } from '@/plugins/pluginRoutesFallback';
import { PLUGIN_IDS, pluginFetch } from '@/services/httpBase';

import type { SessionSearchHitDto } from '@/generated/SessionSearchHitDto';
import type { SessionSummaryDto } from '@/generated/SessionSummaryDto';
import type { SwitchWorkspaceRequest } from '@/generated/SwitchWorkspaceRequest';
import type { SwitchWorkspaceResponse } from '@/generated/SwitchWorkspaceResponse';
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

function basename(path: string): string {
  const clean = path.replace(/[\\/]+$/, '');
  const parts = clean.split(/[\\/]/);
  return parts[parts.length - 1] || clean || '/';
}

async function switchDevWorkspace(path: string): Promise<SwitchWorkspaceResponse> {
  const raw = await pluginFetch<{ current_root: string; recent_workspaces: string[] }>(
    PLUGIN_IDS.DEV_WORKSPACE,
    '/workspace/switch',
    {
      method: 'POST',
      body: JSON.stringify({ path } satisfies SwitchWorkspaceRequest),
    },
  );
  return {
    current_root: raw.current_root,
    recent_workspaces: raw.recent_workspaces,
    skills_count: 0,
    workflows_count: 0,
    rules_count: 0,
    lsp_active: false,
    lsp_language: null,
  };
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
  const [expandedWatermarks, setExpandedWatermarks] = useState<Record<string, boolean>>({});
  const [editingId, setEditingId] = useState<string | null>(null);
  const [draftTitle, setDraftTitle] = useState('');
  const [modalOpen, setModalOpen] = useState(false);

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

  useEffect(() => {
    if (!workspaceInfo) {
      void pluginFetch<WorkspaceInfoDto>(PLUGIN_IDS.DEV_WORKSPACE, '/workspace')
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
          workspace_root: workspaceInfo?.current_root ?? null,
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
  }, [sessions, sessionSummaries, workspaceInfo?.current_root, showArchived, searchQuery, hitBySession]);

  const workspaceGroups = useMemo(() => {
    const currentRoot = workspaceInfo?.current_root ?? '';
    const recent = workspaceInfo?.recent_workspaces ?? [];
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
      .map((key) => ({
        key,
        label: key === '__ungrouped__' ? t('workspace.ungrouped') : basename(key),
        isCurrent: Boolean(currentRoot && key === currentRoot),
        items: byKey.get(key) ?? [],
      }))
      .filter((g) => g.isCurrent || g.items.length > 0 || !searchQuery.trim());
  }, [workspaceInfo, normalizedSessions, searchQuery, t]);

  const handleWorkspaceSwitched = (res: SwitchWorkspaceResponse): void => {
    setWorkspaceInfo({
      current_root: res.current_root,
      recent_workspaces: res.recent_workspaces,
    });
    host.onNotify(
      `Switched workspace to ${basename(res.current_root)} (${res.current_root})`,
    );
  };

  const handleAddWorkspaceClick = async (): Promise<void> => {
    if (window.agistackDesktop?.pickWorkspace) {
      const picked = await window.agistackDesktop.pickWorkspace();
      if (picked) {
        try {
          const res = await switchDevWorkspace(picked);
          handleWorkspaceSwitched(res);
        } catch (err) {
          host.onNotify(String(err));
        }
      }
      return;
    }
    setModalOpen(true);
  };

  const handleSelectWorkspace = async (root: string): Promise<void> => {
    if (!root || root === '__ungrouped__' || root === workspaceInfo?.current_root) return;
    try {
      const res = await switchDevWorkspace(root);
      handleWorkspaceSwitched(res);
    } catch (err) {
      host.onNotify(String(err));
    }
  };

  useEffect(() => {
    const unsub = window.agistackDesktop?.onWorkspacePicked?.((picked) => {
      if (!picked) return;
      void switchDevWorkspace(picked)
        .then((res) => {
          setWorkspaceInfo({
            current_root: res.current_root,
            recent_workspaces: res.recent_workspaces,
          });
          host.onNotify(
            `Switched workspace to ${basename(res.current_root)} (${res.current_root})`,
          );
        })
        .catch((err) => {
          host.onNotify(String(err));
        });
    });
    return () => {
      unsub?.();
    };
  }, [host, setWorkspaceInfo]);

  const commitRename = async (sessionId: string): Promise<void> => {
    const trimmed = draftTitle.trim();
    setEditingId(null);
    if (trimmed) {
      await agentRuntime.handleRenameSession(sessionId, trimmed);
    }
  };

  const renderSessionItem = (s: SessionSummaryDto, showWorkspaceBadge: boolean): React.JSX.Element => {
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
              <span className="ws-mini-tag">{basename(s.workspace_root)}</span>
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
            onClick={() => void agentRuntime.handleNewSession(workspaceInfo?.current_root)}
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

            return (
              <div key={group.key} className="ws-group">
                <div className={`ws-group-header ${group.isCurrent ? 'current' : ''}`}>
                  <button
                    type="button"
                    className="ws-group-toggle"
                    title={group.key}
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
                    {group.isCurrent && <span className="ws-active-dot" />}
                  </button>
                  {group.key !== '__ungrouped__' && (
                    <button
                      type="button"
                      className="btn ghost icon-only ws-group-plus"
                      aria-label={t('workspace.newSessionIn', { name: group.label })}
                      title={t('workspace.newSessionIn', { name: group.label })}
                      onClick={() => void agentRuntime.handleNewSession(group.key)}
                    >
                      <Plus size={12} />
                    </button>
                  )}
                </div>

                {!isCollapsed && (
                  <div className="ws-group-items">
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
        {window.agistackDesktop?.pickWorkspace && (
          <button
            type="button"
            className="btn ghost icon-only"
            title={t('workspace.modalTitle')}
            aria-label={t('workspace.modalTitle')}
            onClick={() => setModalOpen(true)}
          >
            <Plus size={13} />
          </button>
        )}
      </div>

      {modalOpen && (
        <Suspense fallback={null}>
          <LazyMillerDirectoryModal
            open={modalOpen}
            initialPath={workspaceInfo?.current_root}
            recentWorkspaces={workspaceInfo?.recent_workspaces ?? []}
            onClose={() => setModalOpen(false)}
            onSwitched={handleWorkspaceSwitched}
            onNotify={host.onNotify}
          />
        </Suspense>
      )}
    </div>
  );
}
