import React, { useCallback, useEffect, useMemo, useState } from 'react';
import {
  Check,
  ChevronRight,
  FileText,
  Folder,
  FolderGit2,
  FolderPlus,
  HardDrive,
  Pencil,
  Plug,
  Plus,
  Server,
  X,
} from 'lucide-react';

import {
  buildBreadcrumbs,
  folderBasename,
  formatShortPath,
  workspaceInfoFromSwitch,
} from '@/components/workspace/workspaceUtils';
import { useI18n } from '@/i18n/localeRuntime';
import type { PluginUiSdk } from '@/host/PluginUiSdk';
import { resolveWorkspaceClient } from '@/plugins/dev-workspace/workspaceClient';
import { PLUGIN_IDS, pluginFetch } from '@/services/httpBase';

import type { ConnectExecdRequest } from '@/generated/ConnectExecdRequest';
import type { CreateDirectoryRequest } from '@/generated/CreateDirectoryRequest';
import type { CreateWorktreeRequest } from '@/generated/CreateWorktreeRequest';
import type { DirectoryListResponse } from '@/generated/DirectoryListResponse';
import type { McpServerSummaryDto } from '@/generated/McpServerSummaryDto';
import type { SwitchWorkspaceResponse } from '@/generated/SwitchWorkspaceResponse';
import type { WorkspaceInfoDto } from '@/generated/WorkspaceInfoDto';
import type { WorktreeDto } from '@/generated/WorktreeDto';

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

type ModalTab = 'local' | 'worktree' | 'remote';

