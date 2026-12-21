import { useFeedbackCopy } from './feedback';
import { useEffect, useRef, useState } from 'react';
import { FolderGit2, Plus, RefreshCw } from 'lucide-react';
import type { CreateWorktreeRequest } from '@agistack/dev-workspace-contracts/generated/CreateWorktreeRequest';
import type { GitOptionsDto } from '@agistack/dev-workspace-contracts/generated/GitOptionsDto';
import type { WorktreeDto } from '@agistack/dev-workspace-contracts/generated/WorktreeDto';
import { useI18n } from '@agistack/plugin-ui-sdk';
import { useWorkspaceStore } from './activeWorkspace';
import { useWorkspacePorts } from './ports';
import { getWorkspaceProfileFolders } from './workspaceUtils';

interface WorktreeProps {
  targetWorkspaceRoot?: string;
  revision?: number;
  mounted?: ReadonlySet<string>;
  existingOnly?: boolean;
  busy?: boolean;
  onOpen?: (path: string) => Promise<void>;
  onNotify?: (message: string) => void;
}

/** Only the explicitly chosen profile supplies Git repositories, even in the add-folder dialog. */
export function WorkspaceWorktrees(props: WorktreeProps) {
  const info = useWorkspaceStore(s => s.workspaceInfo);
  const { t } = useI18n();
  const [selected, setSelected] = useState('');
  if (!info?.revision) return null;
  const primary = props.targetWorkspaceRoot ?? info.current_root;
  const active = primary === info.current_root;
  const profile = info.workspaces.find(p => p.primary_root === primary);
  const id = profile?.workspace_id ?? (active ? info.workspace_id : undefined);
  if ((!id && !active) || (props.revision != null && info.revision !== props.revision)) {
    return <div role="alert">{t('workspace.refreshSelection')}</div>;
  }
  // Old profiles may omit metadata. A known non-Git folder is never a candidate.
  const repos = getWorkspaceProfileFolders(info, primary).filter(f => !id || !!f.git_branch);
  const root = repos.find(f => f.path === selected)?.path ?? repos[0]?.path;
  if (!root) return <div className="empty-state">{t('workspace.noRepository')}</div>;
  return <>
    <label style={{display:'flex', alignItems:'center', gap:8}}>
      <FolderGit2 size={15} /> {t('workspace.repository')}
      <select className="select-input" style={{flex:1, minWidth:0}} value={root} title={root}
        disabled={props.busy} onChange={e => setSelected(e.target.value)}>
        {repos.map(folder => <option key={folder.path} value={folder.path}>
          {folder.name}{folder.git_branch && ' · ' + folder.git_branch}
        </option>)}
      </select>
    </label>
    <RepositoryWorktrees key={JSON.stringify([id, info.revision, root])}
      {...props} root={root} workspaceId={id} revision={info.revision} />
  </>;
}

