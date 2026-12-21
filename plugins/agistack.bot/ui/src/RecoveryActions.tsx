import { Settings, RotateCcw } from 'lucide-react';
import { isActive, nameFor, type BotClient } from './client';
import { contextBlocked } from './budget';
import { useDecision } from './ActionSessions';
import { StateLabel, useCopy, workspaceLabel } from './shared';
import type { BotTask } from '@agistack/bot-contracts/generated/BotTask';
import type { BotReviewObligation } from '@agistack/bot-contracts/generated/BotReviewObligation';
import type { BotDefinition } from '@agistack/bot-contracts/generated/BotDefinition';

interface Props {
  task: BotTask;
  compact?: boolean;
  checkpointRevision?: number;
  tasks: BotTask[];
  control: BotClient['control'];
  bots: BotDefinition[];
  settings: (bot: BotDefinition, area?: 'model' | 'permissions') => void;
  inspect?: (task: BotTask) => void;
  reply: (task: BotTask) => void;
}

export function RecoveryActions({task, tasks, control, bots, settings, reply, compact, checkpointRevision, inspect}: Props) {
  const copy = useCopy();
  const {submit, working} = useDecision(task, control);
  const checkpoint = task.budget_block;
  const bot = bots.find(item => item.id === task.bot_id && !item.archived);
  const blocked = checkpoint && contextBlocked(checkpoint,bot,task.requirements_revision,checkpointRevision);
  const retry = (review?: BotReviewObligation) => {
    // Only a Host assessment can rule out repeated side effects. Keep
    // confirmation for older snapshots and explicitly external reviews.
    if (task.retry_requires_confirmation !== false || (review && !review.target.startsWith('bot:'))) {
      const scope = review ? nameFor(review.target,bots) + ' · ' + review.objective : task.objective;
      const warning = copy('重试可能再次修改文件或触发外部操作。请核对已有结果，确认继续？',
        'Retrying may change files or repeat external actions. Check the previous results before continuing. Retry?');
      if (!window.confirm(scope + '\n' + warning)) return;
    }
    void submit(review ? 'retry_review' : 'retry',review?.review_id);
  };
  if (task.successor_id || !['waiting_input','failed'].includes(task.state)) return null;
  const waiting = task.state === 'waiting_input';
  if (waiting && (task.blocked_tool || task.workspace_choices?.length)) {
    const safe = task.failure?.effect === 'none';
    const reason = task.failure?.code === 'BOT_POLICY_TIMEOUT'
      ? copy('权限校验超时。','The permission check timed out.')
      : task.failure?.code === 'BOT_POLICY_UNAVAILABLE'
        ? copy('当前无法连接权限校验服务。','Permission checks are temporarily unavailable.')
        : task.failure?.code === 'BOT_GRANT'
          ? copy('工具或工作区授权缺失或已变更。','The tool or workspace grant is missing or changed.')
          : copy('当前策略未允许此操作。','The current policy did not allow this operation.');
    return <section className="bot-recovery bot-stack">
      {task.blocked_tool ? <>
        <strong>{copy('需要检查工具权限','Check tool permissions')} · <code>{task.blocked_tool}</code></strong>
        {task.workspace && <code className="bot-text">{workspaceLabel(task.workspace,copy)}</code>}
        <span className="bot-text">{safe
          ? reason + copy('本次操作尚未执行。重新校验通过后将继续原步骤。',
            ' This operation did not run. If the permission check passes, the same step will continue.')
          : copy('操作结果尚未确认，请先核对执行记录。','Check the execution history before continuing.')}</span>
        {task.failure && <code className="bot-text">{task.failure.code} · {task.failure.diagnostic_id}</code>}
      </> : <strong>{copy('请选择本次任务的工作区','Choose a workspace for this task')}</strong>}
      <div className="bot-row bot-wrap">
        {task.blocked_tool ? <>
          {safe && task.revision != null && <button className="btn primary sm" disabled={working}
            onClick={() => void submit('recheck_policy')}>{copy('重新校验并继续','Recheck and continue')}</button>}
          {bot && <button className="btn sm" disabled={working} onClick={() => settings(bot,'permissions')}>
            {copy('检查权限','Review permissions')}</button>}
        </> : task.workspace_choices?.map(choice =>
          <button key={choice.id} className="btn sm" disabled={working || !choice.id || task.revision == null}
            onClick={() => void submit('select_workspace', choice.id)}>{choice.label}</button>)}
        <button className="btn danger sm" disabled={working} onClick={() => void submit('cancel')}>
          {copy('取消任务','Cancel task')}</button>
        {inspect && <button className="btn ghost sm" onClick={() => inspect(task)}>{copy('任务详情','Task details')}</button>}
      </div>
      {working && <small role="status">{copy('正在核对操作回执…','Checking the operation receipt…')}</small>}
    </section>;
  }
  const pending = compact && checkpoint ? [] : task.pending_reviews ?? [];
  if (!waiting && task.once_workspace) return <small className="bot-text">{copy(
    '本次只读授权已结束。请在新请求中重新选择目录。',
    'One-time access has ended. Choose the folder again in a new request.')}</small>;
  if (!waiting && task.failure?.effect === 'unknown') return null;
  const canRetry = !waiting && !task.parent_task_id && !task.control;
  const kind = task.pending_control;
  const select = waiting && (kind === 'status' || kind === 'cancel' || kind === 'append');
  const candidates = select ? tasks.filter(t => task.related_candidates?.includes(t.task_id) &&
    task.conversation_id === t.conversation_id && t.task_id !== task.task_id &&
    task.bot_id === t.bot_id && isActive(t) && !t.control && !t.pending_control && !t.parent_task_id &&
    !t.memory_receipt && (kind !== 'append' || (!t.once_workspace && t.budget_block?.reason !== 'billed')) &&
    (kind === 'status' || !['unknown','cancelling'].includes(t.state))) : [];
  const action = kind === 'status' ? copy('查看进度','Check progress')
    : kind === 'append' ? copy('补充要求','Add requirements') : copy('请求取消','Request cancellation');
  function link(t: BotTask) {
    if (kind === 'cancel' && !window.confirm(t.objective + '\n' +
      copy('确认向此任务发送取消请求？','Send a cancellation request to this task?'))) return;
    void submit('select_target', t.task_id);
  }
  if (!select && !pending.length && !checkpoint && !canRetry) return null;
  return <section className="bot-recovery bot-stack">
    {select && <>
      <strong>{copy('请选择目标任务，尚未执行操作。','Choose a task. No action taken yet.')}</strong>
      {candidates.map(t => <button className="bot-entry" key={t.task_id} disabled={working} onClick={() => link(t)}>
        <span className="bot-row"><strong>{action}</strong><StateLabel state={t.state}/></span>
        <span className="bot-text">{t.objective}</span>
      </button>)}
      {!candidates.length && <span>{copy('当前没有可用的目标，请检查任务列表。','No eligible tasks. Check the task list.')}</span>}
    </>}
    {waiting && checkpoint && <>
      {blocked && <strong>{copy('本轮上下文不足','Context window too small')}</strong>}
      {blocked && <span>{copy('请增大单次请求的上下文窗口，或缩小任务范围。',
        'Increase the context window or narrow the request.')}</span>}
      {(!bot || bot.disabled) && <span>{copy('当前 Bot 不可用。','This Bot is unavailable.')}</span>}
      <div className="bot-row bot-wrap">
        {blocked && bot && <button className="btn sm primary" disabled={working} onClick={() => settings(bot)}>
          <Settings size={14}/>{copy('调整上下文','Change context window')}</button>}
        {!blocked && bot && !bot.disabled && <button className="btn sm primary" disabled={working} onClick={() => void submit('resume_budget')}>
          {copy('继续原任务','Resume from checkpoint')}</button>}
        {blocked && !task.once_workspace && <button className="btn sm" disabled={working} onClick={() => reply(task)}>
          {copy('缩小范围','Reduce scope')}</button>}
      </div>
    </>}
    {pending.map(item => <div className="bot-row bot-wrap" key={item.review_id}>
      <span className="bot-text">{copy('待复核','Pending review')} · {nameFor(item.target,bots)} · {item.objective}</span>
      {waiting && !select && !checkpoint && <button className="btn sm" disabled={working} onClick={() => retry(item)}>
        {copy('重新请求复核','Request review again')}
      </button>}
    </div>)}
    {canRetry && <button className="btn sm" disabled={working} onClick={() => retry()}>
      <RotateCcw size={13}/>{copy('重试', 'Retry')}</button>}
    {canRetry && bot && (task.failure?.domain === 'tool' || task.failure?.domain === 'permission') &&
      <div className="bot-row bot-wrap">
        <button className="btn sm" disabled={working} onClick={() => settings(bot,'permissions')}>
          {copy('检查权限','Review permissions')}</button>
        {inspect && <button className="btn ghost sm" onClick={() => inspect(task)}>{copy('任务详情','Task details')}</button>}
      </div>}
    {working && <small role="status">{copy('正在核对操作回执…','Checking the operation receipt…')}</small>}
  </section>;
}
