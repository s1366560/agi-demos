import { useCallback, useEffect, useRef, useState } from 'react';
import { useI18n, usePluginScope } from '@agistack/plugin-ui-sdk';
import type { PluginUiSdk } from '@agistack/plugin-ui-sdk';
import type { AgentSupervisionRequest } from '@agistack/plugin-contracts/generated/AgentSupervisionRequest';
import type { ScheduleOccurrence } from '@agistack/orchestration-contracts/generated/ScheduleOccurrence';

function Occurrence({ row, busy, submit }: {
  row: ScheduleOccurrence;
  busy: boolean;
  submit: (request: AgentSupervisionRequest) => void;
}) {
  const zh = useI18n().locale === 'zh-CN';
  const [guidance, setGuidance] = useState('');
  const [confirmed, setConfirmed] = useState(false);
  const reserved = row.reserved_supervision_action;
  const target = reserved ? undefined : row.supervision_target;
  const restrictions: Record<string, string> = {
    binding: zh ? '无法核实模型连接，请检查全局模型设置。' : 'Check the model connection in global settings.',
    history: zh ? '无法核实暂停记录，请检查原会话。' : 'Check the pause in the original session.',
    access: zh ? '当前账号缺少模型使用权限。' : 'Model access is required to continue.',
    approval: zh ? '请先处理原会话中的审批。' : 'Resolve the approval in the original session first.',
    effects: zh ? '工具执行结果未确认，请先核查。' : 'Verify the unconfirmed tool outcome first.',
    budget: zh ? '本次任务的预算已用尽。' : 'This run has exhausted its budget.',
  };
  const reason = row.supervision_restriction;
  const labels: Record<AgentSupervisionRequest['action'], string> = {
    reassess: zh ? '重新评估' : 'Reassess',
    skip_once: zh ? '跳过本次监督并重新规划' : 'Skip this check and replan',
    guide: zh ? '提交指导' : 'Send guidance',
    end_task: zh ? '结束本次运行' : 'End this occurrence',
  };
  const actions = (Object.keys(labels) as AgentSupervisionRequest['action'][])
    .filter(action => row.status === 'awaiting_user' && !!row.operation_id && row.revision != null &&
      row.actions?.includes(action) && (!reserved || action===reserved));
  return <article className="sub-card">
    <strong>{row.schedule_id} · {new Date(row.due_ms).toLocaleString()}</strong>
    <p>{row.session_id} · {row.code || row.status || (zh ? '旧记录缺少操作编号，请核对原会话。' : 'No operation ID. Check the original session.')}</p>
    {reason && Object.hasOwn(restrictions, reason) && <p role="status">{restrictions[reason]}</p>}
    {!!actions.length && <p>{zh ? '操作仅影响本次运行，后续计划保留。' : 'The next scheduled occurrence is unchanged.'}</p>}
    {target && <label><input type="checkbox" disabled={busy} checked={confirmed}
      onChange={e => setConfirmed(e.target.checked)} />
      {zh ? '确认改用' : 'Confirm model change to'} {target.provider} / {target.model}
    </label>}
    {!reserved && actions.includes('guide') && <input aria-label={zh ? '本次运行指导' : 'Occurrence guidance'}
      className="text-input" value={guidance} disabled={busy} onChange={e => setGuidance(e.target.value)} />}
    {actions.map(action => <button key={action} type="button" className="btn sm"
      disabled={busy || (!reserved && action === 'guide' && !guidance.trim()) ||
        (action !== 'end_task' && !!target && (!confirmed || !target.binding))}
      onClick={() => submit({
        action, session_id:row.session_id, expected_revision:row.revision!, request_id:crypto.randomUUID(),
        ...(!reserved && action === 'guide' ? {guidance:guidance.trim()} : {}),
        ...(action !== 'end_task' && target ? {confirmed_binding:target.binding} : {}),
      })}>{reserved ? (zh?'恢复已受理的决定':'Resume saved decision') : labels[action]}</button>)}
  </article>;
}

export function OccurrenceReview({sdk}: {sdk: PluginUiSdk}) {
  const zh = useI18n().locale === 'zh-CN';
  const {sessionId,workspaceRevision,workspaceGeneration} = usePluginScope(sdk);
  const [rows,setRows] = useState<ScheduleOccurrence[]>([]);
  const [error,setError] = useState(false);
  const [busy,setBusy] = useState(false);
  const generation = useRef(0);
  const sending = useRef(false);
  const refresh = useCallback(async () => {
    const ticket = ++generation.current;
    setError(false);
    try {
      const result = await sdk.routes.fetch<ScheduleOccurrence[]>('/schedules?review=1');
      if (ticket === generation.current) setRows(result);
    } catch {
      if (ticket === generation.current) setError(true);
    }
  },[sdk.routes]);
  useEffect(() => {
    setRows([]);
    sending.current=false;
    setBusy(false);
    void refresh();
    return () => { generation.current++; };
  },[refresh,sessionId,workspaceRevision,workspaceGeneration]);
  async function handle(row:ScheduleOccurrence,supervision:AgentSupervisionRequest) {
    if (sending.current) return;
    const ticket = ++generation.current;
    sending.current=true;
    setBusy(true);
    try {
      const answer = await sdk.routes.fetch<ScheduleOccurrence>('/schedules?action=supervision',{
        method:'POST',body:JSON.stringify({schedule_id:row.schedule_id,due_ms:row.due_ms,
          operation_id:row.operation_id,current_operation_id:row.current_operation_id,supervision}),
      });
      if (answer.operation_id!==row.operation_id || answer.session_id!==row.session_id ||
          answer.schedule_id!==row.schedule_id || answer.due_ms!==row.due_ms) throw new Error();
      if(ticket===generation.current) {
        setRows(current=>current.map(value=>value===row?answer:value));
        sending.current=false;
        setBusy(false);
        void refresh();
      }
    } catch {
      if (ticket===generation.current) {
        setError(true);
        setRows([]);
        sending.current=false;
        setBusy(false);
      }
    }
  }
  return <section className="card">
    <button className="btn sm" type="button" disabled={busy} onClick={()=>void refresh()}>
      {zh ? '核对待处理的定时运行' : 'Check pending occurrences'}
    </button>
    {error && <p role="alert">{zh ? '未确认结果，请核对原运行。' : 'Check the original occurrence before proceeding.'}</p>}
    {rows.map(row=><Occurrence key={JSON.stringify([row.schedule_id,row.due_ms,row.operation_id,row.current_operation_id,
      row.revision,row.supervision_target,row.reserved_supervision_action])}
      row={row} busy={busy} submit={request=>void handle(row,request)}/>)}
  </section>;
}
