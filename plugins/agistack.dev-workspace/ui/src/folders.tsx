import { useEffect, useMemo, useState } from 'react';
import { Folder, X } from 'lucide-react';
import type { PluginUiSdk } from '@agistack/plugin-ui-sdk';
import { folderBasename } from './workspaceUtils';
import './folders.css';

export { WorkspaceFoldersTray } from './WorkspaceFoldersTray';

type Translate = PluginUiSdk['ui']['translate'];

export function useFolderSelection({
  open, isAddFolder, selectedPath, mountedFolders, translate: t,
}: {
  open: boolean;
  isAddFolder: boolean;
  selectedPath: string;
  mountedFolders?: string[];
  translate: Translate;
}) {
  const [stagedPaths, setStagedPaths] = useState<string[]>([]);
  const mountedSet = useMemo(() => new Set(mountedFolders ?? []), [mountedFolders]);
  useEffect(() => {
    if (open) setStagedPaths([]);
  }, [open, isAddFolder]);

  const toggleStagePath = (dirPath: string): void => {
    const clean = dirPath.trim();
    if (!clean) return;
    if (isAddFolder && mountedSet.has(clean)) return;
    setStagedPaths((prev) =>
      prev.includes(clean) ? prev.filter((item) => item !== clean) : [...prev, clean],
    );
  };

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

  return {
    mountedSet, stagedPaths, toggleStagePath, effectiveTargets,
    selectedIsStaged, selectedIsMounted, modalTitle, confirmLabel,
  };
}

export function WorkspaceStagedFolders({
  paths, add, onRemove, translate: t,
}: {
  paths: string[];
  add: boolean;
  onRemove: (path: string) => void;
  translate: Translate;
}) {
  if (!paths.length) return null;
  return (
    <div className="miller-stage-strip" data-testid="miller-staged-folders">
      <span className="miller-recent-label">
        {t('workspace.stagedFolders')} ({paths.length}):
      </span>
      {paths.map((p, idx) => (
        <span key={p} className="miller-stage-chip" title={p}>
          <Folder size={11} />
          <span className="mono">{folderBasename(p)}</span>
          {!add && idx === 0 && (
            <span className="ws-primary-pill">{t('workspace.primaryBadge')}</span>
          )}
          <button
            type="button"
            className="miller-recent-del"
            aria-label={`${t('workspace.remove')} ${folderBasename(p)}`}
            onClick={() => onRemove(p)}
          >
            <X size={10} />
          </button>
        </span>
      ))}
    </div>
  );
}
