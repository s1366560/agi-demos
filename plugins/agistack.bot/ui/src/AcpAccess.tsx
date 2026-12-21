import { useBotI18n, type BotTranslate } from './i18n';

import type { BotCapabilities } from '@agistack/bot-contracts/generated/BotCapabilities';
import type { BotDefinition } from '@agistack/bot-contracts/generated/BotDefinition';
import type { BotEndpoint } from '@agistack/bot-contracts/generated/BotEndpoint';

function emptyGrant(endpoint: BotEndpoint): BotEndpoint {
  const { target, binding, transport } = endpoint;
  return { target, binding, transport, workspace: 'none', allow_network: false };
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
export function permits(value: BotDefinition, tool: 'read' | 'write' | 'bash') {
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
    if (prev.workspace !== next.workspace || !permits(next, 'read') ||
      (grant.workspace === 'changes' && !permits(next, 'write'))) {
      return { ...grant, workspace: 'none' };
    }
    return grant;
  });
  for (const ep of catalog?.endpoints ?? []) {
    if (ep.transport === 'docker_stdio' && ep.binding && ep.available !== false &&
        !prev.targets.includes(ep.target) && next.targets.includes(ep.target)) grants.push(emptyGrant(ep));
  }
  return { ...next, acp_grants: grants };
}

export function workspaceName(access: string, bt: BotTranslate) {
  if (access === 'changes') return bt('bot.acpAccess.proposeChanges');
  if (access === 'read') return bt('bot.acpAccess.readOnlyCopy');
  return bt('bot.acpAccess.emptyDirectory');
}

interface Props {
  value: BotDefinition;
  catalog?: BotCapabilities;
  patch: (next: Partial<BotDefinition>) => void;
  target: string;
  moved: boolean;
}

export function AcpAccess({ value, catalog, patch, target, moved }: Props) {
  const { bt } = useBotI18n();
  const ep = catalog?.endpoints?.find(e => e.target === target);
  const grant = value.acp_grants?.find(g => g.target === target);
  if (!ep || ep.available === false || !ep.binding) return null;
  function setGrant(next: BotEndpoint) {
    patch({ acp_grants: [...(value.acp_grants ?? []).filter(g => g.target !== target), next] });
  }
  if (grant && changed(grant, ep)) {
    return <div className="bot-alert bot-stack" role="alert">
      <strong>{bt('bot.acpAccess.endpointChanged')} · {target}</strong>
      {ep.transport === 'docker_stdio' ? <>
        <span>{bt('bot.acpAccess.imageChanged')}</span>
        <code>{grant.binding.slice(0, 12)} → {ep.binding.slice(0, 12)}</code>
        <button className="btn sm" onClick={() => setGrant(emptyGrant(ep))}>{bt('bot.review.reauthorize')}</button>
      </> : bt('bot.acpAccess.transportChanged')}
    </div>;
  }
  if (ep.transport === 'local_stdio') return <p>{bt('bot.acpAccess.localProcess')}</p>;
  if (ep.transport !== 'docker_stdio') return null;
  const current = grant ?? emptyGrant(ep);
  const has = (tool: 'read' | 'write') => !moved && permits(value, tool) && catalog?.tools.includes(tool);
  const read = has('read') && ['read', 'changes'].includes(ep.workspace);
  const write = read && has('write') && ep.workspace === 'changes';
  return <div className="bot-proposal bot-stack">
    <div className="bot-row bot-wrap"><strong>Docker</strong><small>{target}</small></div>
    <label>{bt('bot.acpAccess.workspaceAccess')}
      <select className="select-input" aria-label={bt('bot.acpAccess.workspaceAccess') + ' · ' + target}
        value={current.workspace} onChange={event => setGrant({ ...current, workspace: event.target.value })}>
        <option value="none">{workspaceName('none', bt)}</option>
        <option value="read" disabled={!read}>{workspaceName('read', bt)}</option>
        <option value="changes" disabled={!write}>{workspaceName('changes', bt)}</option>
      </select>
    </label>
    <p>{ep.workspace === 'none' ? bt('bot.acpAccess.operatorEmptyOnly') :
      value.autonomous && !value.workspace ? bt('bot.acpAccess.autonomousNoWorkspace') :
      !read ? bt('bot.acpAccess.selectReadableWorkspace') :
      current.workspace === 'changes' ? bt('bot.acpAccess.originalOutsideContainer') :
      ep.workspace === 'changes' && !write ? bt('bot.acpAccess.chooseChangesMode') :
      bt('bot.acpAccess.onlyAuthorizedCopies')}</p>
    <label className="bot-check"><input type="checkbox" disabled={!ep.allow_network} checked={current.allow_network}
      aria-label={bt('bot.acpAccess.allowNetworkAria') + ' · ' + target}
      onChange={event => setGrant({ ...current, allow_network: event.target.checked })} />
      {bt('bot.acpAccess.allowContainerNetwork')}</label>
    {current.allow_network && <p>{bt('bot.acpAccess.networkWarning')}</p>}
  </div>;
}
