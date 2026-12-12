import React, { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  ChevronRight,
  Copy,
  ExternalLink,
  Eye,
  FileCode2,
  Folder,
  FolderOpen,
  PanelLeft,
  RefreshCw,
  WrapText,
} from 'lucide-react';

import { MarkdownBody } from '@/components/MarkdownBody';
import type { HostViewContext, PluginUiSdk } from '@/host/PluginUiSdk';
import { useI18n } from '@/i18n/localeRuntime';
import { resolvePluginRoutes } from '@/plugins/pluginRoutesFallback';
import { PLUGIN_IDS } from '@/services/httpBase';

import type { DirectoryEntryDto } from '@/generated/DirectoryEntryDto';
import type { DirectoryListResponse } from '@/generated/DirectoryListResponse';
import type { FileContentResponse } from '@/generated/FileContentResponse';
import type { WorkspaceFileEntryDto } from '@/generated/WorkspaceFileEntryDto';
import type { WorkspaceInfoDto } from '@/generated/WorkspaceInfoDto';

export interface FilesExplorerTabProps {
  sdk?: PluginUiSdk;
  host: HostViewContext;
  params?: Record<string, unknown>;
  revision: number;
}

export function FilesExplorerTab({
  sdk,
  host,
  params,
  revision,
}: FilesExplorerTabProps): React.JSX.Element {
  const { t } = useI18n();
  const routes = useMemo(() => resolvePluginRoutes(PLUGIN_IDS.DEV_WORKSPACE, sdk), [sdk]);
  const [treeOpen, setTreeOpen] = useState(true);
  const [filter, setFilter] = useState('');
  const [rootPath, setRootPath] = useState<string>('');
  const [entries, setEntries] = useState<DirectoryEntryDto[]>([]);
  const [expandedDirs, setExpandedDirs] = useState<Record<string, DirectoryEntryDto[]>>({});
  const [searchResults, setSearchResults] = useState<WorkspaceFileEntryDto[] | null>(null);

  const [selectedPath, setSelectedPath] = useState<string | null>(null);
  const [highlightLine, setHighlightLine] = useState<number | null>(null);
  const [fileData, setFileData] = useState<FileContentResponse | null>(null);
  const [loadingFile, setLoadingFile] = useState(false);
  const [fileError, setFileError] = useState<string | null>(null);
  const [wrapLines, setWrapLines] = useState(false);
  const [renderMarkdown, setRenderMarkdown] = useState(true);
  const [copied, setCopied] = useState(false);

  const lineRef = useRef<HTMLDivElement | null>(null);

  const loadRoot = useCallback(async () => {
    try {
      const ws = await routes.fetch<WorkspaceInfoDto>('/workspace');
      setRootPath(ws.current_root);
      const listParams = new URLSearchParams({ path: ws.current_root });
      const listed = await routes.fetch<DirectoryListResponse>(
        `/fs/list?${listParams.toString()}`,
      );
      setEntries(listed.entries);
    } catch {
      // Optional when workspace plugin unavailable
    }
  }, [routes]);

  useEffect(() => {
    void loadRoot();
  }, [loadRoot]);

  const openFile = useCallback(
    async (relOrAbsPath: string, line?: number | null) => {
      setSelectedPath(relOrAbsPath);
      setHighlightLine(line ?? null);
      setLoadingFile(true);
      setFileError(null);
      try {
        const fileParams = new URLSearchParams({ path: relOrAbsPath });
        const res = await routes.fetch<FileContentResponse>(
          `/files/content?${fileParams.toString()}`,
        );
        setFileData(res);
      } catch (err) {
        setFileData(null);
        setFileError(String(err));
      } finally {
        setLoadingFile(false);
      }
    },
    [routes],
  );

  // Respond to timeline / diff deep-links
  useEffect(() => {
    const paramPath = typeof params?.path === 'string' ? params.path : null;
    const paramLine = typeof params?.line === 'number' ? params.line : null;
    if (paramPath) {
      void openFile(paramPath, paramLine);
    }
  }, [params?.path, params?.line, revision, openFile]);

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
    const timer = setTimeout(() => {
      const searchParams = new URLSearchParams({ q, limit: '40' });
      void routes
        .fetch<WorkspaceFileEntryDto[]>(`/files?${searchParams.toString()}`)
        .then(setSearchResults)
        .catch(() => setSearchResults([]));
    }, 150);
    return () => clearTimeout(timer);
  }, [filter, routes]);

  const toRelativePath = (absPath: string): string => {
    if (rootPath && absPath.startsWith(rootPath)) {
      const trimmed = absPath.slice(rootPath.length).replace(/^[\\/]+/, '');
      return trimmed || absPath;
    }
    return absPath;
  };

  const toggleDir = async (dirPath: string): Promise<void> => {
    if (expandedDirs[dirPath]) {
      setExpandedDirs((prev) => {
        const next = { ...prev };
        delete next[dirPath];
        return next;
      });
      return;
    }
    try {
      const dirParams = new URLSearchParams({ path: dirPath });
      const listed = await routes.fetch<DirectoryListResponse>(`/fs/list?${dirParams.toString()}`);
      setExpandedDirs((prev) => ({ ...prev, [dirPath]: listed.entries }));
    } catch {
      // Ignore unreadable dir
    }
  };

  const renderDirEntries = (list: DirectoryEntryDto[], depth: number): React.ReactNode =>
    list.map((entry) => {
      const rel = toRelativePath(entry.path);
      const isExpanded = Boolean(expandedDirs[entry.path]);
      const isSelected = selectedPath === rel || selectedPath === entry.path;
      return (
        <React.Fragment key={entry.path}>
          <button
            type="button"
            className={`file-tree-row ${isSelected ? 'active' : ''}`}
            style={{ paddingLeft: 10 + depth * 12 }}
            onClick={() => {
              if (entry.is_dir) {
                void toggleDir(entry.path);
              } else {
                void openFile(rel);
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
          {entry.is_dir && isExpanded && renderDirEntries(expandedDirs[entry.path] ?? [], depth + 1)}
        </React.Fragment>
      );
    });

  const handleCopyPath = async (): Promise<void> => {
    if (!selectedPath) return;
    try {
      await navigator.clipboard?.writeText(selectedPath);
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
        <span className="mono rightbar-path-label" title={selectedPath ?? rootPath}>
          {selectedPath ?? rootPath.split(/[\\/]/).pop() ?? t('rightbar.tab.files')}
        </span>
        <div className="rightbar-toolbar-actions">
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
          {selectedPath && window.agistackDesktop?.openPathInApp && (
            <button
              type="button"
              className="btn ghost icon-only"
              aria-label={t('workspace.openInApp')}
              title={t('workspace.openInApp')}
              onClick={() =>
                void window.agistackDesktop?.openPathInApp?.(
                  rootPath ? `${rootPath}/${selectedPath}` : selectedPath,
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
              void loadRoot();
              if (selectedPath) void openFile(selectedPath, highlightLine);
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
                    key={hit.path}
                    type="button"
                    className={`file-tree-row ${selectedPath === hit.path ? 'active' : ''}`}
                    onClick={() => void openFile(hit.path)}
                  >
                    <FileCode2 size={13} />
                    <span className="file-tree-name mono">{hit.path}</span>
                  </button>
                ))
              ) : (
                renderDirEntries(entries, 0)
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
              <MarkdownBody text={fileData.content} onOpenFile={host.onOpenFile} />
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
    </div>
  );
}
