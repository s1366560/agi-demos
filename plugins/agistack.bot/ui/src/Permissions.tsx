import { useId } from 'react';

import { displayFolder, WorkspaceFolder } from './WorkspaceFolder';
import type { BotClient } from './client';
import { useBotI18n, type BotTranslate } from './i18n';

import type { BotApprovalMode } from '@agistack/bot-contracts/generated/BotApprovalMode';
import type { BotDefinition } from '@agistack/bot-contracts/generated/BotDefinition';

// Only classify exact legacy sets for display. The server generates the grants
// for explicit modes, and an unrelated save must not convert a legacy profile.
const reads = ['read', 'list', 'glob', 'grep'];
const actions = ['write', 'edit', 'patch', 'bash'];
export const isMcp = (name: string) => name.startsWith('mcp__');

export function moveWorkspace(value: BotDefinition, workspace: string): Partial<BotDefinition> {
  const current = modeOf(value);
  return {
    workspace,
    approval_mode: !workspace || !value.workspace || current === 'auto' ? 'ask_before_action' : current,
    tools: workspace ? value.tools : value.tools.filter(isMcp),
    preapproved: value.preapproved.filter(isMcp),
    allow_network: false,
  };
}

function sameSet(actual: string[], expected: string[]) {
  return actual.length === expected.length && expected.every(name => actual.includes(name));
}

export function modeOf(bot: BotDefinition): BotApprovalMode | undefined {
  if (bot.approval_mode) return bot.approval_mode;
  const tools = bot.tools.filter(name => !isMcp(name));
  const automatic = bot.preapproved.filter(name => !isMcp(name));
  if (!bot.workspace) return !tools.length && !automatic.length ? 'ask_before_action' : undefined;
  if (sameSet(tools, reads) && !automatic.length) return 'read_only';
  if (!sameSet(tools, [...reads, ...actions])) return undefined;
  if (!automatic.length) return 'ask_before_action';
  return sameSet(automatic, actions) ? 'auto' : undefined;
}

function labels(bt: BotTranslate): Record<BotApprovalMode, [string, string]> {
  return {
    read_only: [bt('bot.permissions.readOnlyLabel'), bt('bot.permissions.readOnlyDesc')],
    ask_before_action: [bt('bot.permissions.askLabel'), bt('bot.permissions.askDesc')],
    auto: [bt('bot.permissions.autoLabel'), bt('bot.permissions.autoDesc')],
  };
}

export function PermissionSummary({ value, root }: { value: BotDefinition; root?: string }) {
  const { bt } = useBotI18n();
  const mode = modeOf(value);
  return <div className="bot-proposal bot-stack">
    <div className="bot-row"><strong>{bt('bot.permissions.workspace')}</strong>
      <span className="bot-text">{displayFolder(value.workspace, root, bt)}</span></div>
    {!!value.workspace && <div className="bot-row"><strong>{bt('bot.permissions.approvalMode')}</strong>
      <span>{mode ? labels(bt)[mode][0] : bt('bot.permissions.keepExisting')}</span></div>}
  </div>;
}

interface Props {
  value: BotDefinition;
  root?: string;
  system: boolean;
  list: BotClient['directories'];
  change: (fields: Partial<BotDefinition>, confirmAuto: boolean) => void;
}

export function Autonomy({ value, change }: Pick<Props, 'value' | 'change'>) {
  const { bt } = useBotI18n();
  const hint = useId();
  const label = bt('bot.permissions.autonomousMode');
  return <div className="bot-proposal bot-stack">
    <label className="bot-check">
      <input type="checkbox" aria-label={label} aria-describedby={hint} checked={!!value.autonomous}
        onChange={e => change({ autonomous: e.target.checked }, false)} />
      <strong>{label}</strong>
    </label>
    <p id={hint}>{value.autonomous
      ? bt('bot.permissions.autonomousDesc')
      : bt('bot.permissions.customDesc')}</p>
  </div>;
}

export function Permissions({ value, root, system, list, change }: Props) {
  const { bt } = useBotI18n();
  const id = useId();
  const current = modeOf(value);
  const options = labels(bt);

  function choose(workspace: string) {
    if (workspace === value.workspace) return;
    change(moveWorkspace(value, workspace), false);
  }
  function approve(approval_mode: BotApprovalMode) {
    change({
      approval_mode,
      preapproved: value.preapproved.filter(isMcp),
      ...(approval_mode === 'read_only' ? { allow_network: false } : {}),
    }, approval_mode === 'auto');
  }

  return <>
    <Autonomy value={value} change={change} />
    {value.autonomous ? <p>{bt('bot.permissions.turnOffAutonomousHint')}</p> : <>
    <WorkspaceFolder workspace={value.workspace} root={root} system={system} list={list} choose={choose} />
    <fieldset className="bot-permission bot-modes" disabled={!value.workspace}>
      <legend>{bt('bot.permissions.approvalMode')}</legend>
      {!current && <div className="bot-alert">
        <strong>{bt('bot.permissions.keepExisting')}</strong>
        <p>{bt('bot.permissions.customNotice')}</p>
      </div>}
      {(Object.keys(options) as BotApprovalMode[]).map(mode => {
        const [name, detail] = options[mode];
        return <label className="bot-check bot-mode" key={mode}>
          <input type="radio" name={id} value={mode} checked={current === mode}
            aria-label={name} aria-describedby={id + mode} onChange={() => approve(mode)} />
          <span><strong>{name}</strong><span id={id + mode}>{detail}</span></span>
        </label>;
      })}
    </fieldset>
    </>}
  </>;
}
