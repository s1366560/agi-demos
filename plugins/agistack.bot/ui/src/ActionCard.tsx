import { useDecision } from './ActionSessions';
import { Check, ShieldAlert } from 'lucide-react';

import { nameFor, type BotClient } from './client';
import { useCopy } from './shared';
import { FileComparison } from './FileComparison';

import type { BotDefinition } from '@agistack/bot-contracts/generated/BotDefinition';
import type { BotOutcome } from '@agistack/bot-contracts/generated/BotOutcome';
import type { BotTask } from '@agistack/bot-contracts/generated/BotTask';

function ApprovalBody({ task }: { task: BotTask }) {
  const copy = useCopy();
  const file = task.changes?.find(item => item.status === 'pending');
  if (file && (!task.approval || task.approval.kind === 'file')) return <>
    <strong>{copy('写入文件', 'Write file')} · <code dir="ltr">{file.path}</code></strong>
    <FileComparison file={file} />
    <small>{copy('仅审批此文件。原文件发生变化时将停止写入。',
      'This decision applies to this file only. A version conflict will block the write.')}</small>
  </>;
  if (task.approval?.kind === 'tool' || (!task.approval && task.target.startsWith('bot:'))) {
    try {
      const grant = task.approval ?? JSON.parse(task.approval_text);
      if (typeof grant.tool === 'string' && grant.arguments && typeof grant.workspace === 'string') {
        return <>
          <div className="bot-row bot-wrap">
            <code>{grant.tool}</code>
            {grant.workspace && !grant.tool.startsWith('mcp__') && <code>{grant.workspace}</code>}
            {grant.tool === 'bash' && <span className="pill warn">
              {grant.network ? copy('允许联网', 'Network on') : copy('禁止联网', 'Network off')}</span>}
          </div>
          <pre>{task.approval ? task.approval.arguments : JSON.stringify(grant.arguments, null, 2)}</pre>
          <details><summary>{copy('完整调用参数', 'Full request')}</summary>
            <pre>{task.approval_text}</pre></details>
        </>;
      }
    } catch { /* Unstructured approval details are shown verbatim. */ }
  }
  return <pre>{task.approval_text}</pre>;
}

export function ActionCard({ task, control, bots }: { task: BotTask; bots: BotDefinition[]; control: BotClient['control'] }) {
  const copy = useCopy();
  const {text:result, outcome, working, patch, submit} = useDecision(task, control);
  const choices: [BotOutcome,string][] = [
    ['verified', copy('已执行，结果符合要求','Executed and verified')],
    ['unsatisfactory', copy('已执行，结果不符合要求','Executed but unsatisfactory')],
    ['not_executed', copy('已确认没有执行','Confirmed not executed')],
    ['uncertain', copy('仍然无法确认','Still uncertain')],
  ];
  const approval = task.state === 'waiting_approval';
  const details = task.approval;
  const question = approval && (details ? details.kind === 'question' :
    task.approval_text.split('\n')[0].trim() === 'ask_user');
  const supported = !details || (details.target === task.target && (
    details.kind === 'peer' || details.kind === 'question' ||
    (details.kind === 'file' && task.changes?.some(item => item.status === 'pending')) ||
    (details.kind === 'tool' && details.tool && details.arguments && typeof details.workspace === 'string')));
  if (!approval && task.state !== 'unknown') return null;
  return <section className="bot-alert bot-stack">
    <strong className="bot-row"><ShieldAlert size={16} />
      {approval ? copy('需要你的审批', 'Approval needed') : copy('需要核对执行结果', 'Verify the outcome')}
    </strong>
    <span>{nameFor(task.target, bots)} · {task.objective}</span>
    {approval && !supported && <small role="alert">{copy('无法确认操作类型或目标，请刷新或拒绝。',
      'Cannot verify the operation or target. Refresh or deny this request.')}</small>}
    {working && <small role="status">{copy('正在核对操作回执…','Checking the operation receipt…')}</small>}
    {approval ? <ApprovalBody task={task} /> : <pre>{task.result || task.progress}</pre>}
    {question && <textarea className="text-area" placeholder={copy('输入回复', 'Enter your answer')}
      value={result} disabled={working} onChange={e => patch({text:e.target.value})} />}
    {approval ? <div className="bot-row">
      <button className="btn primary sm" disabled={working || !supported || !task.approval_id || (question && !result.trim())}
        onClick={() => void submit('approve')}><Check size={14} />{question ? copy('提交回复', 'Send answer') : copy('仅批准本次', 'Approve once')}</button>
      <button className="btn ghost sm" disabled={working} onClick={() => void submit('deny')}>{copy('拒绝', 'Deny')}</button>
    </div> : <>
      {task.tracking_stopped && <small>{copy('已停止跟进，执行结果仍然未知。','Tracking stopped. Outcome still unknown.')}</small>}
      <fieldset className="bot-outcome">
        <legend>{copy('选择已核实的情况','Choose the verified outcome')}</legend>
        {choices.map(([id,label]) => <label className="bot-row bot-check" key={id}>
          <input type="radio" disabled={working} checked={outcome === id} onChange={() => patch({outcome:id})} />{label}
        </label>)}
      </fieldset>
      <textarea className="text-area" placeholder={copy('核实依据', 'Evidence')}
        value={result} disabled={working} onChange={e => patch({text:e.target.value})} />
      <div className="bot-row bot-wrap">
      {!task.tracking_stopped && <button className="btn sm" disabled={working}
        onClick={() => void submit('stop_tracking')}>{copy('停止跟进','Stop tracking')}</button>}
      <button className="btn primary sm" disabled={working || !outcome || (outcome !== 'uncertain' && !result.trim())}
        onClick={() => void submit('resolve')}>{copy('提交核对结果', 'Confirm outcome')}</button>
      </div>
    </>}
  </section>;
}
