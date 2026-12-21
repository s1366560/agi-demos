import { checkpointHints } from './budget';
import { createContext, useContext, useState } from 'react';
import { CircleAlert } from 'lucide-react';

import { useCopy } from './shared';
import type { FailureInfo } from '@agistack/plugin-contracts/generated/FailureInfo';
import type { ClientPluginViewProps } from '@agistack/plugin-ui-sdk';

type OpenSettings = ClientPluginViewProps['host']['onOpenSettings'];
export const BotSettings = createContext<OpenSettings | undefined>(undefined);

const messages: Record<string, readonly [string,string]> = {
  ...checkpointHints,
  NO_DECISION_CALL: ['模型没有返回结构化决策。请查看已保存的进度。','No structured decision was returned. Check the saved progress.'],
  MULTIPLE_DECISION_CALLS: ['模型一次返回了多个决策，本步未派发操作。请核对已有记录。','Multiple decisions were returned. No action was dispatched in this step. Review the existing records.'],
  MODEL_BINDING_CHANGED: ['模型配置已变化。请核对当前模型和已完成的工作后再继续。','The model binding changed. Check the selected model and prior work before continuing.'],
  REQUIRED_REVIEW_MISSING: ['还缺必需的复核结果。请先核对已收到的记录，重试时仍需补齐复核。', 'A required review is missing. Check the existing replies before retrying. The missing review will still be required.'],
  ACP_ENDPOINT_UNAVAILABLE: ['ACP 执行者未启动。请检查端点和连接权限。', 'ACP agent not started. Check endpoint access.'],
  ACP_SNAPSHOT_REJECTED: ['ACP 执行者未启动。请缩小文件选择范围，检查文本格式和目录权限。', 'ACP agent not started. Check file sizes, text format and folder access.'],
  ACP_SELECTION_CHANGED: ['ACP 执行者未启动。请重新确认所选文件和连接授权。','ACP agent not started. Review the selected files and endpoint permissions.'],
  DECISION_FAILED: ['这次决策未完成，已保留之前的记录。请查看任务中的进展和回执。', 'The decision failed. Check the task for progress and saved receipts.'],
  CONTROL_TARGET_REQUIRED: ['请先选择目标任务。尚未执行操作。', 'Choose the intended task. No action taken.'],
  SSRF_DENIED: ['模型连接被网络安全策略阻止。检查服务商地址和网络设置后再重试。', 'Network policy blocked the model. Check your provider endpoint and network settings.'],
  AUTH_ERROR: ['模型凭据无效，请检查服务商设置。','Check the credentials for this model provider.'],
  INSUFFICIENT_QUOTA: ['模型额度不足。请检查服务商账户。', 'Model quota exhausted. Check the provider account.'],
  RATE_LIMITED: ['服务商限制了请求频率，请稍后再试。','The provider is rate limiting requests. Try again later.'],
  MODEL_REFUSAL: ['模型拒绝了这次请求。', 'The model declined this request.'],
  FIRST_TOKEN_TIMEOUT: ['等待模型首次输出超时。', 'The model timed out before responding.'],
  STREAM_IDLE_TIMEOUT: ['模型在回答过程中停止输出。','The model stopped responding during generation.'],
  STREAM_INTERRUPTED: ['模型输出中断，未收到完整结果。','The model response was interrupted.'],
  INVALID_STREAM: ['模型响应格式异常，无法确认完成。','The model returned an invalid stream.'],
  OUTPUT_LIMIT: ['模型输出达到长度限制，结果不完整。','The model reached its output limit.'],
  INCOMPLETE_TOOL_CALL: ['工具参数不完整，此次调用未发出。','Incomplete tool arguments. This call did not run.'],
  CONTEXT_WINDOW_EXCEEDED: ['超出上下文限制，请缩短输入。','Context limit reached. Shorten the input.'],
};

export function failureHint(failure?: FailureInfo): readonly [string,string] {
  if (failure?.effect === 'unknown') return [
    '操作可能已执行。请先核对任务记录和实际结果。', 'This action may have run. Check the task records and outcome first.',
  ];
  return failure && Object.hasOwn(messages,failure.code) ? messages[failure.code]
    : ['任务未完成。请核对已保存的进度和操作记录。', 'Task incomplete. Check saved progress and task records.'];
}

export function FailureNotice({ failure, compact }: {failure?: FailureInfo; compact?: boolean}) {
  const copy = useCopy();
  const settings = useContext(BotSettings);
  const [copied, setCopied] = useState<'ok' | 'failed'>();
  const network = failure?.code === 'SSRF_DENIED';
  const known = failure && Object.hasOwn(messages,failure.code);
  const open = known && settings && (network || failure.domain === 'model') && failure.actions.includes('open_settings');
  const diagnostic = known && /^(NET-[A-F0-9]{16}|[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12})$/i.test(failure.diagnostic_id)
    ? failure.code + ' ' + failure.diagnostic_id : undefined;
  return <section className="bot-failure bot-row bot-wrap" role="status">
    <CircleAlert size={15} aria-hidden="true" />
    <span className="bot-text">{copy(...failureHint(failure))}</span>
    {open && <button className="btn sm" onClick={() => settings(network ? 'network' : 'models')}>
      {network ? copy('检查网络设置','Check network settings') : copy('模型设置','Model settings')}</button>}
    {!compact && diagnostic && <details>
      <summary>{copy('查看诊断','View diagnostic')}</summary>
      <code className="bot-text">{diagnostic}</code>
      {navigator.clipboard && <button className="btn sm" onClick={() => {
        void navigator.clipboard.writeText(diagnostic).then(() => setCopied('ok')).catch(() => setCopied('failed'));
      }}>{copied === 'ok' ? copy('已复制','Copied') : copy('复制诊断编号','Copy diagnostic ID')}</button>}
      {copied === 'failed' && <span role="alert">{copy('无法复制，请手动选择。','Could not copy. Select the ID manually.')}</span>}
    </details>}
  </section>;
}
