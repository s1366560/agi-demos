import { useState } from 'react';
import { useI18n } from '@agistack/plugin-ui-sdk';
import type { WorkflowAgentStep } from '@agistack/workflows-contracts/generated/WorkflowAgentStep';
import type { WorkflowIntervention } from '@agistack/workflows-contracts/generated/WorkflowIntervention';
import type { AgentSupervisionRequest } from '@agistack/plugin-contracts/generated/AgentSupervisionRequest';

export function boundStep(output: string): WorkflowAgentStep | undefined {
  try {
    const value: WorkflowAgentStep = JSON.parse(output);
    if (typeof value?.operation_id === 'string' && value.operation_id &&
        typeof value.status === 'string' && Array.isArray(value.actions)) return value;
  } catch { /* Older checkpoints do not carry a verifiable binding. */ }
}

export function AgentStep({data,session,busy,submit}: {
  data:WorkflowAgentStep;
  session:string;
  busy:boolean;
  submit:(request:WorkflowIntervention)=>void;
}) {
  const zh = useI18n().locale==='zh-CN';
  const [guide,setGuide] = useState('');
  const [confirmed,setConfirmed] = useState(false);
  const reserved=data.reserved_supervision_action;
  const target=reserved ? undefined : data.supervision_target;
  const restrictions: Record<string, string> = {
    binding: zh ? '无法核实模型连接，请检查全局模型设置。' : 'Check the model connection in global settings.',
    history: zh ? '无法核实暂停记录，请检查原会话。' : 'Check the pause in the original session.',
    access: zh ? '当前账号缺少模型使用权限。' : 'Model access is required to continue.',
    approval: zh ? '请先处理原会话中的审批。' : 'Resolve the approval in the original session first.',
    effects: zh ? '工具执行结果未确认，请先核查。' : 'Verify the unconfirmed tool outcome first.',
    budget: zh ? '本次任务的预算已用尽。' : 'This run has exhausted its budget.',
  };
  const reason = data.supervision_restriction;
  const labels:Record<AgentSupervisionRequest['action'],string>={
    reassess:zh?'重新评估':'Reassess',
    guide:zh?'提交指导':'Send guidance',
    skip_once:zh?'跳过本次监督并重新规划':'Skip this check and replan',
    end_task:zh?'结束本次工作流':'End workflow run',
  };
  const actions=(Object.keys(labels) as AgentSupervisionRequest['action'][]).filter(
    action=>data.status==='awaiting_user' && data.revision!=null && data.actions.includes(action) &&
      (!reserved || action===reserved));
  return <>
    <span role="status">{data.code || data.status} · {zh?'后续步骤尚未启动。':'Later steps are waiting.'}</span>
    {reason && Object.hasOwn(restrictions, reason) && <span role="status">{restrictions[reason]}</span>}
    {target && <label>
      <input type="checkbox" disabled={busy} checked={confirmed} onChange={e=>setConfirmed(e.target.checked)}/>
      {zh?'确认改用':'Confirm model change to'} {target.provider} / {target.model}
    </label>}
    {!reserved && actions.includes('guide') && <input className="text-input" aria-label={zh?'步骤指导':'Step guidance'}
      disabled={busy} value={guide} onChange={e=>setGuide(e.target.value)}/>}
    {actions.map(action=><button key={action} className="btn sm" type="button"
      disabled={busy || (!reserved && action==='guide' && !guide.trim()) ||
        (action!=='end_task' && !!target && (!confirmed || !target.binding))}
      onClick={()=>submit({operation_id:data.current_operation_id ?? data.operation_id,supervision:{
        action,session_id:session,expected_revision:data.revision!,request_id:crypto.randomUUID(),
        ...(!reserved && action==='guide'?{guidance:guide.trim()}:{}),
        ...(action!=='end_task' && target?{confirmed_binding:target.binding}:{}),
      } satisfies AgentSupervisionRequest})}>{reserved ? (zh?'恢复已受理的决定':'Resume saved decision') : labels[action]}</button>)}
  </>;
}
