import { workspaceName } from './AcpAccess';
import { isMcp, modeOf, PermissionSummary } from './Permissions';
import { nameFor } from './client';
import { useCopy } from './shared';

import type { BotDefinition } from '@agistack/bot-contracts/generated/BotDefinition';

const permissions = [
  'autonomous', 'workspace', 'approval_mode', 'tools', 'preapproved', 'allow_network', 'allow_public_links',
  'targets', 'acp_grants', 'archived', 'disabled',
] as const;

function changed(first: BotDefinition, second: BotDefinition, key: keyof BotDefinition) {
  return JSON.stringify(first[key]) !== JSON.stringify(second[key]);
}

function changedGrants(before: BotDefinition, after: BotDefinition) {
  return permissions.some(key => changed(before, after, key));
}

// Never combine a new grant with a different workspace or restore a permission
// that someone revoked while the editor was open. Review the merged draft first.
function merge(base: BotDefinition, value: BotDefinition, latest: BotDefinition) {
  const merged = {...latest};
  function apply<K extends keyof BotDefinition>(key: K) {
    if (changed(base, value, key)) merged[key] = value[key];
  }
  const profile = [
    'name','avatar','description','role','instructions','greeting','context_tokens','skills',
    'memory','concurrency','max_depth','muted','reasoning',
  ] as const;
  profile.forEach(apply);
  if (base.provider !== value.provider || base.model !== value.model) {
    Object.assign(merged, {provider:value.provider, model:value.model});
  }
  if (!changedGrants(base, latest)) permissions.forEach(apply);
  return merged;
}

export type Verification = {
  conflict: boolean;
  checked?: boolean;
  latest?: BotDefinition;
};

export function BotConflict({ state, base, value, resolve, retry }: {
  state: Verification;
  base: BotDefinition;
  value: BotDefinition;
  resolve: (next: BotDefinition, latest: BotDefinition) => void;
  retry: () => void;
}) {
  const copy = useCopy();
  const { latest } = state;
  return <div className="bot-stack bot-proposal" role="alert">
    <strong>{state.conflict ? copy('其他地方已修改此 Bot。', 'This Bot was edited elsewhere.')
      : copy('未收到保存确认。请先核对最新内容。', 'Save unconfirmed. Check the latest version before continuing.')}</strong>
    {latest ? <>
      <span className="bot-text">{copy('最新版本', 'Latest version')} {latest.version} · {latest.name}</span>
      <p>{copy('合并时保留你编辑过的字段，其余使用最新值。请核对后再保存。',
        'Merging keeps fields you edited and uses the latest values elsewhere. Review before saving.')}</p>
      {changedGrants(base, latest) && <p>{copy(
        '授权状态发生变化，合并后将使用最新授权。请重新选择你要更改的权限。',
        'Permissions changed. The merge uses the latest grants. Select any permission changes again.')}</p>}
      <div className="bot-row bot-wrap">
        <button className="btn sm" onClick={() => resolve(merge(base, value, latest), latest)}>
          {copy('合并草稿并检查', 'Review my changes on latest')}</button>
        <button className="btn ghost sm" onClick={() => resolve(latest, latest)}>{copy('加载最新值', 'Load latest')}</button>
      </div>
    </> : <>
      {state.checked && !value.id && <p>{copy('请关闭弹窗并核对 Bot 列表，避免重复创建。',
        'Close the editor and check the Bot list to avoid creating a duplicate.')}</p>}
      <button className="btn sm" onClick={retry}>{copy('重新核验', 'Check again')}</button>
    </>}
  </div>;
}

function same(a: string[], b: string[]) {
  return a.length === b.length && a.every(item => b.includes(item));
}