export function MillerDirectoryModal({
  sdk,
  open,
  mode = 'workspace',
  initialPath,
  targetWorkspaceRoot,
  mountedFolders,
  recentWorkspaces,
  onClose,
  onSwitched,
  onWorkspaceUpdated,
  onNotify,
}: MillerDirectoryModalProps): React.JSX.Element | null {
  const workspaceClient = useMemo(() => resolveWorkspaceClient(sdk), [sdk]);
  const { t } = useI18n();
  const isAddFolder = mode === 'add-folder';
  const [tab, setTab] = useState<ModalTab>('local');
  const [showHidden, setShowHidden] = useState(false);
  const [leftCol, setLeftCol] = useState<DirectoryListResponse | null>(null);
  const [rightCol, setRightCol] = useState<DirectoryListResponse | null>(null);
  const [selectedPath, setSelectedPath] = useState<string>(initialPath ?? '');
  const [stagedPaths, setStagedPaths] = useState<string[]>([]);
  const [editingPath, setEditingPath] = useState(false);
  const [pathDraft, setPathDraft] = useState('');
  const [creatingDir, setCreatingDir] = useState(false);
  const [newDirName, setNewDirName] = useState('');
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [recentList, setRecentList] = useState<string[]>(recentWorkspaces);

  // Worktree tab state
  const [worktrees, setWorktrees] = useState<WorktreeDto[]>([]);
  const [wtBranch, setWtBranch] = useState('');
  const [wtDir, setWtDir] = useState('');

  // Remote execd tab state
  const [execdName, setExecdName] = useState('');
  const [execdMode, setExecdMode] = useState<'docker' | 'ssh' | 'local'>('docker');
  const [execdTarget, setExecdTarget] = useState('');
  const [execdWorkspace, setExecdWorkspace] = useState('/workspace');

  const mountedSet = useMemo(() => new Set(mountedFolders ?? []), [mountedFolders]);

  useEffect(() => {
    setRecentList(recentWorkspaces);
  }, [recentWorkspaces]);

  useEffect(() => {
    if (open) {
      setStagedPaths([]);
      setTab('local');
      setError(null);
      setEditingPath(false);
      setCreatingDir(false);
    }
  }, [open, mode]);

  const loadDirectoryPair = useCallback(
    async (targetPath?: string) => {
      setError(null);
      try {
        const current = await workspaceClient.listDirectory(targetPath, showHidden);
        setRightCol(current);
        setSelectedPath(current.path);
        setPathDraft(current.path);
        if (current.parent_path) {
          const parent = await workspaceClient.listDirectory(current.parent_path, showHidden).catch(() => current);
          setLeftCol(parent);
        } else {
          setLeftCol(current);
        }
      } catch (err) {
        setError(String(err));
      }
    },
    [showHidden, workspaceClient],
  );

  useEffect(() => {
    if (!open) return;
    if (tab === 'local') {
      void loadDirectoryPair(initialPath || targetWorkspaceRoot || undefined);
    } else if (tab === 'worktree') {
      void pluginFetch<WorktreeDto[]>(PLUGIN_IDS.DEV_WORKSPACE, '/worktrees')
        .then(setWorktrees)
        .catch(() => setWorktrees([]));
    }
  }, [open, tab, initialPath, targetWorkspaceRoot, loadDirectoryPair]);

  useEffect(() => {
    if (!open) return;
    const onKey = (e: KeyboardEvent): void => {
      if (e.key === 'Escape') {
        e.preventDefault();
        onClose();
      }
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, [open, onClose]);

  if (!open) return null;

  const toggleStagePath = (dirPath: string): void => {
    const clean = dirPath.trim();
    if (!clean) return;
    if (isAddFolder && mountedSet.has(clean)) return;
    setStagedPaths((prev) =>
      prev.includes(clean) ? prev.filter((item) => item !== clean) : [...prev, clean],
    );
  };

  const handleSelectLeftDir = async (dirPath: string): Promise<void> => {
    setError(null);
    setSelectedPath(dirPath);
    setPathDraft(dirPath);
    try {
      const listed = await workspaceClient.listDirectory(dirPath, showHidden);
      setRightCol(listed);
    } catch (err) {
      setError(String(err));
    }
  };

  const handleOpenRightDir = async (dirPath: string): Promise<void> => {
    await loadDirectoryPair(dirPath);
  };

  const handleCreateDir = async (e: React.FormEvent): Promise<void> => {
    e.preventDefault();
    const trimmed = newDirName.trim();
    if (!trimmed || !rightCol?.path) return;
    setError(null);
    try {
      const res = await pluginFetch<{ path: string; created: boolean }>(
        PLUGIN_IDS.DEV_WORKSPACE,
        '/fs/mkdir',
        {
          method: 'POST',
          body: JSON.stringify({
            parent: rightCol.path,
            name: trimmed,
          } satisfies CreateDirectoryRequest),
        },
      );
      setNewDirName('');
      setCreatingDir(false);
      await loadDirectoryPair(res.path);
    } catch (err) {
      setError(String(err));
    }
  };

  const commitFolders = async (paths: string[]): Promise<void> => {
    const unique: string[] = [];
    for (const raw of paths) {
      const clean = raw.trim();
      if (!clean || unique.includes(clean)) continue;
      if (isAddFolder && mountedSet.has(clean)) continue;
      unique.push(clean);
    }
    if (unique.length === 0) return;

    setBusy(true);
    setError(null);
    try {
      if (isAddFolder) {
        let latest: WorkspaceInfoDto | null = null;
        for (const folderPath of unique) {
          latest = await workspaceClient.addWorkspaceFolder({
            path: folderPath,
            workspace_root: targetWorkspaceRoot,
            make_primary: false,
          });
        }
        if (latest) {
          onWorkspaceUpdated?.(latest);
        }
        onClose();
      } else {
        const res = await workspaceClient.switchWorkspace({
          path: unique[0],
          folders: unique.length > 1 ? unique : undefined,
        });
        onSwitched?.(res);
        onWorkspaceUpdated?.(workspaceInfoFromSwitch(res));
        onClose();
      }
    } catch (err) {
      setError(String(err));
    } finally {
      setBusy(false);
    }
  };

  const handleRemoveRecent = async (path: string): Promise<void> => {
    try {
      const params = new URLSearchParams({ path });
      const res = await pluginFetch<{ recent_workspaces: string[] }>(
        PLUGIN_IDS.DEV_WORKSPACE,
        `/workspace/recent?${params.toString()}`,
        { method: 'DELETE' },
      );
      setRecentList(res.recent_workspaces);
    } catch (err) {
      setError(String(err));
    }
  };

  const handleCreateWorktree = async (e: React.FormEvent): Promise<void> => {
    e.preventDefault();
    if (!wtBranch.trim() || !wtDir.trim()) return;
    setBusy(true);
    setError(null);
    try {
      const created = await pluginFetch<WorktreeDto>(PLUGIN_IDS.DEV_WORKSPACE, '/worktrees', {
        method: 'POST',
        body: JSON.stringify({
          branch: wtBranch.trim(),
          dir_name: wtDir.trim(),
        } satisfies CreateWorktreeRequest),
      });
      setWtBranch('');
      setWtDir('');
      onNotify(`Created Git worktree ${created.branch}`);
      await commitFolders([created.path]);
    } catch (err) {
      setError(String(err));
      setBusy(false);
    }
  };

  const handleConnectRemote = async (e: React.FormEvent): Promise<void> => {
    e.preventDefault();
    if (!execdName.trim() || !execdWorkspace.trim()) return;
    setBusy(true);
    setError(null);
    try {
      const req: ConnectExecdRequest = {
        name: execdName.trim(),
        mode: execdMode,
        target: execdTarget.trim() || null,
        workspace_root: execdWorkspace.trim(),
        binary_path: null,
        call_timeout_ms: null,
      };
      const mounted = await pluginFetch<McpServerSummaryDto>(PLUGIN_IDS.MCP, '/execd/mount', {
        method: 'POST',
        body: JSON.stringify(req),
      });
      onNotify(`Mounted remote execd workspace "${mounted.name}" (${mounted.tool_count} tools).`);
      onClose();
    } catch (err) {
      setError(String(err));
    } finally {
      setBusy(false);
    }
  };

  const homePath = rightCol?.home_path ?? null;
  const crumbs = buildBreadcrumbs(selectedPath, homePath);
  const leftDirs = (leftCol?.entries ?? []).filter((e) => e.is_dir);
  const rightEntries = rightCol?.entries ?? [];
  const meta = rightCol?.metadata;
  const effectiveTargets =
    stagedPaths.length > 0
      ? stagedPaths
      : selectedPath.trim() && !(isAddFolder && mountedSet.has(selectedPath.trim()))
        ? [selectedPath.trim()]
        : [];
  const selectedIsStaged = Boolean(selectedPath && stagedPaths.includes(selectedPath));
  const selectedIsMounted = Boolean(isAddFolder && selectedPath && mountedSet.has(selectedPath));
  const modalTitle = isAddFolder ? t('workspace.addFolderModalTitle') : t('workspace.modalTitle');
  const confirmLabel = isAddFolder
    ? effectiveTargets.length > 1
      ? t('workspace.addFoldersConfirm', { count: effectiveTargets.length })
      : t('workspace.addFolderConfirm')
    : effectiveTargets.length > 1
      ? t('workspace.addWorkspaceWithFolders', { count: effectiveTargets.length })
      : t('workspace.addAndOpen');

  return (
    <div
      className="modal-backdrop"
      role="presentation"
      onClick={(e) => {
        if (e.target === e.currentTarget) onClose();
      }}
    >
      <div
        className="miller-modal"
        role="dialog"
        aria-modal="true"
        aria-label={modalTitle}
        data-testid="miller-directory-modal"
      >
        <header className="miller-header">
          <div className="miller-title-row">
            <HardDrive size={16} />
            <h2>{modalTitle}</h2>
          </div>
          <div className="miller-header-right">
            <div className="miller-tabs-inline" role="tablist">
              <button
                type="button"
                role="tab"
                aria-selected={tab === 'local'}
                className={`miller-tab ${tab === 'local' ? 'active' : ''}`}
                onClick={() => setTab('local')}
              >
                <Folder size={13} />
                {t('workspace.tabLocal')}
              </button>
              <button
                type="button"
                role="tab"
                aria-selected={tab === 'worktree'}
                className={`miller-tab ${tab === 'worktree' ? 'active' : ''}`}
                onClick={() => setTab('worktree')}
              >
                <FolderGit2 size={13} />
                {t('workspace.tabWorktree')}
              </button>
              {!isAddFolder && (
                <button
                  type="button"
                  role="tab"
                  aria-selected={tab === 'remote'}
                  className={`miller-tab ${tab === 'remote' ? 'active' : ''}`}
                  onClick={() => setTab('remote')}
                >
                  <Server size={13} />
                  {t('workspace.tabRemote')}
                </button>
              )}
            </div>
            <button
              type="button"
              className="btn ghost icon-only sm"
              aria-label={t('common.close')}
              onClick={onClose}
            >
              <X size={15} />
            </button>
          </div>
        </header>

        {error && <div className="miller-error">{error}</div>}

        {tab === 'local' && (
          <>
            <div className="miller-breadcrumb-bar">
              {editingPath ? (
                <form
                  className="miller-path-form"
                  onSubmit={(e) => {
                    e.preventDefault();
                    setEditingPath(false);
                    void loadDirectoryPair(pathDraft.trim());
                  }}
                >
                  <input
                    type="text"
                    className="text-input mono"
                    aria-label={t('workspace.editPath')}
                    value={pathDraft}
                    onChange={(e) => setPathDraft(e.target.value)}
                    autoFocus
                  />
                  <button type="submit" className="btn primary sm">
                    <Check size={12} />
                  </button>
                </form>
              ) : (
                <div className="miller-crumbs-wrap">
                  <div className="miller-crumbs">
                    {crumbs.map((c, idx) => (
                      <React.Fragment key={c.fullPath}>
                        {idx > 0 && <ChevronRight size={12} className="crumb-sep" />}
                        <button
                          type="button"
                          className="miller-crumb-btn"
                          onClick={() => void loadDirectoryPair(c.fullPath)}
                        >
                          {c.label}
                        </button>
                      </React.Fragment>
                    ))}
                  </div>
                  <button
                    type="button"
                    className="btn ghost icon-only sm miller-edit-path-btn"
                    aria-label={t('workspace.editPath')}
                    title={t('workspace.editPath')}
                    onClick={() => setEditingPath(true)}
                  >
                    <Pencil size={12} />
                  </button>
                </div>
              )}

              <div className="miller-bar-actions">
                <button
                  type="button"
                  className={`btn ghost sm ${selectedIsStaged ? 'active-chrome' : ''}`}
                  disabled={!selectedPath || selectedIsMounted}
                  onClick={() => toggleStagePath(selectedPath)}
                  data-testid="miller-stage-current-btn"
                >
                  {selectedIsStaged ? <Check size={13} /> : <Plus size={13} />}
                  {t('workspace.stageFolder')}
                </button>
                <button
                  type="button"
                  className="btn ghost sm"
                  onClick={() => setCreatingDir((v) => !v)}
                >
                  <FolderPlus size={13} />
                  {t('workspace.newFolder')}
                </button>
              </div>
            </div>

            {creatingDir && (
              <form className="miller-mkdir-bar" onSubmit={(e) => void handleCreateDir(e)}>
                <input
                  type="text"
                  className="text-input"
                  placeholder={t('workspace.newFolderPlaceholder')}
                  value={newDirName}
                  onChange={(e) => setNewDirName(e.target.value)}
                  autoFocus
                />
                <button type="submit" className="btn primary sm">
                  {t('common.create')}
                </button>
                <button
                  type="button"
                  className="btn ghost sm"
                  onClick={() => setCreatingDir(false)}
                >
                  {t('common.cancel')}
                </button>
              </form>
            )}

            <div className="miller-columns">
              <div className="miller-col" aria-label="Parent directories">
                {leftCol && (
                  <div className="miller-col-header">
                    <span className="mono miller-col-path" title={leftCol.path}>
                      {formatShortPath(leftCol.path, homePath)}
                    </span>
                    <span className="miller-col-count">
                      {t('workspace.itemsCount', { count: leftDirs.length })}
                    </span>
                  </div>
                )}
                {leftDirs.length === 0 ? (
                  <div className="miller-empty">{t('workspace.emptyDir')}</div>
                ) : (
                  leftDirs.map((entry) => {
                    const active = entry.path === selectedPath;
                    const staged = stagedPaths.includes(entry.path);
                    const mounted = isAddFolder && mountedSet.has(entry.path);
                    return (
                      <div key={entry.path} className={`miller-row-wrap ${active ? 'active' : ''}`}>
                        <button
                          type="button"
                          className={`miller-row ${active ? 'active' : ''}`}
                          onClick={() => void handleSelectLeftDir(entry.path)}
                          onDoubleClick={() => void handleOpenRightDir(entry.path)}
                        >
                          <Folder size={13} />
                          <span className="miller-row-name">{entry.name}</span>
                          <ChevronRight size={12} className="miller-row-arrow" />
                        </button>
                        {mounted ? (
                          <span className="miller-mounted-pill">
                            {t('workspace.mountedBadge')}
                          </span>
                        ) : (
                          <button
                            type="button"
                            className={`miller-stage-btn ${staged ? 'staged' : ''}`}
                            aria-label={`${t('workspace.stageFolder')} ${entry.name}`}
                            title={t('workspace.stageFolder')}
                            onClick={() => toggleStagePath(entry.path)}
                          >
                            {staged ? <Check size={12} /> : <Plus size={12} />}
                          </button>
                        )}
                      </div>
                    );
                  })
                )}
              </div>

              <div className="miller-col" aria-label="Selected directory contents">
                {rightEntries.length === 0 ? (
                  <div className="miller-empty">{t('workspace.emptyDir')}</div>
                ) : (
                  rightEntries.map((entry) => {
                    const staged = entry.is_dir && stagedPaths.includes(entry.path);
                    const mounted = entry.is_dir && isAddFolder && mountedSet.has(entry.path);
                    return (
                      <div key={entry.path} className="miller-row-wrap">
                        <button
                          type="button"
                          className={`miller-row ${entry.is_dir ? 'dir' : 'file'}`}
                          onClick={() => {
                            if (entry.is_dir) void handleOpenRightDir(entry.path);
                          }}
                          disabled={!entry.is_dir}
                        >
                          {entry.is_dir ? (
                            <Folder size={13} />
                          ) : (
                            <FileText size={13} className="miller-file-icon" />
                          )}
                          <span className="miller-row-name">
                            {entry.is_dir ? `${entry.name}/` : entry.name}
                          </span>
                          {entry.is_dir && <ChevronRight size={12} className="miller-row-arrow" />}
                        </button>
                        {entry.is_dir &&
                          (mounted ? (
                            <span className="miller-mounted-pill">
                              {t('workspace.mountedBadge')}
                            </span>
                          ) : (
                            <button
                              type="button"
                              className={`miller-stage-btn ${staged ? 'staged' : ''}`}
                              aria-label={`${t('workspace.stageFolder')} ${entry.name}`}
                              title={t('workspace.stageFolder')}
                              onClick={() => toggleStagePath(entry.path)}
                            >
                              {staged ? <Check size={12} /> : <Plus size={12} />}
                            </button>
                          ))}
                      </div>
                    );
                  })
                )}
              </div>
            </div>

            {stagedPaths.length > 0 && (
              <div className="miller-stage-strip" data-testid="miller-staged-folders">
                <span className="miller-recent-label">
                  {t('workspace.stagedFolders')} ({stagedPaths.length}):
                </span>
                {stagedPaths.map((p, idx) => (
                  <span key={p} className="miller-stage-chip" title={p}>
                    <Folder size={11} />
                    <span className="mono">{folderBasename(p)}</span>
                    {!isAddFolder && idx === 0 && (
                      <span className="ws-primary-pill">{t('workspace.primaryBadge')}</span>
                    )}
                    <button
                      type="button"
                      className="miller-recent-del"
                      aria-label={`${t('workspace.remove')} ${folderBasename(p)}`}
                      onClick={() => toggleStagePath(p)}
                    >
                      <X size={10} />
                    </button>
                  </span>
                ))}
              </div>
            )}

            {meta && (
              <div className="miller-meta-strip">
                {meta.git_branch && (
                  <span className="pill ok">
                    {t('workspace.metaBranch', { branch: meta.git_branch })}
                  </span>
                )}
                {meta.skills_count > 0 && (
                  <span className="pill">
                    {t('workspace.metaSkills', { count: meta.skills_count })}
                  </span>
                )}
                {meta.rules_count > 0 && (
                  <span className="pill">
                    {t('workspace.metaRules', { count: meta.rules_count })}
                  </span>
                )}
                {meta.detected_languages.map((lang) => (
                  <span key={lang} className="pill neutral">
                    {lang}
                  </span>
                ))}
              </div>
            )}

            {!isAddFolder && recentList.length > 0 && (
              <div className="miller-recent-strip">
                <span className="miller-recent-label">{t('workspace.recentWorkspaces')}:</span>
                {recentList.slice(0, 5).map((r) => (
                  <span key={r} className="miller-recent-chip">
                    <button
                      type="button"
                      className="miller-recent-btn"
                      title={r}
                      onClick={() => void loadDirectoryPair(r)}
                    >
                      {folderBasename(r)}
                    </button>
                    <button
                      type="button"
                      className="miller-recent-del"
                      aria-label={`${t('workspace.remove')} ${folderBasename(r)}`}
                      onClick={() => void handleRemoveRecent(r)}
                    >
                      <X size={10} />
                    </button>
                  </span>
                ))}
              </div>
            )}

            <footer className="miller-footer">
              <label className="miller-hidden-toggle">
                <input
                  type="checkbox"
                  checked={showHidden}
                  onChange={(e) => setShowHidden(e.target.checked)}
                />
                <span>{t('workspace.showHidden')}</span>
              </label>

              <div className="miller-footer-actions">
                <button type="button" className="btn ghost" onClick={onClose}>
                  {t('common.cancel')}
                </button>
                <button
                  type="button"
                  className="btn primary"
                  disabled={busy || effectiveTargets.length === 0}
                  onClick={() => void commitFolders(effectiveTargets)}
                  data-testid="miller-confirm-btn"
                >
                  {confirmLabel}
                </button>
              </div>
            </footer>
          </>
        )}

        {tab === 'worktree' && (
          <div className="miller-alt-body">
            <div className="miller-alt-list">
              {worktrees.map((wt) => (
                <div key={wt.path} className="miller-alt-row">
                  <div>
                    <div className="mono" style={{ fontWeight: 600 }}>
                      {wt.branch}
                    </div>
                    <div className="mono muted-sm">{wt.path}</div>
                  </div>
                  <button
                    type="button"
                    className="btn ghost sm"
                    disabled={busy || (isAddFolder && mountedSet.has(wt.path))}
                    onClick={() => void commitFolders([wt.path])}
                  >
                    {isAddFolder && mountedSet.has(wt.path)
                      ? t('workspace.mountedBadge')
                      : isAddFolder
                        ? t('workspace.addFolderConfirm')
                        : t('common.open')}
                  </button>
                </div>
              ))}
            </div>
            <form className="miller-alt-form" onSubmit={(e) => void handleCreateWorktree(e)}>
              <input
                type="text"
                className="text-input"
                placeholder="Branch name (e.g. feat/ui-v2)"
                value={wtBranch}
                onChange={(e) => setWtBranch(e.target.value)}
              />
              <input
                type="text"
                className="text-input"
                placeholder="Worktree folder name"
                value={wtDir}
                onChange={(e) => setWtDir(e.target.value)}
              />
              <button type="submit" className="btn primary sm" disabled={busy}>
                <FolderGit2 size={13} />
                {t('common.create')}
              </button>
            </form>
          </div>
        )}

        {tab === 'remote' && !isAddFolder && (
          <form className="miller-alt-body" onSubmit={(e) => void handleConnectRemote(e)}>
            <div className="miller-alt-form-grid">
              <input
                type="text"
                className="text-input"
                placeholder="Mount name (e.g. prod-docker)"
                value={execdName}
                onChange={(e) => setExecdName(e.target.value)}
              />
              <select
                aria-label="Remote execd mode"
                className="select-input"
                value={execdMode}
                onChange={(e) => setExecdMode(e.target.value as 'docker' | 'ssh' | 'local')}
              >
                <option value="docker">Docker container</option>
                <option value="ssh">SSH host</option>
                <option value="local">Local execd</option>
              </select>
              <input
                type="text"
                className="text-input"
                placeholder="Container ID or user@host"
                value={execdTarget}
                onChange={(e) => setExecdTarget(e.target.value)}
              />
              <input
                type="text"
                className="text-input mono"
                placeholder="Remote workspace path"
                value={execdWorkspace}
                onChange={(e) => setExecdWorkspace(e.target.value)}
              />
            </div>
            <div className="miller-footer-actions" style={{ marginTop: 12 }}>
              <button type="submit" className="btn primary sm" disabled={busy}>
                <Plug size={13} />
                {t('workspace.tabRemote')}
              </button>
            </div>
          </form>
        )}
      </div>
    </div>
  );
}
