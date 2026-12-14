import { createContext, useContext, useState } from 'react';
import { CircleAlert } from 'lucide-react';

import { useCopy } from './shared';
import type { FailureInfo } from '@/generated/FailureInfo';
import type { ClientPluginViewProps } from '@/host/PluginUiSdk';

type OpenSettings = ClientPluginViewProps['host']['onOpenSettings'];
export const BotSettings = createContext<OpenSettings | undefined>(undefined);

const messages: Record<string, [string,string]> = {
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

export function FailureNotice({ failure, fallback }: {failure: FailureInfo; fallback: string}) {
  const copy = useCopy();
  const settings = useContext(BotSettings);
  const [copied, setCopied] = useState(false);
  const network = failure.code === 'SSRF_DENIED';
  const message = messages[failure.code];
  return <section className="bot-alert bot-stack" role="status">
    <strong className="bot-row"><CircleAlert size={16} />{copy('任务未完成','Task incomplete')}</strong>
    <span className="bot-text">{message ? copy(...message) : fallback}</span>
    <div className="bot-row bot-wrap">
      {settings && failure.actions.includes('open_settings') && <button className="btn sm"
        onClick={() => settings('models', network ? {
          viewId:'agistack.llm-router:models-config', tab:'network', params:{diagnosticId:failure.diagnostic_id},
        } : undefined)}>{network ? copy('检查网络设置','Check network settings') : copy('模型设置','Model settings')}</button>}
      <details>
        <summary>{copy('查看诊断','View diagnostic')}</summary>
        <code className="bot-text">{failure.code} · {failure.diagnostic_id}</code>
        {navigator.clipboard && <button className="btn sm" onClick={() => {
          void navigator.clipboard.writeText(failure.code + ' ' + failure.diagnostic_id)
            .then(() => setCopied(true)).catch(() => setCopied(false));
        }}>{copied ? copy('已复制','Copied') : copy('复制诊断编号','Copy diagnostic ID')}</button>}
      </details>
    </div>
  </section>;
}
