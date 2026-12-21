import { useFeedbackCopy } from './feedback';
import { useEffect, useState } from 'react';
import { useI18n } from '@agistack/plugin-ui-sdk';
import type { GitOptionsDto } from '@agistack/dev-workspace-contracts/generated/GitOptionsDto';
import { useWorkspacePorts } from './ports';
import { checkout, chooseBranch, gitOptions, pendingTree, type DraftFolder, type WorkspaceDraft } from './environment';
import { folderBasename } from './workspaceUtils';

export function GitTarget({ draft, folder, onChange, search }: {
  draft: WorkspaceDraft;
  folder: DraftFolder;
  search: string;
  onChange(folder: DraftFolder): void;
}) {
  const { t } = useI18n();
  const copy = useFeedbackCopy();
  const { files: { routes } } = useWorkspacePorts();
  const [options, setOptions] = useState<GitOptionsDto>();
  const [error, setError] = useState(false);
  const [attempt, retry] = useState(0);
  const { source_root: root, branch, mode, base_ref } = folder;
  const name = folderBasename(root);
  useEffect(() => {
    let current = true;
    setOptions(undefined);
    setError(false);
    void gitOptions(routes, draft, root).then(next => {
      if (current) setOptions(next);
    }).catch(() => { if (current) setError(true); });
    return () => { current = false; };
  }, [routes, draft.workspace_id, draft.revision, root, attempt]);

  if (error) return <span role="alert">{copy.git}{' '}
    <button type="button" className="btn sm" onClick={() => retry(n => n + 1)}>{copy.retry}</button>
  </span>;
  if (!options) return <span>{t('common.loading')}</span>;
  const trees = options.worktrees.filter(w => !w.bare);
  const branchChoice = mode === 'new' ? 'new' : mode === 'remote' ? base_ref :
    branch ? 'refs/heads/' + branch : 'detached';
  const local = options.branches.map(b => ({value:'refs/heads/' + b, label:b}));
  const remote = options.remotes.map(b => ({value:'refs/remotes/' + b, label:b}));
  const visible = ({value, label}: typeof local[number]) => value === branchChoice ||
    !search || label.toLowerCase().includes(search) || root.toLowerCase().includes(search);
  const item = ({value, label}: typeof local[number]) => <option key={value} value={value}>{label}</option>;

  const changeBranch = (choice: string) => {
    if (choice === 'new') {
      onChange(pendingTree(root, 'new', '', branchChoice === 'detached' ? 'HEAD' : branchChoice));
    } else if (choice.startsWith('refs/remotes/')) {
      const localName = choice.slice(13).split('/').slice(1).join('/');
      const tracking = options.branches.filter(b => options.upstreams?.[b] === choice);
      const name = tracking.includes(localName) ? localName : tracking.find(b=>trees.some(w=>w.branch === b))
        ?? tracking[0] ?? localName;
      const existing = tracking.includes(name) && trees.find(w=>w.branch === name);
      onChange(existing ? checkout(root,existing) : pendingTree(root, 'remote', name, choice));
    } else {
      onChange(chooseBranch(folder,choice.slice(11),options));
    }
  };
  const tree = trees.find(w => w.path === folder.path);
  if (search && ![root,branch,folder.path,...options.branches,...options.remotes]
    .some(label=>label?.toLowerCase().includes(search))) return <span className="ws-env-unmatched" hidden/>;
  return <>
    <div className="ws-env-git">
      <select className="select-input" aria-label={t('workspace.branch') + ' · ' + name}
        value={branchChoice} onChange={e => changeBranch(e.target.value)}>
        {!branch && !mode && <option value="detached" disabled>HEAD · {folder.head?.slice(0,7)}</option>}
        {branch && !mode && !options.branches.includes(branch) && <option value={branchChoice}>{branch}</option>}
        <option value="new">{t('workspace.newBranch')}</option>
        <optgroup label={t('workspace.localBranches')}>{local.filter(visible).map(item)}</optgroup>
        {!!remote.length && <optgroup label={t('workspace.remoteBranches')}>{remote.filter(visible).map(item)}</optgroup>}
      </select>
      <select className="select-input" aria-label={'Worktree · ' + name}
        value={mode ? 'pending' : folder.path} title={mode ? t('workspace.pendingTree') : folder.path}
        onChange={e => {
          const selected = trees.find(w => w.path === e.target.value);
          if (selected) onChange(checkout(root,selected));
        }}>
        {mode && <option value="pending">{t('workspace.pendingTree')}</option>}
        {!mode && !tree && <option value={folder.path} disabled>{t('workspace.refreshSelection')}</option>}
        {trees.map(w => <option key={w.path} value={w.path} title={w.path}>
          {w.path === root ? t('workspace.currentFolder') : folderBasename(w.path)} · {w.branch ?? w.head.slice(0,7)}
        </option>)}
      </select>
    </div>
    {mode === 'new' && <div className="ws-env-git ws-env-base">
      <input className="text-input" aria-label={t('workspace.newBranch')} placeholder={t('workspace.branchName')}
        value={branch ?? ''} onChange={e => onChange({...folder,branch:e.target.value})}/>
      <select className="select-input" aria-label={t('workspace.baseBranch')} value={base_ref}
        onChange={e => onChange({...folder,base_ref:e.target.value})}>
        <option value="HEAD">HEAD</option>
        <optgroup label={t('workspace.localBranches')}>{local.map(item)}</optgroup>
        {!!remote.length && <optgroup label={t('workspace.remoteBranches')}>{remote.map(item)}</optgroup>}
      </select>
    </div>}
    {mode === 'new' && options.branches.includes(branch?.trim() ?? '') &&
      <small role="alert">{t('workspace.branchConflict')}</small>}
    {mode !== 'new' && <small title={folder.path}>
      {mode ? t('workspace.createOnSend', {branch:branch ?? ''}) :
        (folder.path !== root ? t('workspace.sharedTree') + ' · ' : '') + folder.path}
    </small>}
  </>;
}
