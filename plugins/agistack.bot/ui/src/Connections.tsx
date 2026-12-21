import { AcpAccess, permits } from './AcpAccess';
import { isMcp } from './Permissions';
import { nameFor } from './client';
import { useCopy } from './shared';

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

export function Connections({value, patch, catalog, bots, suggested, moved,permissions}: Props) {
  const copy = useCopy();
  const available = new Set([
    ...bots.filter(b => !b.disabled && !b.archived && b.id !== value.id).map(b => 'bot:' + b.id),
    ...catalog?.targets.filter(t => !t.startsWith('bot:')) ?? [],
  ]);
  available.delete('bot:' + value.id);
  const targets = [...new Set([...available, ...value.targets, ...catalog?.endpoints?.map(ep => ep.target) ?? []])];
  const inherited = (target:string) => !!value.autonomous && (target.startsWith('bot:') || target === 'agent:default');
  const servers = new Map<string, string[]>();
  for (const tool of new Set([...(catalog?.tools ?? []), ...value.tools].filter(isMcp))) {
    const server = tool.split('__', 2)[1];
    const entries = servers.get(server);
    if (entries) entries.push(tool);
    else servers.set(server, [tool]);
  }
  const automatic = value.autonomous ? [] : value.preapproved.filter(isMcp);
  const terminal = !moved && permits(value,'bash');
  const offline = copy('（离线）', ' (offline)');
  const unlisted = copy('（未列出）', ' (unlisted)');
  function recommendation(id: string) {
    return suggested.includes(id) && <span className="pill">{copy('建议', 'Suggested')}</span>;
  }

  return <>
    {value.autonomous && <div className="bot-proposal bot-stack">
      <strong>{copy('自主执行','Autonomous mode')}</strong>
      <p>{copy('自动发现同账号下启用的机器人，并使用已授权的工具和在线的默认 Agent。其他 Agent 和 ACP 连接仍需单独开启。',
        'Enabled Bots on this account are discovered automatically. Authorized tools and the default Agent are available when online. Enable other Agents and ACP connections separately.')}</p>
      {permissions && <button type="button" className="btn sm" onClick={permissions}>
        {copy('调整权限','Adjust permissions')}</button>}
    </div>}
    {moved && <p className="bot-alert">{copy(
      '工作区已变更。保存后可重新授权终端联网和容器文件访问。',
      'The workspace changed. Save it before granting terminal network or container file access again.')}</p>}
    <section className="bot-stack bot-connection">
      <strong>{copy('Bot 和 Agent', 'Bots and Agents')}</strong>
      <p>{value.autonomous
        ? copy('可在此添加额外的协作对象。群聊只会自动发现群内机器人。Docker 端点默认使用空目录并禁网。',
          'Enable additional collaborators here. Only member Bots are discovered in group chats. Docker starts with an empty directory and no network.')
        : copy('选择可接收委派的对象。Docker 端点默认使用空目录并禁网。群组授权仅在对应群内生效。',
          'Choose who can receive delegated tasks. Docker starts with an empty directory and no network. Group membership applies only within that group.')}</p>
      {!targets.length && <p>{copy('暂无可用的协作对象。', 'No collaborators available.')}</p>}
      {targets.map(target => <div className="bot-stack bot-connection" key={target}>
        <label className="bot-check">
          <input type="checkbox" checked={inherited(target) ? available.has(target) : value.targets.includes(target)}
            aria-label={nameFor(target, bots)}
            disabled={inherited(target) || (!available.has(target) && !value.targets.includes(target))}
            onChange={() => patch({targets:toggle(value.targets,target)})} />
          <span className="bot-text">{nameFor(target, bots)}{!available.has(target) && (target.startsWith('agent:') ? unlisted : offline)}</span>{recommendation(target)}
        </label>
        {value.targets.includes(target) && <AcpAccess moved={moved} value={value} catalog={catalog} target={target} patch={patch} />}
      </div>)}
    </section>
    <section className="bot-stack bot-connection">
      <strong>{copy('MCP 服务与工具', 'MCP servers and tools')}</strong>
      <p>{value.autonomous && servers.size ? copy('自动使用客户端已授权的 MCP 工具，遵循各服务的权限限制。',
        'Authorized MCP tools are available under each service’s permissions.') :
        servers.size ? copy('MCP 使用外部服务的权限。新启用的工具每次调用前都会询问。',
        'MCP uses the permissions of the external service. Each newly enabled tool requires approval on every call.')
        : copy('暂无 MCP 工具。可在 MCP 设置中连接服务。', 'No MCP tools available. Connect a server in MCP settings.')}</p>
      {[...servers].map(([server, tools]) =>
        <div key={server} role="group" aria-label={server} className="bot-proposal bot-stack">
          <strong>{server}</strong>
          {tools.map(tool => <label key={tool} className="bot-check">
            <input type="checkbox" aria-label={tool} checked={value.autonomous ? !!catalog?.tools.includes(tool) : value.tools.includes(tool)}
              disabled={!!value.autonomous || (!value.tools.includes(tool) && !catalog?.tools.includes(tool))}
              onChange={() => patch({tools:toggle(value.tools,tool), preapproved:value.preapproved.filter(t => t !== tool)})} />
            <span className="bot-text" title={tool}>{tool.slice(('mcp__' + server + '__').length) || tool}{!catalog?.tools.includes(tool) && offline}</span>
            {automatic.includes(tool) && <span className="pill">{copy('自动执行', 'Automatic')}</span>}
            {recommendation(tool)}
          </label>)}
        </div>)}
      {!value.autonomous && automatic.length > 0 && <div className="bot-alert bot-stack">
        <span>{copy('部分工具沿用原有自动执行授权。撤销后每次调用前都会询问。',
          'Some tools retain automatic access. Revoking it requires approval on each call.')}</span>
        <button className="btn sm" onClick={() => patch({preapproved:value.preapproved.filter(t => !isMcp(t))})}>
          {copy('撤销 MCP 自动执行授权', 'Revoke automatic MCP access')}
        </button>
      </div>}
    </section>
    <section className="bot-stack bot-connection">
      <strong>{copy('网络', 'Network')}</strong>
      {value.autonomous ? <p>{copy('终端联网遵循客户端和工作区的授权范围。',
        'Terminal networking follows the client and workspace permissions.')}</p> : <>
      <label className="bot-check"><input type="checkbox" checked={value.allow_network} disabled={!terminal && !value.allow_network}
        onChange={e => patch({allow_network:e.target.checked})} />{copy('允许终端访问网络', 'Allow terminal network access')}</label>
      {!terminal && !moved && <p>{copy('先绑定工作区，并选择允许执行命令的审批方式。', 'Choose a workspace and an approval mode that permits commands first.')}</p>}
      </>}
      <label className="bot-check"><input type="checkbox" checked={!!value.allow_public_links}
        onChange={e => patch({allow_public_links:e.target.checked})} />
        {copy('允许在资料库添加和刷新公开 HTTPS 链接', 'Allow adding and refreshing public HTTPS links in the library')}</label>
    </section>
  </>;
}
