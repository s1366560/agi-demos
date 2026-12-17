import { useWorkspacePorts } from '../ports';
import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  ChevronRight,
  Copy,
  ExternalLink,
  Eye,
  FileCode2,
  Folder,
  FolderOpen,
  FolderPlus,
  PanelLeft,
  RefreshCw,
  WrapText,
  X,
} from 'lucide-react';
import { useShallow } from 'zustand/react/shallow';

import { MarkdownBody } from '@agistack/ui-primitives';
import { MillerDirectoryModal } from '../workspace/MillerDirectoryModal';
import {
  folderBasename,
  getActiveWorkspaceFolders,
  normalizeWorkspaceInfo,
} from '../workspace/workspaceUtils';
import type { HostViewContext, PluginSlotProps, RightbarTabProps } from '@agistack/plugin-ui-sdk';
import { useI18n } from '@agistack/plugin-ui-sdk';
import { useWorkspaceStore } from '../activeWorkspace';

import type { DirectoryEntryDto } from '@agistack/dev-workspace-contracts/generated/DirectoryEntryDto';
import type { FileContentResponse } from '@agistack/dev-workspace-contracts/generated/FileContentResponse';
import type { WorkspaceFileEntryDto } from '@agistack/dev-workspace-contracts/generated/WorkspaceFileEntryDto';
import type { WorkspaceFolderDto } from '@agistack/dev-workspace-contracts/generated/WorkspaceFolderDto';

export interface FilesExplorerTabProps {
  host: Pick<HostViewContext, 'onNotify'>;
  sessionId?: string | null;
  navigateFile?: (path: string, line?: number, folderRoot?: string) => void;
  params?: Record<string, unknown>;
  revision: number;
}

function relativeToRoot(absPath: string, root: string): string {
  const normRoot = root.replace(/[\\/]+$/, '');
  if (normRoot && (absPath.startsWith(normRoot + '/') || absPath.startsWith(normRoot + '\\'))) {
    const trimmed = absPath.slice(normRoot.length).replace(/^[\\/]+/, '');
    return trimmed || absPath;
  }
  return absPath;
}

