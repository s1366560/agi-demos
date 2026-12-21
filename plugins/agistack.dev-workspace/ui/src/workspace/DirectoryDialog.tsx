import { useFeedbackCopy } from '../feedback';
import { useWorkspacePorts } from '../ports';
import React, { useCallback, useEffect, useRef, useState } from 'react';
import {
  Check,
  ChevronRight,
  FileText,
  Folder,
  FolderGit2,
  FolderPlus,
  HardDrive,
  Pencil,
  Plus,
  X,
} from 'lucide-react';

import {
  buildBreadcrumbs,
  directoryRequest,
  folderBasename,
  formatShortPath,
} from './workspaceUtils';
import { useI18n } from '@agistack/plugin-ui-sdk';

import { WorkspaceWorktrees } from '../WorkspaceWorktrees';
import type { DirectoryListResponse } from '@agistack/dev-workspace-contracts/generated/DirectoryListResponse';
import { useWorkspaceStore } from '../activeWorkspace';
import { commitWorkspaceSelection } from '../selection';
import { useFolderSelection, WorkspaceStagedFolders } from '../folders';
import type { MillerDirectoryModalProps } from './MillerDirectoryModal';

type ModalTab = 'local' | 'worktree';

export function DirectoryDialog({
  open,
  mode = 'workspace',
  initialPath,
  targetWorkspaceRoot,
  mountedFolders,
  existingOnly,
  recentWorkspaces,
  onClose,
  onPick,
  onSwitched,
  onWorkspaceUpdated,
}: MillerDirectoryModalProps): React.JSX.Element | null {
  const scope = useWorkspaceStore((s) => s.workspaceInfo);
  const { files: workspaceClient } = useWorkspacePorts();
  const { t } = useI18n();
  const copy = useFeedbackCopy();
  const [revision] = useState(scope?.revision);
  const isAddFolder = mode === 'add-folder' || !!onPick;
  const [tab, setTab] = useState<ModalTab>('local');
  const [showHidden, setShowHidden] = useState(false);
  const [leftCol, setLeftCol] = useState<DirectoryListResponse | null>(null);
  const [rightCol, setRightCol] = useState<DirectoryListResponse | null>(null);
  const [selectedPath, setSelectedPath] = useState<string>(initialPath ?? '');
  const [editingPath, setEditingPath] = useState(false);
  const [pathDraft, setPathDraft] = useState('');
  const [creatingDir, setCreatingDir] = useState(false);
  const [newDirName, setNewDirName] = useState('');
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [recentList, setRecentList] = useState<string[]>(recentWorkspaces);

  const {
    mountedSet, stagedPaths, toggleStagePath, effectiveTargets,
    selectedIsStaged, selectedIsMounted, modalTitle, confirmLabel,
  } = useFolderSelection({ open, isAddFolder, selectedPath, mountedFolders, translate: t });

  useEffect(() => {
    setRecentList(recentWorkspaces);
  }, [recentWorkspaces]);

  useEffect(() => {
    if (open) {
      setTab('local');
      setError(null);
      setEditingPath(false);
      setCreatingDir(false);
    }
  }, [open, mode]);

  const listing = useRef(0);
  const loadDirectoryPair = useCallback(
    async (targetPath?: string) => {
      const version = ++listing.current;
      setError(null);
      try {
        const current = await workspaceClient.listDirectory(targetPath, showHidden);
        if (version !== listing.current) return;
        setRightCol(current);
        setSelectedPath(current.path);
        setPathDraft(current.path);
        if (current.parent_path) {
          const parent = await workspaceClient.listDirectory(current.parent_path, showHidden).catch(() => current);
          if (version === listing.current) setLeftCol(parent);
        } else {
          setLeftCol(current);
        }
      } catch {
        if (version === listing.current) setError(copy.folder);
      }
    },
    [showHidden, workspaceClient, copy],
  );

  useEffect(() => {
    if (!open) return;
    if (tab === 'local') {
      void loadDirectoryPair(initialPath || targetWorkspaceRoot || undefined);
    }
    return () => { listing.current++; };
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

  const handleSelectLeftDir = async (dirPath: string): Promise<void> => {
    setError(null);
    const version = ++listing.current;
    setSelectedPath(dirPath);
    setPathDraft(dirPath);
    try {
      const listed = await workspaceClient.listDirectory(dirPath, showHidden);
      if (version === listing.current) setRightCol(listed);
    } catch {
      if (version === listing.current) setError(copy.folder);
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
      const res = await workspaceClient.routes.fetch<{ path: string }>(
        '/fs/mkdir',
        {
          method: 'POST',
          body: JSON.stringify(directoryRequest(scope, rightCol.path, trimmed)),
        },
      );
      setNewDirName('');
      setCreatingDir(false);
      await loadDirectoryPair(res.path);
    } catch {
      setError(copy.directory);
    }
  };

  const commitFolders = async (paths: string[]): Promise<void> => {
    setBusy(true);
    setError(null);
    try {
      if (onPick) {
        const picked = [...new Set([...stagedPaths, ...paths])].filter(path => !mountedSet.has(path));
        if (!picked.length) return;
        onPick(picked);
        onClose();
        return;
      }
      const result = await commitWorkspaceSelection(workspaceClient, paths, isAddFolder
        ? { mode: 'add-folder', revision, root: targetWorkspaceRoot, mounted: mountedSet }
        : { mode: 'workspace', revision },
      );
      if (!result) return;
      if (result.switched) onSwitched?.(result.switched);
      onWorkspaceUpdated?.(result.info);
      onClose();
    } catch {
      setError(copy.check);
    } finally {
      setBusy(false);
    }
  };

  const handleRemoveRecent = async (path: string): Promise<void> => {
    try {
      const res = await workspaceClient.removeRecent(path);
      setRecentList(res.recent_workspaces);
    } catch {
      setError(copy.recent);
    }
  };

  const homePath = rightCol?.home_path ?? null;
  const crumbs = buildBreadcrumbs(selectedPath, homePath);
  const leftDirs = (leftCol?.entries ?? []).filter((e) => e.is_dir);
  const rightEntries = rightCol?.entries ?? [];
  const meta = rightCol?.metadata;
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

        {error && <div className="miller-error" role="alert">{error}</div>}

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
                {!onPick && <button
                  type="button"
                  className="btn ghost sm"
                  onClick={() => setCreatingDir((v) => !v)}
                >
                  <FolderPlus size={13} />
                  {t('workspace.newFolder')}
                </button>}
              </div>
            </div>

            {!onPick && creatingDir && (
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
                      {t('workspace.folderCount', { count: leftDirs.length })}
                    </span>
                  </div>
                )}
                {leftDirs.length === 0 ? (
                  <div className="miller-empty">{t('workspace.noSubfolders')}</div>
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

            <WorkspaceStagedFolders
              paths={stagedPaths}
              add={isAddFolder}
              translate={t}
              onRemove={toggleStagePath}
            />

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

            {mode === 'workspace' && recentList.length > 0 && (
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
                    {!onPick && <button
                      type="button"
                      className="miller-recent-del"
                      aria-label={`${t('workspace.remove')} ${folderBasename(r)}`}
                      onClick={() => void handleRemoveRecent(r)}
                    >
                      <X size={10} />
                    </button>}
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
            <WorkspaceWorktrees existingOnly={!!onPick || existingOnly} targetWorkspaceRoot={targetWorkspaceRoot} revision={revision}
              busy={busy} mounted={isAddFolder ? mountedSet : undefined}
              onOpen={path => commitFolders([path])} />
          </div>
        )}
      </div>
    </div>
  );
}