export function needsReview(base: BotDefinition, value: BotDefinition) {
  return (!!base.id && !!base.autonomous !== !!value.autonomous) ||
    base.workspace !== value.workspace || base.approval_mode !== value.approval_mode ||
    base.disabled !== value.disabled || base.archived !== value.archived ||
    base.allow_network !== value.allow_network || !!base.allow_public_links !== !!value.allow_public_links ||
    !same(base.targets, value.targets) || !same(base.tools.filter(isMcp), value.tools.filter(isMcp)) ||
    !same(base.preapproved.filter(isMcp), value.preapproved.filter(isMcp)) ||
    JSON.stringify(base.acp_grants ?? []) !== JSON.stringify(value.acp_grants ?? []);
}

export function BotReview({ base, value, bots, root }: {
  base: BotDefinition;
  value: BotDefinition;
  bots: BotDefinition[];
  root?: string;
}) {
  const copy = useCopy();
  const changes:string[] = [];
  function toggle(label: string, before: boolean | undefined, after: boolean | undefined) {
    if (!!before !== !!after) changes.push(label + ' · ' + (after ? copy('开启', 'On') : copy('关闭', 'Off')));
  }
  function list(label:string, before:string[], after:string[]) {
    for (const target of before) {
      if (!after.includes(target)) changes.push(copy('撤销', 'Revoke') + ' · ' + label + ' · ' + nameFor(target, bots));
    }
    for (const target of after) {
      if (!before.includes(target)) changes.push(copy('允许', 'Allow') + ' · ' + label + ' · ' + nameFor(target, bots));
    }
  }
  toggle(copy('自主执行','Autonomous mode'),base.autonomous,value.autonomous);
  list(copy('协作', 'Delegation'), base.targets, value.targets);
  list('MCP', base.tools.filter(isMcp), value.tools.filter(isMcp));
  list(copy('MCP 自动执行','Automatic MCP'), base.preapproved.filter(isMcp), value.preapproved.filter(isMcp));
  toggle(copy('终端联网','Terminal network'), base.allow_network, value.allow_network);
  toggle(copy('公开链接','Public links'), base.allow_public_links, value.allow_public_links);
  for (const grant of value.acp_grants ?? []) {
    const previous = base.acp_grants?.find(g => g.target === grant.target);
    if (JSON.stringify(previous) === JSON.stringify(grant)) continue;
    const endpoint = previous && previous.binding !== grant.binding ? copy('重新授权', 'Reauthorize') + ' · ' : '';
    changes.push(endpoint + grant.target + ' · ' + workspaceName(grant.workspace, copy) + ' · ' +
      (grant.allow_network ? copy('允许联网', 'Network allowed') : copy('禁网', 'Offline')));
  }
  toggle(copy('停用 Bot','Disable Bot'), base.disabled, value.disabled);
  toggle(copy('归档 Bot','Archive Bot'), base.archived, value.archived);
  return <div className="bot-form bot-stack">
    <strong className="bot-text">{value.name}</strong>
    {value.autonomous && !base.autonomous && <p>{copy('将自动选择已授权的工作区，使用客户端可用工具，并与同账号下启用的机器人协作。',
      'Choose authorized workspaces automatically, use available client tools and collaborate with enabled Bots on this account.')}</p>}
    {!value.autonomous && (base.autonomous || base.workspace !== value.workspace || base.approval_mode !== value.approval_mode) &&
      <PermissionSummary value={value} root={root} />}
    {!value.autonomous && value.workspace && modeOf(value) === 'auto' &&
      <p>{copy('此 Bot 可在所选目录自动修改文件、执行沙箱命令。', 'This Bot can change files and run sandboxed commands in this folder without asking.')}</p>}
    {!!changes.length && <ul className="bot-text">{changes.map((text,index) => <li key={index}>{text}</li>)}</ul>}
    <p>{copy('收紧权限立即生效，新增授权仅适用于新任务。',
      'Restrictions apply immediately. Additional permissions apply only to new tasks.')}</p>
    {(value.disabled || value.archived) && <p>{copy('保存后将取消该 Bot 的进行中任务。', 'Saving will cancel this Bot’s active tasks.')}</p>}
  </div>;
}
