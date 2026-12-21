import { useFeedbackCopy } from '../feedback';
import { lazy, Suspense, useLayoutEffect, useId, useRef, useState } from 'react';
import { ArrowDown, ArrowUp, Folder, FolderGit2, FolderOpen, FolderPlus, Star, X } from 'lucide-react';
import { useI18n } from '@agistack/plugin-ui-sdk';
import type { WorkspaceProfileDto } from '@agistack/dev-workspace-contracts/generated/WorkspaceProfileDto';
import { useWorkspaceStore } from '../activeWorkspace';
import { useWorkspacePorts } from '../ports';
import { folderBasename } from './workspaceUtils';

const FolderPicker = lazy(() =>
  import('./MillerDirectoryModal').then(mod => ({ default: mod.MillerDirectoryModal })),
);

interface WorkspaceEditorProps {
  profile: WorkspaceProfileDto;
  revision?: number;
  onClose: () => void;
}

export function WorkspaceEditor({ profile, revision, onClose }: WorkspaceEditorProps) {
  const { t } = useI18n();
  const copy = useFeedbackCopy();
  const { files, pickWorkspace, pickWorkspaceFolders } = useWorkspacePorts();
  const workspace = useWorkspaceStore(s => s.workspaceInfo);
  const [name, setName] = useState(profile.name);
  const [folders, setFolders] = useState(profile.folders);
  const [browsing, setBrowsing] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const dialog = useRef<HTMLDialogElement>(null);
  const nameInput = useRef<HTMLInputElement>(null);
  const titleId = useId();
  const canPick = Boolean(pickWorkspaceFolders || pickWorkspace);
  const stale = revision != null && workspace?.revision != null && workspace.revision !== revision;

  const changed = name.trim() !== profile.name || folders.length !== profile.folders.length ||
    folders.some((folder, i) => folder.path !== profile.folders[i].path);
  const canSave = !busy && !browsing && !stale && folders.length > 0 && changed;

  useLayoutEffect(() => {
    const element = dialog.current!;
    if (element.showModal) element.showModal();
    else element.open = true;
    nameInput.current?.focus();
    return () => element.close?.();
  }, []);

  const append = (paths: string[]) => {
    setFolders(current => {
      const unique = new Set(paths);
      for (const folder of current) unique.delete(folder.path);
      const additions = [...unique].filter(Boolean).map(path => ({
        path, name: folderBasename(path), is_primary: false,
      }));
      return [...current, ...additions];
    });
  };

  const addFolders = async () => {
    if (busy) return;
    if (!canPick) {
      setBrowsing(true);
      return;
    }
    setBusy(true);
    setError('');
    try {
      if (pickWorkspaceFolders) append(await pickWorkspaceFolders());
      else {
        const path = await pickWorkspace?.();
        if (path) append([path]);
      }
    } catch {
      setError(copy.folder);
    } finally {
      setBusy(false);
    }
  };

  const move = (from: number, to: number) => {
    const next = folders.slice();
    next.splice(to, 0, ...next.splice(from, 1));
    setFolders(next);
  };

  const save = async () => {
    if (!canSave) return;
    setBusy(true);
    setError('');
    try {
      const updated = await files.updateWorkspaceFolders({
        workspace_root: profile.primary_root,
        ...(revision != null && { revision }),
        // An omitted name follows a changed primary unless the user previously named the workspace.
        ...(name.trim() !== profile.name && { name: name.trim() }),
        folders: folders.map(folder => folder.path),
      });
      useWorkspaceStore.getState().setWorkspaceInfo(updated);
      onClose();
    } catch {
      setError(copy.check);
      setBusy(false);
    }
  };

  const cancel = () => {
    if (browsing) setBrowsing(false);
    else if (!busy) onClose();
  };

  return (
    <dialog ref={dialog} className="ws-editor" aria-labelledby={titleId} data-testid="workspace-editor"
      onCancel={e => { e.preventDefault(); cancel(); }}
      onKeyDown={e => {
        if (e.key !== 'Escape') return;
        e.preventDefault();
        e.stopPropagation();
        cancel();
      }}>
      <form inert={browsing} onSubmit={e => { e.preventDefault(); void save(); }}>
        <header>
          <h2 id={titleId}>{t('workspace.edit')}</h2>
          <button className="ws-icon" type="button" disabled={busy} aria-label={t('common.close')} onClick={cancel}>
            <X size={17} />
          </button>
        </header>
        <label className="ws-editor-name">
          {t('workspace.name')}
          <input className="text-input" value={name} ref={nameInput} disabled={busy}
            data-testid="workspace-name-input" placeholder={folders[0]?.name}
            onChange={e => setName(e.currentTarget.value)} />
        </label>
        <div className="ws-editor-heading">
          <span>{t('workspace.folders')} <span className="ws-editor-total">{folders.length}</span></span>
          <button className="btn ghost" type="button" data-testid="workspace-add-folders"
            disabled={busy} onClick={() => void addFolders()}>
            <FolderPlus size={15} />{t('workspace.addFolderConfirm')}
          </button>
          {canPick && <button type="button" className="ws-icon" data-testid="ws-browse-folders"
            disabled={busy} title={t('workspace.browseFolders')} aria-label={t('workspace.browseFolders')}
            onClick={() => setBrowsing(true)}>
            <FolderOpen size={16} />
          </button>}
        </div>
        <ol className="ws-editor-list">
          {folders.map((folder, i) => (
            <li key={folder.path}>
              {folder.git_branch ? <FolderGit2 size={17} /> : <Folder size={17} />}
              <div className="ws-editor-folder" title={folder.path}>
                <div>
                  <span>{folder.name}</span>
                  {i === 0 && <span className="ws-primary-pill">{t('workspace.primaryBadge')}</span>}
                </div>
                <small dir="rtl"><bdi dir="ltr">{folder.path}</bdi></small>
              </div>
              {i > 0 && <button type="button" className="ws-icon" disabled={busy}
                aria-label={t('workspace.setPrimary') + ' ' + folder.name}
                title={t('workspace.setPrimary')} onClick={() => move(i, 0)}>
                <Star size={14} />
              </button>}
              <button type="button" className="ws-icon" disabled={busy || i === 0}
                aria-label={t('workspace.moveUp') + ' ' + folder.name}
                title={t('workspace.moveUp')} onClick={() => move(i, i - 1)}>
                <ArrowUp size={15} />
              </button>
              <button type="button" className="ws-icon" disabled={busy || i === folders.length - 1}
                aria-label={t('workspace.moveDown') + ' ' + folder.name}
                title={t('workspace.moveDown')} onClick={() => move(i, i + 1)}>
                <ArrowDown size={15} />
              </button>
              <button type="button" className="ws-icon ws-editor-remove" disabled={busy || folders.length === 1}
                aria-label={t('workspace.removeFolder') + ' ' + folder.name}
                title={folders.length === 1 ? t('workspace.cannotRemoveLast') : t('workspace.removeFolder')}
                onClick={() => setFolders(folders.filter(row => row !== folder))}>
                <X size={15} />
              </button>
            </li>
          ))}
        </ol>
        <p className="ws-editor-hint">{t('workspace.editHint')}</p>
        {(error || stale) && <p role="alert">{stale ? t('workspace.changed') : error}</p>}
        <footer>
          <button type="button" className="btn ghost" disabled={busy} onClick={cancel}>{t('common.cancel')}</button>
          <button type="submit" className="btn primary" data-testid="workspace-save"
            disabled={!canSave}>{t('workspace.save')}</button>
        </footer>
      </form>
      {browsing && <Suspense fallback={null}>
        <FolderPicker open existingOnly mode="add-folder" targetWorkspaceRoot={profile.primary_root}
          initialPath={profile.primary_root} mountedFolders={folders.map(folder => folder.path)}
          recentWorkspaces={workspace?.recent_workspaces ?? []} onPick={append}
          onClose={() => setBrowsing(false)} />
      </Suspense>}
    </dialog>
  );
}