function RepositoryWorktrees({
  workspaceId, revision, root, onOpen, mounted, busy, existingOnly,
}: WorktreeProps & {workspaceId?: string; revision: number; root: string}) {
  const { files: { routes } } = useWorkspacePorts();
  const { t } = useI18n();
  const copy = useFeedbackCopy();
  const [branch, setBranch] = useState('');
  const [directory, setDirectory] = useState('');
  const [base, setBase] = useState('HEAD');
  const [options, setOptions] = useState<GitOptionsDto>();
  const [refresh, setRefresh] = useState(0);
  const [error, setError] = useState<'git' | 'tree'>();
  const [saving, setSaving] = useState(false);
  const version = useRef(0);
  useEffect(() => {
    const current = ++version.current;
    const controller = new AbortController();
    const params = new URLSearchParams({view:'options', folder_root:root, revision:String(revision)});
    if (workspaceId) params.set('workspace_id', workspaceId);
    setError(undefined);
    setOptions(undefined);
    void routes.fetch<GitOptionsDto>('/worktrees?' + params, {signal:controller.signal})
      .then(result => {
        if (version.current === current) setOptions(result);
      }).catch(() => {
        if (version.current === current) setError('git');
      });
    return () => {
      ++version.current;
      controller.abort();
    };
  }, [routes, root, workspaceId, revision, refresh]);

  const create = async (event: React.FormEvent) => {
    event.preventDefault();
    if (!options || busy || saving || !branch.trim()) return;
    const current = version.current;
    setSaving(true);
    setError(undefined);
    try {
      const created = await routes.fetch<WorktreeDto>('/worktrees', {
        method: 'POST',
        body: JSON.stringify({
          workspace_id: workspaceId, revision, folder_root: root, mode:'new', base_ref:base,
          branch: branch.trim(), dir_name: directory.trim(),
        } satisfies CreateWorktreeRequest),
      });
      if (current !== version.current) return;
      setBranch('');
      setDirectory('');
      setBase('HEAD');
      await onOpen?.(created.path);
      if (current === version.current) setRefresh(n => n + 1);
    } catch {
      if (current === version.current) setError('tree');
    } finally {
      if (current === version.current) setSaving(false);
    }
  };

  return <>
    <div className="card-title">
      <span className="card-title-left">
        {t('workspace.tabWorktree')}
        {options && <span className="count-badge">{options.worktrees.length}</span>}
      </span>
      <button type="button" className="btn ghost icon-only sm" aria-label={t('common.refresh')}
        disabled={saving || busy} onClick={() => { setBase('HEAD'); setRefresh(n => n + 1); }}>
        <RefreshCw size={13} />
      </button>
    </div>
    {error && <div role="alert" className="miller-error">{copy[error]}</div>}
    {!options && !error && <div role="status">{t('common.loading')}</div>}
    {options && (options.worktrees.length === 0 ? (
      <div className="empty-state">{t('workspace.noRepository')}</div>
    ) : <>
      {!existingOnly && <form className="miller-alt-form" onSubmit={e => void create(e)}>
        <select className="select-input" aria-label={t('workspace.baseBranch')}
          style={{minWidth:0}} disabled={busy || saving} value={base} onChange={e => setBase(e.target.value)}>
          <option value="HEAD">HEAD</option>
          <optgroup label={t('workspace.localBranches')}>
            {options.branches.map(b => <option key={b} value={'refs/heads/' + b}>{b}</option>)}
          </optgroup>
          {options.remotes.length > 0 && <optgroup label={t('workspace.remoteBranches')}>
            {options.remotes.map(b => <option key={b} value={'refs/remotes/' + b}>{b}</option>)}
          </optgroup>}
        </select>
        <input className="text-input mono" aria-label="Worktree branch" required
          disabled={busy || saving} placeholder={t('workspace.branchName')} value={branch}
          onChange={e => setBranch(e.target.value)} />
        <input className="text-input mono" aria-label="Worktree directory" disabled={busy || saving}
          placeholder={t('workspace.worktreeDirectory')} value={directory}
          onChange={e => setDirectory(e.target.value)} />
        <button type="submit" className="btn primary sm" disabled={busy || saving || !branch.trim()}>
          <Plus size={13} />{t('common.create')}
        </button>
      </form>}
      <div className="miller-alt-list">
        {options.worktrees.map(tree => (
          <div key={tree.path} className="miller-alt-row">
            <div style={{minWidth:0, overflowWrap:'anywhere'}}>
              <strong className="mono">{tree.branch ?? 'HEAD · ' + tree.head.slice(0, 7)}</strong>
              <div className="mono muted-sm">{tree.path}</div>
            </div>
            {onOpen && <button type="button" className="btn ghost sm"
              disabled={busy || saving || tree.bare || mounted?.has(tree.path)}
              onClick={() => void onOpen(tree.path)}>
              {mounted?.has(tree.path) ? t('workspace.mountedBadge')
                : mounted ? t('workspace.addFolderConfirm') : t('common.open')}
            </button>}
          </div>
        ))}
      </div>
    </>)}
  </>;
}
