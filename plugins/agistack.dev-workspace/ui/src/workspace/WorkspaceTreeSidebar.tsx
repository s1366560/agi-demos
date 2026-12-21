import { useWorkspacePorts, type SessionNavigation } from '../ports';
import React, { Suspense, useEffect, useMemo, useState } from 'react';
import {
  ChevronRight,
  Folder,
  FolderOpen,
  Pencil,
  Layers,
  Pin,
  Plus,
} from 'lucide-react';
import { useShallow } from 'zustand/react/shallow';

import { WorkspaceFoldersTray } from '../folders';
import { useWorkspaceHealth, WorkspaceSidebarIssue } from '../WorkspaceHealth';
import { useFeedbackCopy } from '../feedback';
import { WorkspaceEditor } from './WorkspaceEditor';
import { WorkspaceToolbar } from './WorkspaceToolbar';
import { commitWorkspaceSelection } from '../selection';
import {
  defaultSessionWorkspaceRoot,
  folderBasename,
  getWorkspaceProfileFolders,
  normalizeWorkspaceInfo,
  workspaceInfoFromSwitch,
} from './workspaceUtils';
import type { HostViewContext } from '@agistack/plugin-ui-sdk';
import { useI18n } from '@agistack/plugin-ui-sdk';
import { useWorkspaceStore } from '../activeWorkspace';

import type { SessionSearchHitDto } from '@agistack/plugin-contracts/generated/SessionSearchHitDto';
import type { SessionSummaryDto } from '@agistack/plugin-contracts/generated/SessionSummaryDto';
import type { SwitchWorkspaceResponse } from '@agistack/dev-workspace-contracts/generated/SwitchWorkspaceResponse';
import type { WorkspaceFolderDto } from '@agistack/dev-workspace-contracts/generated/WorkspaceFolderDto';
import type { WorkspaceProfileDto } from '@agistack/dev-workspace-contracts/generated/WorkspaceProfileDto';

const LazyMillerDirectoryModal = React.lazy(() =>
  import('./MillerDirectoryModal').then((mod) => ({
    default: mod.MillerDirectoryModal,
  })),
);

export interface WorkspaceTreeSidebarProps {
  navigation: SessionNavigation;
  host: HostViewContext;
}

const DEFAULT_WATERMARK = 5;

