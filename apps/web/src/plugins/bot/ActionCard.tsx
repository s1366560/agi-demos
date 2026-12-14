import { useState } from 'react';
import { Check, ShieldAlert } from 'lucide-react';

import { nameFor, type BotClient } from './client';
import { useCopy } from './shared';
import { FileComparison } from './FileComparison';

import type { BotDefinition } from '@/generated/BotDefinition';
import type { BotOutcome } from '@/generated/BotOutcome';
import type { BotTask } from '@/generated/BotTask';

function ApprovalBody({ task }: { task: BotTask }) {
  const copy = useCopy();
  const file = task.changes?.find(item => item.status === 'pending');
  if (file) return <>
    <strong>{copy('写入文件', 'Write file')} · <code dir="ltr">{file.path}</code></strong>
    <FileComparison file={file} />
    <small>{copy('仅审批此文件。原文件发生变化时将停止写入。',
      'This decision applies to this file only. A version conflict will block the write.')}</small>
  </>;
  if (task.target.startsWith('bot:')) {
    try {
      const grant = JSON.parse(task.approval_text);
      if (typeof grant.tool === 'string' && grant.arguments && typeof grant.workspace === 'string') {
        return <>
          <div className="bot-row bot-wrap">
            <code>{grant.tool}</code>
            {grant.workspace && !grant.tool.startsWith('mcp__') && <code>{grant.workspace}</code>}
            {grant.tool === 'bash' && <span className="pill warn">
              {grant.network ? copy('允许联网', 'Network on') : copy('禁止联网', 'Network off')}</span>}
          </div>
          <pre>{JSON.stringify(grant.arguments, null, 2)}</pre>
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
  const [working, setWorking] = useState(false);
  const [result, setResult] = useState(task.state === 'unknown' ? task.evidence ?? '' : '');
  const [outcome, setOutcome] = useState<BotOutcome>();
  const choices: [BotOutcome,string][] = [
    ['verified', copy('已执行，结果符合要求','Executed and verified')],
    ['unsatisfactory', copy('已执行，结果不符合要求','Executed but unsatisfactory')],
    ['not_executed', copy('已确认没有执行','Confirmed not executed')],
    ['uncertain', copy('仍然无法确认','Still uncertain')],
  ];
  async function submit(action: string) {
    setWorking(true);
    await control({
      task_id: task.task_id, action, expected_revision:task.revision, approval_id:task.approval_id ?? undefined,
      text:action === 'stop_tracking' ? undefined : result || undefined, outcome:action === 'resolve' ? outcome : undefined,
    });
    setWorking(false);
  }
  const approval = task.state === 'waiting_approval';
  const question = approval && task.approval_text.split('\n')[0].trim() === 'ask_user';
  if (!approval && task.state !== 'unknown') return null;
  return <section className="bot-alert bot-stack">
    <strong className="bot-row"><ShieldAlert size={16} />
      {approval ? copy('需要你的审批', 'Approval needed') : copy('需要核对执行结果', 'Verify the outcome')}
    </strong>
    <span>{nameFor(task.target, bots)} · {task.objective}</span>
    {approval ? <ApprovalBody task={task} /> : <pre>{task.result || task.progress}</pre>}
    {question && <textarea className="text-area" placeholder={copy('输入回复', 'Enter your answer')}
      value={result} onChange={e => setResult(e.target.value)} />}
    {approval ? <div className="bot-row">
      <button className="btn primary sm" disabled={working || !task.approval_id || (question && !result.trim())}
        onClick={() => void submit('approve')}><Check size={14} />{question ? copy('提交回复', 'Send answer') : copy('仅批准本次', 'Approve once')}</button>
      <button className="btn ghost sm" disabled={working} onClick={() => void submit('deny')}>{copy('拒绝', 'Deny')}</button>
    </div> : <>
      {task.tracking_stopped && <small>{copy('已停止跟进，执行结果仍然未知。','Tracking stopped. Outcome still unknown.')}</small>}
      <fieldset className="bot-outcome">
        <legend>{copy('选择已核实的情况','Choose the verified outcome')}</legend>
        {choices.map(([id,label]) => <label className="bot-row bot-check" key={id}>
          <input type="radio" checked={outcome === id} onChange={() => setOutcome(id)} />{label}
        </label>)}
      </fieldset>
      <textarea className="text-area" placeholder={copy('核实依据', 'Evidence')}
        value={result} onChange={e => setResult(e.target.value)} />
      <div className="bot-row bot-wrap">
      {!task.tracking_stopped && <button className="btn sm" disabled={working}
        onClick={() => void submit('stop_tracking')}>{copy('停止跟进','Stop tracking')}</button>}
      <button className="btn primary sm" disabled={working || !outcome || (outcome !== 'uncertain' && !result.trim())}
        onClick={() => void submit('resolve')}>{copy('提交核对结果', 'Confirm outcome')}</button>
      </div>
    </>}
  </section>;
}
