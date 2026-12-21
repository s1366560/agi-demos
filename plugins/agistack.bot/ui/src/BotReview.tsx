import { workspaceName } from './AcpAccess';
import { isMcp, modeOf, PermissionSummary } from './Permissions';
import { nameFor } from './client';
import { useBotI18n } from './i18n';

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
  const merged = { ...latest };
  function apply<K extends keyof BotDefinition>(key: K) {
    if (changed(base, value, key)) merged[key] = value[key];
  }
  const profile = [
    'name', 'avatar', 'description', 'role', 'instructions', 'greeting', 'context_tokens', 'skills',
    'memory', 'concurrency', 'max_depth', 'muted', 'reasoning',
  ] as const;
  profile.forEach(apply);
  if (base.provider !== value.provider || base.model !== value.model) {
    Object.assign(merged, { provider: value.provider, model: value.model });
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
  const { bt } = useBotI18n();
  const { latest } = state;
  return <div className="bot-stack bot-proposal" role="alert">
    <strong>{state.conflict ? bt('bot.review.editedElsewhere') : bt('bot.review.saveUnconfirmed')}</strong>
    {latest ? <>
      <span className="bot-text">{bt('bot.review.latestVersion')} {latest.version} · {latest.name}</span>
      <p>{bt('bot.review.mergeHint')}</p>
      {changedGrants(base, latest) && <p>{bt('bot.review.permissionsChanged')}</p>}
      <div className="bot-row bot-wrap">
        <button className="btn sm" onClick={() => resolve(merge(base, value, latest), latest)}>
          {bt('bot.review.reviewChangesOnLatest')}</button>
        <button className="btn ghost sm" onClick={() => resolve(latest, latest)}>{bt('bot.review.loadLatest')}</button>
      </div>
    </> : <>
      {state.checked && !value.id && <p>{bt('bot.review.avoidDuplicate')}</p>}
      <button className="btn sm" onClick={retry}>{bt('bot.review.checkAgain')}</button>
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
  const { bt } = useBotI18n();
  const changes: string[] = [];
  function toggle(label: string, before: boolean | undefined, after: boolean | undefined) {
    if (!!before !== !!after) changes.push(label + ' · ' + (after ? bt('bot.common.on') : bt('bot.common.off')));
  }
  function list(label: string, before: string[], after: string[]) {
    for (const target of before) {
      if (!after.includes(target)) changes.push(bt('bot.review.revoke') + ' · ' + label + ' · ' + nameFor(target, bots));
    }
    for (const target of after) {
      if (!before.includes(target)) changes.push(bt('bot.review.allow') + ' · ' + label + ' · ' + nameFor(target, bots));
    }
  }
  toggle(bt('bot.permissions.autonomousMode'), base.autonomous, value.autonomous);
  list(bt('bot.review.delegation'), base.targets, value.targets);
  list('MCP', base.tools.filter(isMcp), value.tools.filter(isMcp));
  list(bt('bot.review.automaticMcp'), base.preapproved.filter(isMcp), value.preapproved.filter(isMcp));
  toggle(bt('bot.review.terminalNetwork'), base.allow_network, value.allow_network);
  toggle(bt('bot.review.publicLinks'), base.allow_public_links, value.allow_public_links);
  for (const grant of value.acp_grants ?? []) {
    const previous = base.acp_grants?.find(g => g.target === grant.target);
    if (JSON.stringify(previous) === JSON.stringify(grant)) continue;
    const endpoint = previous && previous.binding !== grant.binding ? bt('bot.review.reauthorize') + ' · ' : '';
    changes.push(endpoint + grant.target + ' · ' + workspaceName(grant.workspace, bt) + ' · ' +
      (grant.allow_network ? bt('bot.review.networkAllowed') : bt('bot.review.offline')));
  }
  toggle(bt('bot.fields.disableBot'), base.disabled, value.disabled);
  toggle(bt('bot.fields.archiveBot'), base.archived, value.archived);
  return <div className="bot-form bot-stack">
    <strong className="bot-text">{value.name}</strong>
    {value.autonomous && !base.autonomous && <p>{bt('bot.review.autonomousSummary')}</p>}
    {!value.autonomous && (base.autonomous || base.workspace !== value.workspace || base.approval_mode !== value.approval_mode) &&
      <PermissionSummary value={value} root={root} />}
    {!value.autonomous && value.workspace && modeOf(value) === 'auto' && <p>{bt('bot.review.autoWarning')}</p>}
    {!!changes.length && <ul className="bot-text">{changes.map((text, index) => <li key={index}>{text}</li>)}</ul>}
    <p>{bt('bot.review.restrictionsApply')}</p>
    {(value.disabled || value.archived) && <p>{bt('bot.fields.cancelActiveTasksHint')}</p>}
  </div>;
}
