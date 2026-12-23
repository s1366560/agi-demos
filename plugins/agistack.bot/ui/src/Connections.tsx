import { AcpAccess, permits } from './AcpAccess';
import { isMcp } from './Permissions';
import { nameFor } from './client';
import { useBotI18n } from './i18n';

import type { BotDefinition } from '@agistack/bot-contracts/generated/BotDefinition';
import type { BotCapabilities } from '@agistack/bot-contracts/generated/BotCapabilities';

interface Props {
  value: BotDefinition;
  patch: (fields: Partial<BotDefinition>) => void;
  catalog?: BotCapabilities;
  bots: BotDefinition[];
  suggested: string[];
  moved: boolean;
  permissions?: () => void;
}

function toggle(list: string[], id: string) {
  return list.includes(id) ? list.filter(s => s !== id) : [...list, id];
}

export function Connections({ value, patch, catalog, bots, suggested, moved, permissions }: Props) {
  const { bt } = useBotI18n();
  const available = new Set([
    ...bots.filter(b => !b.disabled && !b.archived && !b.private && b.id !== value.id).map(b => 'bot:' + b.id),
    ...catalog?.targets.filter(t => !t.startsWith('bot:')) ?? [],
  ]);
  available.delete('bot:' + value.id);
  const targets = [...new Set([...available, ...value.targets, ...catalog?.endpoints?.map(ep => ep.target) ?? []])];
  const inherited = (target: string) => !!value.autonomous && (target.startsWith('bot:') || target === 'agent:default');
  const servers = new Map<string, string[]>();
  for (const tool of new Set([...(catalog?.tools ?? []), ...value.tools].filter(isMcp))) {
    const server = tool.split('__', 2)[1];
    const entries = servers.get(server);
    if (entries) entries.push(tool);
    else servers.set(server, [tool]);
  }
  const automatic = value.autonomous ? [] : value.preapproved.filter(isMcp);
  const terminal = !moved && permits(value, 'bash');
  const offline = bt('bot.connections.offlineSuffix');
  const unlisted = bt('bot.connections.unlistedSuffix');
  function recommendation(id: string) {
    return suggested.includes(id) && <span className="pill">{bt('bot.connections.suggested')}</span>;
  }

  return <>
    {value.autonomous && <div className="bot-proposal bot-stack">
      <strong>{bt('bot.permissions.autonomousMode')}</strong>
      <p>{bt('bot.connections.autonomousHint')}</p>
      {permissions && <button type="button" className="btn sm" onClick={permissions}>
        {bt('bot.connections.adjustPermissions')}</button>}
    </div>}
    {moved && <p className="bot-alert">{bt('bot.connections.workspaceChanged')}</p>}
    <section className="bot-stack bot-connection">
      <strong>{bt('bot.connections.botsAndAgents')}</strong>
      <p>{value.autonomous
        ? bt('bot.connections.botsAndAgentsAutonomousHint')
        : bt('bot.connections.botsAndAgentsHint')}</p>
      {!targets.length && <p>{bt('bot.connections.noCollaborators')}</p>}
      {targets.map(target => <div className="bot-stack bot-connection" key={target}>
        <label className="bot-check">
          <input type="checkbox" checked={inherited(target) ? available.has(target) : value.targets.includes(target)}
            aria-label={nameFor(target, bots)}
            disabled={inherited(target) || (!available.has(target) && !value.targets.includes(target))}
            onChange={() => patch({ targets: toggle(value.targets, target) })} />
          <span className="bot-text">{nameFor(target, bots)}{!available.has(target) && (target.startsWith('agent:') ? unlisted : offline)}</span>{recommendation(target)}
        </label>
        {value.targets.includes(target) && <AcpAccess moved={moved} value={value} catalog={catalog} target={target} patch={patch} />}
      </div>)}
    </section>
    <section className="bot-stack bot-connection">
      <strong>{bt('bot.connections.mcpTitle')}</strong>
      <p>{value.autonomous && servers.size
        ? bt('bot.connections.mcpAutonomousHint')
        : servers.size ? bt('bot.connections.mcpHint') : bt('bot.connections.mcpEmpty')}</p>
      {[...servers].map(([server, tools]) =>
        <div key={server} role="group" aria-label={server} className="bot-proposal bot-stack">
          <strong>{server}</strong>
          {tools.map(tool => <label key={tool} className="bot-check">
            <input type="checkbox" aria-label={tool} checked={value.autonomous ? !!catalog?.tools.includes(tool) : value.tools.includes(tool)}
              disabled={!!value.autonomous || (!value.tools.includes(tool) && !catalog?.tools.includes(tool))}
              onChange={() => patch({ tools: toggle(value.tools, tool), preapproved: value.preapproved.filter(t => t !== tool) })} />
            <span className="bot-text" title={tool}>{tool.slice(('mcp__' + server + '__').length) || tool}{!catalog?.tools.includes(tool) && offline}</span>
            {automatic.includes(tool) && <span className="pill">{bt('bot.connections.automatic')}</span>}
            {recommendation(tool)}
          </label>)}
        </div>)}
      {!value.autonomous && automatic.length > 0 && <div className="bot-alert bot-stack">
        <span>{bt('bot.connections.retainAutoNotice')}</span>
        <button className="btn sm" onClick={() => patch({ preapproved: value.preapproved.filter(t => !isMcp(t)) })}>
          {bt('bot.connections.revokeAutoMcp')}
        </button>
      </div>}
    </section>
    <section className="bot-stack bot-connection">
      <strong>{bt('bot.connections.network')}</strong>
      {value.autonomous ? <p>{bt('bot.connections.networkAutonomousHint')}</p> : <>
        <label className="bot-check"><input type="checkbox" checked={value.allow_network} disabled={!terminal && !value.allow_network}
          onChange={e => patch({ allow_network: e.target.checked })} />{bt('bot.connections.allowTerminalNetwork')}</label>
        {!terminal && !moved && <p>{bt('bot.connections.terminalRequirement')}</p>}
      </>}
      <label className="bot-check"><input type="checkbox" checked={!!value.allow_public_links}
        onChange={e => patch({ allow_public_links: e.target.checked })} />
        {bt('bot.connections.allowPublicLinks')}</label>
    </section>
  </>;
}