export function FilesExplorerTab({
  host,
  sessionId,
  navigateFile,
  params,
  revision,
}: FilesExplorerTabProps): React.JSX.Element {
  const { t } = useI18n();

  const { files: workspaceClient, openPathInApp } = useWorkspacePorts();
  const { routes } = workspaceClient;
  const [treeOpen, setTreeOpen] = useState(true);
  const [filter, setFilter] = useState('');
  const [rootEntriesByPath, setRootEntriesByPath] = useState<Record<string, DirectoryEntryDto[]>>(
    {},
  );
  const [expandedRoots, setExpandedRoots] = useState<Record<string, boolean>>({});
  const [expandedDirs, setExpandedDirs] = useState<Record<string, DirectoryEntryDto[]>>({});
  const [searchResults, setSearchResults] = useState<WorkspaceFileEntryDto[] | null>(null);
  const [addFolderOpen, setAddFolderOpen] = useState(false);

  const [selectedPath, setSelectedPath] = useState<string | null>(null);
  const [selectedFolderRoot, setSelectedFolderRoot] = useState<string | null>(null);
  const [highlightLine, setHighlightLine] = useState<number | null>(null);
  const [fileData, setFileData] = useState<FileContentResponse | null>(null);
  const [loadingFile, setLoadingFile] = useState(false);
  const [fileError, setFileError] = useState<string | null>(null);
  const [wrapLines, setWrapLines] = useState(false);
  const [renderMarkdown, setRenderMarkdown] = useState(true);
  const [copied, setCopied] = useState(false);

  const lineRef = useRef<HTMLDivElement | null>(null);
  const expandedRootsRef = useRef<Record<string, boolean>>({});
  expandedRootsRef.current = expandedRoots;

  const { workspaceInfo, setWorkspaceInfo } = useWorkspaceStore(
    useShallow((s) => ({
      workspaceInfo: s.workspaceInfo,
      setWorkspaceInfo: s.setWorkspaceInfo,
    })),
  );

  const normalizedWs = useMemo(
    () => (workspaceInfo ? normalizeWorkspaceInfo(workspaceInfo) : null),
    [workspaceInfo],
  );
  const folders = useMemo<WorkspaceFolderDto[]>(
    () => getActiveWorkspaceFolders(normalizedWs),
    [normalizedWs],
  );
  const isMultiFolder = folders.length > 1;
  const primaryRoot = normalizedWs?.current_root ?? folders[0]?.path ?? '';
  const folderSignature = JSON.stringify([
    normalizedWs?.workspace_id, normalizedWs?.revision, ...folders.map((f) => f.path),
  ]);

  const folderVersion = useRef(0);
  useEffect(() => { folderVersion.current++; }, [folderSignature]);
  const loadFolderEntries = useCallback(async (folderPath: string) => {
    try {
      const version = folderVersion.current;
      const listed = await workspaceClient.listDirectory(folderPath, false, folderPath, sessionId);
      if (version !== folderVersion.current) return;
      setRootEntriesByPath((prev) => ({ ...prev, [folderPath]: listed.entries }));
    } catch {
      // Optional when folder unreadable
    }
  }, [workspaceClient, sessionId]);

  const loadWorkspaceRoots = useCallback(async () => {
    try {
      let info = workspaceInfo;
      if (!info) {
        info = await workspaceClient.getWorkspaceInfo();
        setWorkspaceInfo(info);
      }
      const norm = normalizeWorkspaceInfo(info);
      const activeFolders = norm.folders;
      if (activeFolders.length === 0) return;

      const primary = activeFolders[0].path;
      const curExpanded = expandedRootsRef.current;
      const nextExpanded: Record<string, boolean> = {};
      for (const f of activeFolders) {
        nextExpanded[f.path] = curExpanded[f.path] ?? f.path === primary;
      }
      setExpandedRoots(nextExpanded);

      await Promise.all(
        activeFolders.map(async (f) => {
          if (nextExpanded[f.path]) {
            await loadFolderEntries(f.path);
          }
        }),
      );
    } catch {
      // Optional when workspace plugin unavailable
    }
  }, [workspaceInfo, setWorkspaceInfo, loadFolderEntries, workspaceClient]);

  useEffect(() => {
    void loadWorkspaceRoots();
  }, [folderSignature, loadWorkspaceRoots]);

  const requestId = useRef(0);
  useEffect(() => {
    requestId.current++;
    setFileData(null);
    setSelectedPath(null);
    setSelectedFolderRoot(null);
    setFileError(null);
    setLoadingFile(false);
    setExpandedDirs({});
    setRootEntriesByPath({});
    setSearchResults(null);
  }, [folderSignature]);

  const openFile = useCallback(
    async (relOrAbsPath: string, line?: number | null, folderRoot?: string | null) => {
      const ticket = ++requestId.current;
      setFileData(null);
      setSelectedPath(relOrAbsPath);
      setSelectedFolderRoot(folderRoot ?? null);
      setHighlightLine(line ?? null);
      setLoadingFile(true);
      setFileError(null);
      try {
        const res = await workspaceClient.readWorkspaceFileContent(
          relOrAbsPath,
          folderRoot ?? undefined, sessionId,
        );
        if (ticket !== requestId.current) return;
        setSelectedPath(res.path);
        setFileData(res);
        if (res.folder_root) {
          setSelectedFolderRoot(res.folder_root);
        }
      } catch (err) {
        if (ticket !== requestId.current) return;
        setFileData(null);
        setFileError(String(err));
      } finally {
        if (ticket === requestId.current) setLoadingFile(false);
      }
    },
    [workspaceClient, sessionId],
  );

  // Respond to timeline / diff / sidebar folder deep-links
  useEffect(() => {
    const paramPath = typeof params?.path === 'string' ? params.path : null;
    const paramLine = typeof params?.line === 'number' ? params.line : null;
    const paramFolderRoot = typeof params?.folderRoot === 'string' ? params.folderRoot : null;
    if (paramFolderRoot && !folders.some((folder) => folder.path === paramFolderRoot)) {
      if (workspaceInfo) setFileError(t('rightbar.files.unmounted'));
      return;
    }
    if (paramFolderRoot) {
      setTreeOpen(true);
      setExpandedRoots((prev) => ({ ...prev, [paramFolderRoot]: true }));
      void loadFolderEntries(paramFolderRoot);
    }
    if (paramPath) {
      void openFile(paramPath, paramLine, paramFolderRoot);
    }
  }, [params?.path, params?.line, params?.folderRoot, revision, openFile, loadFolderEntries, folderSignature]);

  useEffect(() => {
    if (highlightLine && typeof lineRef.current?.scrollIntoView === 'function') {
      lineRef.current.scrollIntoView({ block: 'center', behavior: 'smooth' });
    }
  }, [highlightLine, fileData?.path]);

  useEffect(() => {
    const q = filter.trim();
    if (!q) {
      setSearchResults(null);
      return;
    }
    let current = true;
    const timer = setTimeout(() => {
      const searchParams = new URLSearchParams({ q, limit: '40' });
      if (sessionId) searchParams.set('session_id', sessionId);
      void routes
        .fetch<WorkspaceFileEntryDto[]>(`/files?${searchParams.toString()}`)
        .then((hits) => { if (current) setSearchResults(hits); })
        .catch(() => { if (current) setSearchResults([]); });
    }, 150);
    return () => { current = false; clearTimeout(timer); };
  }, [filter, folderSignature, routes, sessionId]);

  const preview = (path: string, line?: number, root?: string) => {
    if (navigateFile) navigateFile(path, line, root);
    else void openFile(path, line, root);
  };

  const toggleRoot = async (folderPath: string): Promise<void> => {
    const currentlyOpen = Boolean(expandedRoots[folderPath]);
    setExpandedRoots((prev) => ({ ...prev, [folderPath]: !currentlyOpen }));
    if (!currentlyOpen && !rootEntriesByPath[folderPath]) {
      await loadFolderEntries(folderPath);
    }
  };

  const toggleDir = async (dirPath: string, folderRoot: string): Promise<void> => {
    const key = JSON.stringify([folderRoot, dirPath]);
    if (expandedDirs[key]) {
      setExpandedDirs((prev) => {
        const next = { ...prev };
        delete next[key];
        return next;
      });
      return;
    }
    try {
      const version = folderVersion.current;
      const listed = await workspaceClient.listDirectory(relativeToRoot(dirPath, folderRoot), false, folderRoot, sessionId);
      if (version !== folderVersion.current) return;
      setExpandedDirs((prev) => ({ ...prev, [key]: listed.entries }));
    } catch {
      // Ignore unreadable dir
    }
  };

  const handleRemoveFolder = async (folderPath: string): Promise<void> => {
    if (folders.length <= 1) return;
    try {
      const updated = await workspaceClient.removeWorkspaceFolder(folderPath, primaryRoot);
      setWorkspaceInfo(updated);
      host.onNotify(`Removed ${folderBasename(folderPath)} from workspace`);
    } catch (err) {
      host.onNotify(String(err));
    }
  };

  const renderDirEntries = (
    list: DirectoryEntryDto[],
    depth: number,
    folderRoot: string,
  ): React.ReactNode =>
    list.map((entry) => {
      const rel = relativeToRoot(entry.path, folderRoot);
      const key = JSON.stringify([folderRoot, entry.path]);
      const isExpanded = Boolean(expandedDirs[key]);
      const isSelected =
        (!selectedFolderRoot || selectedFolderRoot === folderRoot) &&
        (selectedPath === rel || selectedPath === entry.path);
      return (
        <React.Fragment key={entry.path}>
          <button
            type="button"
            className={`file-tree-row ${isSelected ? 'active' : ''}`}
            style={{ paddingLeft: 10 + depth * 12 }}
            onClick={() => {
              if (entry.is_dir) {
                void toggleDir(entry.path, folderRoot);
              } else {
                preview(rel, undefined, folderRoot);
              }
            }}
          >
            {entry.is_dir ? (
              <>
                <ChevronRight
                  size={12}
                  className={`tree-chevron ${isExpanded ? 'open' : ''}`}
                />
                {isExpanded ? <FolderOpen size={13} /> : <Folder size={13} />}
              </>
            ) : (
              <>
                <span style={{ width: 12 }} />
                <FileCode2 size={13} />
              </>
            )}
            <span className="file-tree-name">{entry.name}</span>
          </button>
          {entry.is_dir &&
            isExpanded &&
            renderDirEntries(expandedDirs[key] ?? [], depth + 1, folderRoot)}
        </React.Fragment>
      );
    });

  const resolvedFolderRoot = fileData?.folder_root ?? selectedFolderRoot ?? primaryRoot;
  const resolvedFolderName =
    fileData?.folder_name ?? (resolvedFolderRoot ? folderBasename(resolvedFolderRoot) : '');
  const toolbarPathLabel = selectedPath
    ? isMultiFolder && resolvedFolderName && !selectedPath.startsWith(`${resolvedFolderName}/`)
      ? `${resolvedFolderName} / ${selectedPath}`
      : selectedPath
    : primaryRoot
      ? folderBasename(primaryRoot)
      : t('rightbar.tab.files');

  const handleCopyPath = async (): Promise<void> => {
    if (!selectedPath) return;
    try {
      const path = isMultiFolder && resolvedFolderRoot
        ? `${resolvedFolderRoot}/${selectedPath}`
        : selectedPath;
      await navigator.clipboard?.writeText(path);
      setCopied(true);
      setTimeout(() => setCopied(false), 1500);
    } catch {
      // Clipboard unavailable
    }
  };

  const isMarkdown = fileData?.language === 'markdown';
  const lines = fileData ? fileData.content.split('\n') : [];

  return (
    <div className="files-explorer-tab" data-testid="rightbar-files-tab">
      <div className="rightbar-toolbar">
        <button
          type="button"
          className={`btn ghost icon-only ${treeOpen ? 'active-chrome' : ''}`}
          aria-label={t('rightbar.files.navigatorToggle')}
          title={t('rightbar.files.navigatorToggle')}
          onClick={() => setTreeOpen((v) => !v)}
        >
          <PanelLeft size={13} />
        </button>
        <span className="mono rightbar-path-label" title={selectedPath ?? primaryRoot}>
          {toolbarPathLabel}
        </span>
        <div className="rightbar-toolbar-actions">
          <button
            type="button"
            className="btn ghost icon-only"
            aria-label={t('workspace.addFolder')}
            title={t('workspace.addFolder')}
            data-testid="files-add-folder-btn"
            onClick={() => setAddFolderOpen(true)}
          >
            <FolderPlus size={13} />
          </button>
          {isMarkdown && (
            <button
              type="button"
              className={`btn ghost sm ${renderMarkdown ? 'active-chrome' : ''}`}
              onClick={() => setRenderMarkdown((v) => !v)}
            >
              <Eye size={12} />
              {t('rightbar.tab.preview')}
            </button>
          )}
          <button
            type="button"
            className={`btn ghost icon-only ${wrapLines ? 'active-chrome' : ''}`}
            aria-label={t('rightbar.preview.wrap')}
            title={t('rightbar.preview.wrap')}
            onClick={() => setWrapLines((v) => !v)}
          >
            <WrapText size={13} />
          </button>
          {selectedPath && (
            <button
              type="button"
              className="btn ghost icon-only"
              aria-label={t('workspace.copyPath')}
              title={copied ? t('common.copied') : t('workspace.copyPath')}
              onClick={() => void handleCopyPath()}
            >
              <Copy size={13} />
            </button>
          )}
          {fileData && selectedPath && openPathInApp && (
            <button
              type="button"
              className="btn ghost icon-only"
              aria-label={t('workspace.openInApp')}
              title={t('workspace.openInApp')}
              onClick={() =>
                void openPathInApp?.(
                  resolvedFolderRoot ? `${resolvedFolderRoot}/${selectedPath}` : selectedPath,
                )
              }
            >
              <ExternalLink size={13} />
            </button>
          )}
          <button
            type="button"
            className="btn ghost icon-only"
            aria-label={t('common.refresh')}
            onClick={() => {
              void loadWorkspaceRoots();
              if (selectedPath) void openFile(selectedPath, highlightLine, selectedFolderRoot);
            }}
          >
            <RefreshCw size={13} />
          </button>
        </div>
      </div>

      <div className="files-explorer-split">
        {treeOpen && (
          <div className="files-tree-pane">
            <div className="files-tree-filter">
              <input
                type="text"
                className="text-input"
                aria-label={t('rightbar.files.filterPlaceholder')}
                placeholder={t('rightbar.files.filterPlaceholder')}
                value={filter}
                onChange={(e) => setFilter(e.target.value)}
              />
            </div>
            <div className="files-tree-scroll">
              {searchResults ? (
                searchResults.map((hit) => (
                  <button
                    key={`${hit.folder_root ?? ''}::${hit.path}`}
                    type="button"
                    className={`file-tree-row ${
                      selectedPath === hit.path &&
                      (!hit.folder_root || selectedFolderRoot === hit.folder_root)
                        ? 'active'
                        : ''
                    }`}
                    onClick={() => preview(hit.path, undefined, hit.folder_root ?? undefined)}
                  >
                    <FileCode2 size={13} />
                    <span className="file-tree-name mono">{hit.path}</span>
                    {isMultiFolder && hit.folder_name && (
                      <span className="ws-mini-tag">{hit.folder_name}</span>
                    )}
                  </button>
                ))
              ) : isMultiFolder ? (
                folders.map((folder) => {
                  const isOpen = Boolean(expandedRoots[folder.path]);
                  const rootEntries = rootEntriesByPath[folder.path] ?? [];
                  return (
                    <div
                      key={folder.path}
                      className="file-tree-root-section"
                      data-testid={`files-root-${folder.name}`}
                    >
                      <div className="file-tree-root-head">
                        <button
                          type="button"
                          className="file-tree-root-toggle"
                          title={folder.path}
                          onClick={() => void toggleRoot(folder.path)}
                        >
                          <ChevronRight
                            size={11}
                            className={`tree-chevron ${isOpen ? 'open' : ''}`}
                          />
                          {isOpen ? <FolderOpen size={12} /> : <Folder size={12} />}
                          <span className="file-tree-root-name">{folder.name}</span>
                          {folder.is_primary && (
                            <span className="ws-primary-pill">{t('workspace.primaryBadge')}</span>
                          )}
                        </button>
                        <button
                          type="button"
                          className="file-tree-root-unlink"
                          aria-label={`${t('workspace.removeFolder')}: ${folder.name}`}
                          title={t('workspace.removeFolder')}
                          onClick={() => void handleRemoveFolder(folder.path)}
                        >
                          <X size={10} />
                        </button>
                      </div>
                      {isOpen && renderDirEntries(rootEntries, 1, folder.path)}
                    </div>
                  );
                })
              ) : (
                renderDirEntries(rootEntriesByPath[primaryRoot] ?? [], 0, primaryRoot)
              )}
            </div>
          </div>
        )}

        <div className="files-preview-pane">
          {loadingFile ? (
            <div className="rightbar-empty">{t('common.loading')}</div>
          ) : fileError ? (
            <div className="rightbar-empty">
              <span className="pill err">{fileError}</span>
            </div>
          ) : !fileData ? (
            <div className="rightbar-empty">{t('rightbar.files.empty')}</div>
          ) : fileData.is_binary ? (
            <div className="rightbar-empty">
              {t('rightbar.preview.binary', { size: fileData.size_bytes })}
            </div>
          ) : isMarkdown && renderMarkdown ? (
            <div className="files-markdown-preview">
              <MarkdownBody text={fileData.content} onOpenFile={(path, line) => preview(path, line, resolvedFolderRoot ?? undefined)} />
            </div>
          ) : (
            <div className={`code-preview-scroll ${wrapLines ? 'wrap' : ''}`}>
              {fileData.truncated && (
                <div className="code-preview-banner">
                  {t('rightbar.preview.truncated', { size: fileData.size_bytes })}
                </div>
              )}
              <div className="code-lines" role="region" aria-label={fileData.path}>
                {lines.map((text, idx) => {
                  const lineNo = idx + 1;
                  const isTarget = highlightLine === lineNo;
                  return (
                    <div
                      key={lineNo}
                      ref={isTarget ? lineRef : undefined}
                      className={`code-line-row ${isTarget ? 'highlighted' : ''}`}
                    >
                      <span className="code-line-num">{lineNo}</span>
                      <span className="code-line-text">{text || ' '}</span>
                    </div>
                  );
                })}
              </div>
            </div>
          )}
        </div>
      </div>

      <MillerDirectoryModal
        open={addFolderOpen}
        mode="add-folder"
        initialPath={primaryRoot}
        targetWorkspaceRoot={primaryRoot}
        mountedFolders={folders.map((f) => f.path)}
        recentWorkspaces={normalizedWs?.recent_workspaces ?? []}
        onClose={() => setAddFolderOpen(false)}
        onWorkspaceUpdated={(info) => {
          setWorkspaceInfo(info);
          host.onNotify(t('workspace.foldersCount', { count: info.folders.length }));
        }}
        onNotify={host.onNotify}
      />
    </div>
  );
}

export function FilesTabSlot({ sdk, props, sessionId }: PluginSlotProps<RightbarTabProps>) {
  useEffect(() => {
    if (!props.params?.path) props.update({contentId: 'guide'});
  }, [props.params?.path, props.update]);
  return <FilesExplorerTab host={{ onNotify: sdk.ui.notify }} sessionId={sessionId}
    params={props.params} revision={props.revision}
    navigateFile={(path, line, folderRoot) => {
      void sdk.commands.execute('workspace.openFile', { path, line, folderRoot })
        .catch(error => sdk.ui.notify(String(error)));
    }} />;
}