export function WorkspaceTreeSidebar({
  navigation: agentRuntime, host,
}: WorkspaceTreeSidebarProps): React.JSX.Element {
  const { t, formatRelativeTime } = useI18n();

  const { files: workspaceClient, pickWorkspace, pickWorkspaceFolders, openFolder } = useWorkspacePorts();
  const health = useWorkspaceHealth();
  const copy = useFeedbackCopy();
  const [localError, setLocalError] = useState('');
  const [searchError, setSearchError] = useState(false);
  const [searchQuery, setSearchQuery] = useState('');
  const [searchHits, setSearchHits] = useState<SessionSearchHitDto[]>([]);
  const [groupMode, setGroupMode] = useState<'workspace' | 'flat'>('workspace');
  const [showArchived, setShowArchived] = useState(false);
  const [collapsedGroups, setCollapsedGroups] = useState<Record<string, boolean>>({});
  const [collapsedFolderTrays, setCollapsedFolderTrays] = useState<Record<string, boolean>>({});
  const [expandedWatermarks, setExpandedWatermarks] = useState<Record<string, boolean>>({});
  const [browsing, setBrowsing] = useState(false);
  const [editing, setEditing] = useState<{ profile: WorkspaceProfileDto; revision?: number }>();

  const { workspaceInfo, setWorkspaceInfo } = useWorkspaceStore(
    useShallow((s) => ({ workspaceInfo: s.workspaceInfo, setWorkspaceInfo: s.setWorkspaceInfo })),
  );
  const { sessions, sessionSummaries, activeSessionId, search, SessionMenu } = agentRuntime;

  const normalizedWs = useMemo(
    () => (workspaceInfo ? normalizeWorkspaceInfo(workspaceInfo) : null),
    [workspaceInfo],
  );

  useEffect(() => {
    setSearchError(false);
    const q = searchQuery.trim();
    if (!q) {
      setSearchHits([]);
      return;
    }
    let current = true;
    setSearchHits([]);
    const timer = setTimeout(() => {
      void search(q)
        .then(rows => { if (current) setSearchHits(rows); })
        .catch(() => { if (current) setSearchError(true); });
    }, 180);
    return () => { current = false; clearTimeout(timer); };
  }, [search, searchQuery]);

  const hitBySession = useMemo(() => {
    const map = new Map<string, SessionSearchHitDto>();
    for (const hit of searchHits) {
      if (!map.has(hit.session_id)) map.set(hit.session_id, hit);
    }
    return map;
  }, [searchHits]);

  const matches = useMemo(() => {
    const query = searchQuery.trim().toLowerCase();
    return new Set(normalizedWs?.workspaces.filter(profile =>
      query && (profile.name.toLowerCase().includes(query) ||
        profile.folders.some(folder => folder.path.toLowerCase().includes(query))),
    ).map(profile => profile.primary_root));
  }, [normalizedWs, searchQuery]);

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
        const binding = s.workspace_binding;
        const root = binding
          ? normalizedWs?.workspaces.find(w => w.workspace_id === binding.workspace_id)?.primary_root
          : s.workspace_root ?? normalizedWs?.current_root;
        if (root && matches.has(root)) return true;
        return (
          s.session_id.toLowerCase().includes(q) ||
          (s.title ?? '').toLowerCase().includes(q) ||
          (s.workspace_root ?? '').toLowerCase().includes(q) ||
          s.workspace_binding?.folders.some(f => (f.path + ' ' + (f.branch ?? '')).toLowerCase().includes(q)) ||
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
    normalizedWs,
    matches,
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
    for (const profile of normalizedWs?.workspaces ?? []) pushKey(profile.primary_root);

    const byKey = new Map<string, SessionSummaryDto[]>();
    for (const k of orderedKeys) byKey.set(k, []);

    for (const item of normalizedSessions) {
      const binding = item.workspace_binding;
      const source = binding && normalizedWs?.workspaces.find(w => w.workspace_id === binding.workspace_id);
      const key = binding ? source?.primary_root ?? '__ungrouped__' : item.workspace_root || currentRoot || '__ungrouped__';
      const arr = byKey.get(key) ?? [];
      arr.push(item);
      byKey.set(key, arr);
      if (!orderedKeys.includes(key)) orderedKeys.push(key);
    }

    return orderedKeys
      .map((key) => {
        const folders: WorkspaceFolderDto[] =
          key === '__ungrouped__' ? [] : getWorkspaceProfileFolders(normalizedWs, key);
        const profile = normalizedWs?.workspaces.find(w => w.primary_root === key);
        return {
          key, profile,
          label: key === '__ungrouped__' ? t('workspace.ungrouped') : profile?.name ?? folderBasename(key),
          isCurrent: Boolean(currentRoot && key === currentRoot),
          folders,
          gitBranch: folders[0]?.git_branch ?? null,
          items: byKey.get(key) ?? [],
        };
      })
      .filter(g => !searchQuery.trim() || matches.has(g.key) || g.items.length > 0);
  }, [normalizedWs, normalizedSessions, searchQuery, matches, t]);

  const handleWorkspaceSwitched = (res: SwitchWorkspaceResponse): void => {
    setLocalError('');
    setWorkspaceInfo(workspaceInfoFromSwitch(res));
    setGroupMode('workspace');
    setSearchQuery('');
  };

  const handleAddWorkspaceClick = async (): Promise<void> => {
    if (!pickWorkspaceFolders && !pickWorkspace) {
      setBrowsing(true);
      return;
    }
    let choosing = true;
    try {
      const paths = pickWorkspaceFolders ? await pickWorkspaceFolders() : [await pickWorkspace?.() ?? ''];
      choosing = false;
      const selection = await commitWorkspaceSelection(workspaceClient, paths, {
        mode: 'workspace', revision: normalizedWs?.revision,
      });
      if (selection?.switched) handleWorkspaceSwitched(selection.switched);
    } catch {
      if (choosing) setLocalError(copy.folder);
      else if (health) health.notify();
      else setLocalError(copy.check);
    }
  };

  const handleSelectWorkspace = async (root: string): Promise<boolean> => {
    if (!root || root === '__ungrouped__' || root === normalizedWs?.current_root) return false;
    try {
      const res = await workspaceClient.switchWorkspace({ path: root });
      handleWorkspaceSwitched(res);
      return true;
    } catch {
      if (health) health.notify();
      else setLocalError(copy.check);
      return false;
    }
  };

  const handleOpenFolderInFiles = async (
    workspaceRoot: string,
    folder: WorkspaceFolderDto,
  ): Promise<void> => {
    const binding = activeSessionId ? sessionSummaries[activeSessionId]?.workspace_binding : undefined;
    if (binding) {
      const target = binding.folders.find(item => item.source_root === folder.path);
      if (target) openFolder(activeSessionId!, target.path, t('rightbar.tab.files'));
      else setLocalError(t('rightbar.files.unmounted'));
      return;
    }
    if (workspaceRoot !== normalizedWs?.current_root) {
      if (!await handleSelectWorkspace(workspaceRoot)) return;
    }
    const sessionKey = activeSessionId ?? 'default';
    openFolder(sessionKey, folder.path, t('rightbar.tab.files'));
  };

  const renderSessionItem = (
    s: SessionSummaryDto,
    showWorkspaceBadge: boolean,
  ): React.JSX.Element => {
    const isActive = s.session_id === activeSessionId;
    const label = s.title?.trim() || s.session_id;
    const hit = hitBySession.get(s.session_id);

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
            {s.workspace_binding?.folders[0]?.branch && <span className="ws-mini-tag"
              title={s.workspace_binding.folders.map(f => f.path).join('\n')}>
              <span>{s.workspace_binding.folders[0].branch}</span>
              {s.workspace_binding.folders.length > 1 && '+' + (s.workspace_binding.folders.length - 1)}
            </span>}
            {s.updated_at_ms > 0 && <span>{formatRelativeTime(s.updated_at_ms)}</span>}
          </span>
          {hit && <span className="ws-search-snippet">{hit.snippet}</span>}
        </button>

        <SessionMenu id={s.session_id} />
      </div>
    );
  };

  return (
    <div className="workspace-tree-sidebar" data-testid="workspace-tree-sidebar">
      <WorkspaceToolbar
        query={searchQuery} onSearch={setSearchQuery}
        archived={showArchived} onArchived={setShowArchived}
        groupMode={groupMode} onGroupMode={setGroupMode}
        onNewSession={() => void agentRuntime.handleNewSession()}
        onAdd={() => void handleAddWorkspaceClick()}
        onBrowse={pickWorkspace || pickWorkspaceFolders ? () => setBrowsing(true) : undefined}
      />

      <WorkspaceSidebarIssue />
      {localError && <div className="ws-inline-issue" role="alert">{localError}
        <button type="button" className="btn sm" onClick={()=>setLocalError('')}>{copy.close}</button>
      </div>}
      {searchError && <div className="ws-inline-issue" role="alert">{copy.sessions}</div>}
      <div className="ws-tree-scroll">
        {groupMode === 'flat' ? (
          normalizedSessions.length === 0 ? (
            <div className="ws-empty">{t('workspace.noMatches')}</div>
          ) : (
            normalizedSessions.map((s) => renderSessionItem(s, true))
          )
        ) : (
          workspaceGroups.length === 0 && searchQuery.trim() ? (
            <div className="ws-empty">{t('workspace.noMatches')}</div>
          ) : workspaceGroups.map((group) => {
            const isCollapsed = Boolean(collapsedGroups[group.key]);
            const showAll = Boolean(expandedWatermarks[group.key]) || Boolean(searchQuery.trim());
            const visibleItems = showAll ? group.items : group.items.slice(0, DEFAULT_WATERMARK);
            const hiddenCount = group.items.length - visibleItems.length;
            const hasMultiFolders = group.folders.length > 1;
            const trayCollapsed = Boolean(collapsedFolderTrays[group.key]);
            const profile = group.profile;

            return (
              <div key={group.profile?.workspace_id ?? group.key} className="ws-group" data-testid={`ws-group-${group.label}`}>
                <div className={`ws-group-header ${group.isCurrent ? 'current' : ''}`}>
                  <button
                    type="button"
                    className="ws-group-expand"
                    aria-label={group.label} aria-expanded={!isCollapsed}
                    title={t('workspace.sessionsCount', { count: group.items.length })}
                    onClick={() => setCollapsedGroups(prev => ({...prev,[group.key]:!prev[group.key]}))}
                  >
                    <ChevronRight size={12} className={`tree-chevron ${!isCollapsed ? 'open' : ''}`} />
                  </button>
                  <button type="button" className="ws-group-toggle ws-group-switch"
                    aria-current={group.isCurrent || undefined}
                    title={group.label + ' · ' + t('workspace.switch') + ' · ' + group.folders.map(f => f.path).join('\n')}
                    onClick={() => void handleSelectWorkspace(group.key)}>
                    {group.isCurrent ? <FolderOpen size={13} /> : <Folder size={13} />}
                    <span className="ws-group-name">{group.label}</span>
                    {group.gitBranch && !hasMultiFolders && (
                      <span className="ws-branch-badge">{group.gitBranch}</span>
                    )}
                    {group.isCurrent && <span className="ws-active-dot" />}
                  </button>

                  {hasMultiFolders && profile && (
                    <button type="button" className="ws-folder-count-pill"
                      title={t('workspace.foldersCount', { count: group.folders.length })}
                      aria-label={t('workspace.foldersCount', { count: group.folders.length })}
                      data-testid={`ws-folder-count-${group.label}`}
                      aria-expanded={!isCollapsed && !trayCollapsed}
                      onClick={() => {
                        if (isCollapsed) setCollapsedGroups(prev => ({ ...prev, [group.key]: false }));
                        setCollapsedFolderTrays(prev => ({ ...prev, [group.key]: !isCollapsed && !trayCollapsed }));
                      }}>
                      <Layers size={11} />
                      {group.folders.length}
                    </button>
                  )}

                  {profile && (
                    <div className="ws-group-actions">
                      <button
                        type="button" className="ws-icon"
                        aria-label={t('workspace.editNamed', { name: group.label })}
                        title={t('workspace.edit')}
                        data-testid={`ws-edit-${group.label}`}
                        onClick={() => setEditing({
                          profile: { ...profile, folders: group.folders }, revision: normalizedWs?.revision,
                        })}
                      >
                        <Pencil size={13} />
                      </button>
                      <button
                        type="button" className="ws-icon"
                        aria-label={t('workspace.newSessionIn', { name: group.label })}
                        title={t('workspace.newSessionIn', { name: group.label })}
                        onClick={() => void agentRuntime.handleNewSession(group.key)}
                      >
                        <Plus size={16} />
                      </button>
                    </div>
                  )}
                </div>

                {!isCollapsed && (
                  <div className="ws-group-items">
                    {hasMultiFolders && profile && !trayCollapsed && (
                      <WorkspaceFoldersTray
                        translate={t}
                        workspaceLabel={group.label}
                        folders={group.folders}
                        onOpenFolder={folder => void handleOpenFolderInFiles(group.key, folder)}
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

      {editing && <WorkspaceEditor {...editing} onClose={() => setEditing(undefined)} />}
      {browsing && (
        <Suspense fallback={null}>
          <LazyMillerDirectoryModal
            open mode="workspace"
            initialPath={normalizedWs?.current_root}
            recentWorkspaces={normalizedWs?.recent_workspaces ?? []}
            onClose={() => setBrowsing(false)}
            onSwitched={handleWorkspaceSwitched}
          />
        </Suspense>
      )}
    </div>
  );
}
