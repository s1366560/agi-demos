import { FileText } from 'lucide-react';

import { nameFor } from './client';
import { useCopy } from './shared';
import { exchangeText } from './exchangeText';

import type { BotDefinition } from '@agistack/bot-contracts/generated/BotDefinition';
import type { BotReadReceipt } from '@agistack/bot-contracts/generated/BotReadReceipt';
import type { BotTask } from '@agistack/bot-contracts/generated/BotTask';

type Lines = [number, number];
function ranges(items: Lines[]) {
  const result: Lines[] = [];
  for (const [first,last] of [...items].sort((a,b) => a[0]-b[0])) {
    if (!Number.isSafeInteger(first) || !Number.isSafeInteger(last) || first < 1 || last < first) continue;
    const prev = result.at(-1);
    if (prev && first <= prev[1]+1) prev[1] = Math.max(prev[1], last);
    else result.push([first,last]);
  }
  return result;
}
function interval(r: BotReadReceipt, count: number): Lines {
  return [r.offset_line, r.offset_line + count - 1];
}
function format(items: Lines[]) {
  return ranges(items).map(([a,b]) => a === b ? String(a) : a + '–' + b).join(', ') || '—';
}
function relative(path: string) {
  return !/^(?:[A-Za-z]:|[/\\~])|(?:^|[/\\])\.\.(?:[/\\]|$)/.test(path) ? path : '';
}

// Keep each actor, root and observed file version distinct. Unknown versions
// never extend another read's coverage. Model coverage uses supplied intervals
// only, because the model may receive a later excerpt before the first lines.
export function readGroups(tasks: BotTask[]) {
  const groups = new Map<string, { actor: string; reads: BotReadReceipt[] }>();
  const files = new Set<string>();
  for (const t of tasks) {
    for (const r of t.read_receipts ?? []) {
      const key = JSON.stringify([r.workspace,r.path,t.target,r.version,r.version ? null : r.call_id]);
      const group = groups.get(key) ?? {actor:t.target, reads:[]};
      if (!group.reads.some(old => old.call_id === r.call_id)) group.reads.push(r);
      groups.set(key,group);
      if (!r.failed && r.returned_lines > 0) files.add(JSON.stringify([r.workspace,r.path]));
    }
  }
  return {groups, count:files.size};
}

export function ReadEvidence({ tasks, bots }: {
  tasks: BotTask[]; bots: BotDefinition[];
}) {
  const copy = useCopy();
  const {groups, count} = readGroups(tasks);
  if (!groups.size) return null;
  return <details className="bot-evidence">
    <summary><FileText size={14}/>{count
      ? copy('已读取 ' + count + ' 个文件', 'Read ' + count + (count === 1 ? ' file' : ' files'))
      : copy('文件读取记录','File read history')}</summary>
    {[...groups].map(([key,{actor,reads}]) => {
      const r = reads[0];
      const successful = reads.filter(item => !item.failed);
      const requested = reads.flatMap(item => item.requested_offset && item.requested_limit
        ? [[item.requested_offset,item.requested_offset + item.requested_limit - 1] as Lines] : []);
      const returned = format(successful.map(item => interval(item,item.returned_lines)));
      const delivered = format(successful.map(item => interval(item,item.delivered_lines)));
      const inputs = successful.flatMap(item => item.model_ranges ?? []);
      const unspecific = successful.some(item => item.model_lines > 0 && !item.model_ranges?.length);
      const workspace = /^[a-f0-9]{64}$/i.test(r.workspace)
        ? copy('工作区','Workspace') + ' · ' + r.workspace.slice(0,6)
        : relative(r.workspace) || copy('工作区','Workspace');
      return <section className="bot-evidence-file" key={key}>
        <strong className="bot-text">{exchangeText(nameFor(actor,bots))} · {workspace}</strong>
        <code className="bot-text" dir="ltr">{relative(r.path) || copy('路径已隐藏','Path hidden')}</code>
        <small className="bot-text">{copy('文件版本','Version')} {r.version || copy('未记录','Not recorded')}</small>
        <dl>
          {!!requested.length && <><dt>{copy('申请行','Requested lines')}</dt><dd>{format(requested)}</dd></>}
          {!!successful.length && <>
          <dt>{copy('工具返回行','Tool returned')}</dt><dd>{returned}</dd>
          <dt>{copy('交付给 Bot','Delivered to Bot')}</dt><dd>{delivered}</dd>
          <dt>{copy('进入模型的行','Sent to model')}</dt><dd>{format(inputs)}
            {unspecific && copy('（部分行号未记录）',' (some ranges unavailable)')}</dd>
          </>}
        </dl>
        {reads.some(item => item.truncated) && <small>{copy('部分内容已截断','Some content was truncated')}</small>}
        {reads.some(item => item.failed) && <small className="bot-read-failed">{copy('有读取未成功','A read failed')}</small>}
      </section>;
    })}
  </details>;
}

export function ReviewProgress({ task, members, bots }: {task: BotTask; members?: BotTask[]; bots: BotDefinition[]}) {
  const copy = useCopy();
  const {requirements_revision:revision, required_reviews:required, satisfied_reviews:satisfied} = task;
  if (!revision && !required) return null;
  const accepted = !task.parent_task_id && !task.control && task.state === 'completed' &&
    !!required && required === satisfied && !task.pending_reviews?.length;
  // An Agent's version advances only on its steering acknowledgement. Unlike
  // a queued event, that version is evidence that the update reached the peer.
  const current = new Set(members?.filter(peer => revision && peer.parent_task_id === task.task_id &&
    peer.requirements_revision === revision && !peer.control).map(peer => peer.target));
  return <div className="bot-row bot-wrap bot-review-summary">
    {!!revision && <span>{accepted ? copy('已按 v' + revision + ' 验收','Accepted against v' + revision)
      : copy('要求','Requirements') + ' v' + revision}</span>}
    {[...current].map(id => {
      const name = exchangeText(nameFor(id,bots));
      return <span key={id}>{copy('已将 v' + revision + ' 传给 ' + name, 'Shared v' + revision + ' with ' + name)}</span>;
    })}
    {!!required && <span>{copy('已满足必需复核','Required reviews satisfied')} {satisfied ?? '—'}/{required}</span>}
  </div>;
}
