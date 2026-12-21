import { useId } from 'react';

import { displayFolder, WorkspaceFolder } from './WorkspaceFolder';
import type { BotClient } from './client';
import { useCopy } from './shared';

import type { BotApprovalMode } from '@agistack/bot-contracts/generated/BotApprovalMode';
import type { BotDefinition } from '@agistack/bot-contracts/generated/BotDefinition';

// Only classify exact legacy sets for display. The server generates the grants
// for explicit modes, and an unrelated save must not convert a legacy profile.
const reads = ['read', 'list', 'glob', 'grep'];
const actions = ['write', 'edit', 'patch', 'bash'];
export const isMcp = (name: string) => name.startsWith('mcp__');

export function moveWorkspace(value: BotDefinition, workspace:string): Partial<BotDefinition> {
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

function labels(copy: ReturnType<typeof useCopy>): Record<BotApprovalMode, [string, string]> {
  return {
    read_only: [copy('只读', 'Read only'), copy('允许读取文件、浏览目录和搜索内容。', 'Read files, browse folders and search their contents.')],
    ask_before_action: [copy('操作前询问', 'Ask before action'), copy('读取无需审批，修改文件或执行命令前询问。', 'Read freely. Ask before changing files or running commands.')],
    auto: [copy('自动执行', 'Automatic'), copy('在所选工作区内自动修改文件和执行沙箱命令。', 'Change files and run sandboxed commands in this workspace without asking.')],
  };
}

export function PermissionSummary({value, root}: {value: BotDefinition; root?: string}) {
  const copy = useCopy();
  const mode = modeOf(value);
  return <div className="bot-proposal bot-stack">
    <div className="bot-row"><strong>{copy('工作区', 'Workspace')}</strong>
      <span className="bot-text">{displayFolder(value.workspace, root, copy)}</span></div>
    {!!value.workspace && <div className="bot-row"><strong>{copy('审批方式', 'Approval mode')}</strong>
      <span>{mode ? labels(copy)[mode][0] : copy('沿用原设置', 'Keep existing settings')}</span></div>}
  </div>;
}

interface Props {
  value: BotDefinition;
  root?: string;
  system: boolean;
  list: BotClient['directories'];
  change: (fields: Partial<BotDefinition>, confirmAuto: boolean) => void;
}

export function Autonomy({value,change}: Pick<Props,'value'|'change'>) {
  const copy = useCopy();
  const hint = useId();
  const label = copy('自主执行','Autonomous mode');
  return <div className="bot-proposal bot-stack">
    <label className="bot-check">
      <input type="checkbox" aria-label={label} aria-describedby={hint} checked={!!value.autonomous}
        onChange={e => change({autonomous:e.target.checked},false)} />
      <strong>{label}</strong>
    </label>
    <p id={hint}>{value.autonomous
      ? copy('可使用客户端已授权的全部工具，自动选择工作区并执行操作，也可与同账号下启用的机器人双向沟通、分派和汇总任务。项目不明确时会请你选择。',
        'Use all authorized client tools, choose a workspace and act automatically. Enabled Bots on this account can exchange messages, delegate tasks and report results. You choose when the project is unclear.')
      : copy('按自定义设置执行。可在工作区与权限中指定目录，在连接与协作中选择协作对象。',
        'Use custom permissions. Choose a folder in Workspace & permissions and collaborators in Connections & collaboration.')}</p>
  </div>;
}

export function Permissions({value, root, system, list, change}: Props) {
  const copy = useCopy();
  const id = useId();
  const current = modeOf(value);
  const options = labels(copy);

  function choose(workspace: string) {
    if (workspace === value.workspace) return;
    change(moveWorkspace(value,workspace), false);
  }
  function approve(approval_mode: BotApprovalMode) {
    change({
      approval_mode,
      preapproved: value.preapproved.filter(isMcp),
      ...(approval_mode === 'read_only' ? { allow_network:false } : {}),
    }, approval_mode === 'auto');
  }

  return <>
    <Autonomy value={value} change={change}/>
    {value.autonomous ? <p>{copy('如需固定工作区、设置只读或限制协作对象，请关闭自主执行。',
      'Turn off autonomous mode to pin a folder, use read-only access or limit collaboration.')}</p> : <>
    <WorkspaceFolder workspace={value.workspace} root={root} system={system} list={list} choose={choose} />
    <fieldset className="bot-permission bot-modes" disabled={!value.workspace}>
      <legend>{copy('审批方式', 'Approval mode')}</legend>
      {!current && <div className="bot-alert">
        <strong>{copy('沿用原设置', 'Keep existing settings')}</strong>
        <p>{copy('此 Bot 有自定义工作区权限。选择下方任一方式会替换原权限。', 'Selecting a mode will replace this Bot’s custom workspace permissions.')}</p>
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
