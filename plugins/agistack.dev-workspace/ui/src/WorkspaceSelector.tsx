import { useEffect, useLayoutEffect, useRef, useState } from 'react';
import { Check, ChevronDown, CopyPlus, Folder, FolderPlus, GitBranch, GitFork, Layers, Star, X } from 'lucide-react';
import { useI18n } from '@agistack/plugin-ui-sdk';
import type { SessionSummaryDto } from '@agistack/plugin-contracts/generated/SessionSummaryDto';
import type { WorkspaceProfileDto } from '@agistack/dev-workspace-contracts/generated/WorkspaceProfileDto';
import { useWorkspaceRuntime } from './WorkspaceProvider';
import { useWorkspaceStore } from './activeWorkspace';
import { folderBasename } from './workspaceUtils';
import { draftFolder, draftWorkspace, type WorkspaceDraft } from './environment';
import { GitTarget } from './GitTarget';
import { MillerDirectoryModal } from './workspace/MillerDirectoryModal';
import './styles/environment.css';

export interface WorkspaceSelectorProps {
  value: WorkspaceDraft | null;
  onChange(value: WorkspaceDraft): void;
  session: SessionSummaryDto | null;
  disabled: boolean;
  onCopy(value: WorkspaceDraft): void;
}

export default function WorkspaceSelector({value, onChange, session, disabled, onCopy}: WorkspaceSelectorProps) {
  const { t } = useI18n();
  const runtime = useWorkspaceRuntime();
  const info = useWorkspaceStore(s => s.workspaceInfo);
  const [open, setOpen] = useState<'workspace'|'folders'|'git'|'tree'>();
  const [add, setAdd] = useState(false);
  const [query, setQuery] = useState('');
  const bar = useRef<HTMLDivElement>(null);
  const panel = useRef<HTMLDivElement>(null);
  const last = useRef<HTMLButtonElement>(null);
  const fixed = !!session;
  const legacy = () => {
    const path = session?.workspace_root;
    if (!path) return draftWorkspace(info);
    const owner = info?.workspaces.find(w=>w.primary_root === path) ??
      info?.workspaces.find(w=>w.folders.some(f=>f.path === path));
    const folder = owner?.folders.find(f=>f.path === path);
    return { workspace_id:owner?.workspace_id ?? '', revision:info?.revision ?? 0,
      folders:[draftFolder(folder ?? {name:folderBasename(path),path,is_primary:true})] };
  };
  const draft = session?.workspace_binding ?? (fixed ? legacy() : value);
  const profile = info?.workspaces.find(w => w.workspace_id === draft?.workspace_id);
  const selected = draft?.folders ?? [];
  const first = selected[0];
  const label = profile?.name ?? folderBasename(first?.source_root ?? session?.workspace_root ?? info?.current_root ?? '');
  const git = selected.filter(f => f.branch || f.head || ('mode' in f && f.mode));
  const search = query.trim().toLowerCase();
  const stale = !!draft && !fixed && draft.revision !== info?.revision;
  const close = () => { setOpen(undefined); last.current?.focus(); };

  useEffect(() => { if (disabled) setOpen(undefined); }, [disabled]);
  useLayoutEffect(() => {
    const el = panel.current;
    if (!open || !el) return;
    setQuery('');
    const fit = () => {
      const box = bar.current!.getBoundingClientRect();
      const above = box.top > window.innerHeight - box.bottom || box.top > 300;
      el.style.maxHeight = Math.max(150, (above ? box.top : window.innerHeight - box.bottom) - 16) + 'px';
      el.style.left = Math.max(8, Math.min(box.left, window.innerWidth - el.offsetWidth - 8)) + 'px';
      el.style.top = (above ? Math.max(8,box.top - el.offsetHeight - 6) : box.bottom + 6) + 'px';
    };
    const outside = (e: Event) => { if (!bar.current?.contains(e.target as Node)) setOpen(undefined); };
    fit();
    el.querySelector<HTMLElement>('input[type="search"],button')?.focus({preventScroll:true});
    const observer = typeof ResizeObserver === 'undefined' ? null : new ResizeObserver(fit);
    observer?.observe(el);
    window.addEventListener('resize',fit);
    document.addEventListener('pointerdown',outside);
    document.addEventListener('focusin',outside);
    return () => {
      observer?.disconnect();
      window.removeEventListener('resize',fit);
      document.removeEventListener('pointerdown',outside);
      document.removeEventListener('focusin',outside);
    };
  }, [open]);

  const trigger = (kind: NonNullable<typeof open>, text:string, Icon:typeof Folder) =>
    <button type="button" className="ws-env-trigger" disabled={disabled}
      data-testid={'environment-' + kind} aria-expanded={kind === open} title={text}
      onClick={e => {last.current = e.currentTarget; setOpen(kind === open ? undefined : kind);}}>
      <Icon size={14}/><span>{text}</span><ChevronDown size={12}/>
    </button>;

  const switchProfile = (next: WorkspaceProfileDto) => {
    const nextDraft = draftWorkspace(info,next.primary_root);
    if (nextDraft) onChange(nextDraft);
    close();
  };
  const pending = selected.filter(f => 'mode' in f && f.mode).length;
  const single = git.length === 1 ? git[0] : null;
  const pendingLabel = t(pending === 1 ? 'workspace.onePending' : 'workspace.pendingCount',{count:pending});
  const canCopy = !!draft?.workspace_id && profile && selected.every(f => profile.folders.some(p => p.path === f.source_root));
  return <div ref={bar} className="ws-environment" data-testid="workspace-environment">
    {trigger('workspace',label,Folder)}
    {trigger('folders',t('workspace.foldersCount',{count:selected.length}),Layers)}
    {!!git.length && trigger('git',git.length === 1 ? git[0].branch || git[0].head?.slice(0,7) ||
      t('workspace.newBranch') : t('workspace.gitTargets'),GitBranch)}
    {single && trigger('tree','mode' in single && single.mode ? t('workspace.pendingTree') :
      single.path === single.source_root ? t('workspace.currentFolder') : folderBasename(single.path),GitFork)}
    {pending > 0 && !single && <span className="ws-env-count">{pendingLabel}</span>}
    {stale && <button className="btn ghost sm" type="button" onClick={() => setOpen('workspace')}>
      {t('workspace.refreshSelection')}</button>}
    {open && <div className="ws-env-panel" role="dialog" aria-label={t('workspace.environment')}
      ref={panel} onKeyDown={e=>{if(e.key === 'Escape'){e.stopPropagation(); close();}}}>
      <div className="ws-env-heading">
        <strong>{fixed ? (!session.workspace_root && !session.workspace_binding ? t('workspace.followingWorkspace') :
          t('workspace.sessionEnvironment')) : t('workspace.environment')}</strong>
        {!fixed && profile && <button className="btn ghost sm" type="button" disabled={stale}
          onClick={() => {setOpen(undefined); setAdd(true);}}>
          <FolderPlus size={14}/>{t('workspace.addFolder')}</button>}
        <button className="btn ghost icon-only" type="button" aria-label={t('common.close')} onClick={close}><X size={15}/></button>
      </div>
      {!fixed && <input className="text-input" type="search" value={query}
        placeholder={t('workspace.searchTargets')} aria-label={t('workspace.searchTargets')}
        onChange={e=>setQuery(e.target.value)}/>}
      <div className="ws-env-list">
        {fixed ? selected.map((f,i) => <div className="ws-env-item" key={f.path}>
          <strong>{folderBasename(f.source_root)}</strong>
          {!i && <span className="ws-primary-pill">{t('workspace.primaryBadge')}</span>}
          <span>{f.branch ?? f.head?.slice(0,7) ?? t('workspace.plainFolder')}</span><small title={f.path}>{f.path}</small>
        </div>) : open === 'workspace' || stale ? info?.workspaces.filter(w =>
          (w.name + ' ' + w.primary_root).toLowerCase().includes(search)).map(w =>
          <button key={w.primary_root} type="button" className="ws-env-item" title={w.primary_root}
            onClick={()=>switchProfile(w)}>
            <Folder size={15}/><strong>{w.name}</strong>
            {w === profile && <Check size={15}/>}
            <small>{w.primary_root}</small>
          </button>) : draft && profile?.folders.map(f=>{
            const row = selected.find(item=>item.source_root === f.path);
            const primary = !!row && row === first;
            const other = selected.filter(item=>item !== row);
            const isGit = !!(f.git_branch || row?.head || row?.branch);
            if (search && !(isGit && row) && !(f.path+' '+f.name).toLowerCase().includes(search)) return null;
            return <div className="ws-env-item" key={f.path}>
              <label title={f.path}>
                <input type="checkbox" checked={!!row} disabled={!!row && selected.length === 1}
                  onChange={() => onChange({...draft, folders:row ? other : [...selected,draftFolder(f)]})}/>
                <strong>{f.name}</strong>
              </label>
              {primary ? <span className="ws-primary-pill">{t('workspace.primaryBadge')}</span> :
                row && <button type="button" className="btn ghost icon-only" title={t('workspace.setPrimary')}
                  aria-label={t('workspace.setPrimary') + ' · ' + f.name}
                  onClick={()=>onChange({...draft,folders:[row,...other]})}><Star size={13}/></button>}
              {row && isGit ? <GitTarget draft={draft} folder={row} search={search}
                onChange={next=>onChange({...draft,folders:selected.map(item=>item === row ? next : item)})}/> :
                <>{!isGit && <span className="ws-env-count">{t('workspace.plainFolder')}</span>}
                <small title={f.path}>{f.path}</small></>}
            </div>;
          })}
      </div>
      {fixed && draft && <button type="button" className="btn ghost" disabled={!canCopy}
        onClick={()=>{onCopy({...draft,revision:info!.revision!}); close();}}>
        <CopyPlus size={14}/>{t('workspace.copyEnvironment')}</button>}
      {!fixed && <div className="ws-env-footer">
        <span>{t('workspace.foldersCount',{count:selected.length})}{pending ? ' · ' + pendingLabel : ''}</span>
        <button type="button" className="btn primary sm" onClick={close}>{t('workspace.done')}</button>
      </div>}
    </div>}
    {add && profile && draft && <MillerDirectoryModal open existingOnly mode="add-folder" initialPath={profile.primary_root}
      targetWorkspaceRoot={profile.primary_root} mountedFolders={profile.folders.map(f=>f.path)}
      recentWorkspaces={info?.recent_workspaces ?? []} onClose={()=>setAdd(false)}
      onNotify={msg=>runtime?.sdk.ui.notify(msg)} onWorkspaceUpdated={updated=>{
        const next = draftWorkspace(updated,profile.primary_root);
        if (next) onChange({...next,folders:[...selected,...next.folders.filter(
          f => !profile.folders.some(p => p.path === f.source_root))]});
      }}/>}
  </div>;
}
