import { useCopy } from './shared';

import type { BotCapabilities } from '@agistack/bot-contracts/generated/BotCapabilities';
import type { BotDefinition } from '@agistack/bot-contracts/generated/BotDefinition';
import type { BotEndpoint } from '@agistack/bot-contracts/generated/BotEndpoint';

function emptyGrant(endpoint: BotEndpoint): BotEndpoint {
  const { target, binding, transport } = endpoint;
  return { target, binding, transport, workspace:'none', allow_network:false };
}

function changed(grant: BotEndpoint, endpoint: BotEndpoint) {
  return endpoint.available !== false && (grant.binding !== endpoint.binding || grant.transport !== endpoint.transport);
}

export function changedEndpoints(value: BotDefinition, catalog?: BotCapabilities) {
  return value.acp_grants?.filter(grant =>
    catalog?.endpoints?.some(ep => ep.target === grant.target && changed(grant, ep))) ?? [];
}

// Explicit modes derive local tools when the definition is saved. Legacy
// profiles must continue to use their exact stored subset.
export function permits(value: BotDefinition, tool:'read'|'write'|'bash') {
  if (!value.workspace) return false;
  if (!value.approval_mode) return value.tools.includes(tool);
  return tool === 'read' || value.approval_mode !== 'read_only';
}

// Folder and tool changes invalidate the corresponding snapshot permissions.
// Network is a separate grant, independent of the terminal and of file access.
export function updateAccess(prev: BotDefinition, change: Partial<BotDefinition>, catalog?: BotCapabilities): BotDefinition {
  const next = { ...prev, ...change };
  if (!change.targets && !change.tools && change.workspace === undefined && !change.approval_mode) return next;
  const grants = (next.acp_grants ?? []).filter(g => next.targets.includes(g.target)).map(grant => {
    if (prev.workspace !== next.workspace || !permits(next,'read') ||
      (grant.workspace === 'changes' && !permits(next,'write'))) {
      return { ...grant, workspace:'none' };
    }
    return grant;
  });
  for (const ep of catalog?.endpoints ?? []) {
    if (ep.transport === 'docker_stdio' && ep.binding && ep.available !== false &&
        !prev.targets.includes(ep.target) && next.targets.includes(ep.target)) grants.push(emptyGrant(ep));
  }
  return { ...next, acp_grants: grants };
}

export function workspaceName(access: string, copy: ReturnType<typeof useCopy>) {
  if (access === 'changes') return copy('允许提出修改', 'Propose changes');
  if (access === 'read') return copy('只读副本', 'Read-only copy');
  return copy('空目录', 'Empty directory');
}

interface Props {
  value: BotDefinition;
  catalog?: BotCapabilities;
  patch: (next: Partial<BotDefinition>) => void;
  target: string;
  moved: boolean;
}

export function AcpAccess({ value, catalog, patch, target, moved }: Props) {
  const copy = useCopy();
  const ep = catalog?.endpoints?.find(e => e.target === target);
  const grant = value.acp_grants?.find(g => g.target === target);
  if (!ep || ep.available === false || !ep.binding) return null;
  function setGrant(next: BotEndpoint) {
    patch({acp_grants:[...(value.acp_grants ?? []).filter(g => g.target !== target), next]});
  }
  if (grant && changed(grant, ep)) {
    return <div className="bot-alert bot-stack" role="alert">
      <strong>{copy('端点已变更', 'Endpoint changed')} · {target}</strong>
      {ep.transport === 'docker_stdio' ? <>
        <span>{copy('镜像或配置已改变。请向管理员核实，再重新授权。授权后将从空目录、禁网开始。',
          'The image or configuration changed. Verify it with the operator. Reauthorization starts with no files or network.')}</span>
        <code>{grant.binding.slice(0,12)} → {ep.binding.slice(0,12)}</code>
        <button className="btn sm" onClick={() => setGrant(emptyGrant(ep))}>{copy('重新授权', 'Reauthorize')}</button>
      </> : copy('运行方式已变更，请取消勾选并核实目标。', 'The transport changed. Deselect and verify this target.')}
    </div>;
  }
  if (ep.transport === 'local_stdio') return <p>{copy(
    '受信任的本地进程使用管理员指定的目录，按系统账号权限运行。',
    'A trusted local process runs in its configured folder with the OS account’s permissions.')}</p>;
  if (ep.transport !== 'docker_stdio') return null;
  const current = grant ?? emptyGrant(ep);
  const has = (tool: 'read'|'write') => !moved && permits(value,tool) && catalog?.tools.includes(tool);
  const read = has('read') && ['read', 'changes'].includes(ep.workspace);
  const write = read && has('write') && ep.workspace === 'changes';
  return <div className="bot-proposal bot-stack">
    <div className="bot-row bot-wrap"><strong>Docker</strong><small>{target}</small></div>
    <label>{copy('项目访问权限', 'Workspace access')}
      <select className="select-input" aria-label={copy('项目访问权限', 'Workspace access') + ' · ' + target}
        value={current.workspace} onChange={event => setGrant({...current, workspace:event.target.value})}>
        <option value="none">{workspaceName('none',copy)}</option>
        <option value="read" disabled={!read}>{workspaceName('read',copy)}</option>
        <option value="changes" disabled={!write}>{workspaceName('changes',copy)}</option>
      </select>
    </label>
    <p>{ep.workspace === 'none' ? copy('管理员只允许空目录。', 'The operator permits only an empty directory.') :
      value.autonomous && !value.workspace ? copy('如需向容器共享项目副本，请在工作区与权限中关闭自主执行，选择固定目录并保存。',
        'To share a project copy with this container, turn off autonomous mode in Workspace & permissions, choose a folder and save.') :
      !read ? copy('在权限中选择可读取的工作区后可共享只读副本。', 'Select a readable workspace in Permissions to share a copy.') :
      current.workspace === 'changes' ? copy('原始目录不会挂载到容器。每份修改均需单独审批。', 'The original folder stays outside the container. Each edit needs separate approval.') :
      ep.workspace === 'changes' && !write ? copy('需在权限中选择允许修改文件的审批方式。', 'Choose an approval mode that allows changes in Permissions.') :
      copy('仅共享已授权的文本文件副本。', 'Only copies of authorized text files are shared.')}</p>
    <label className="bot-check"><input type="checkbox" disabled={!ep.allow_network} checked={current.allow_network}
      aria-label={copy('允许联网', 'Allow network') + ' · ' + target}
      onChange={event => setGrant({...current, allow_network:event.target.checked})} />
      {copy('允许容器联网', 'Allow network access for this container')}</label>
    {current.allow_network && <p>{copy('联网后外部 Agent 可向网络发送收到的内容。', 'The Agent can send received content over the network.')}</p>}
  </div>;
}
