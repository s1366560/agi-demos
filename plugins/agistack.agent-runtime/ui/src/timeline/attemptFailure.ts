import type { FailureInfo } from '@agistack/plugin-contracts/generated/FailureInfo';

const reasons: Record<string,[string,string]> = {
  STREAM_INTERRUPTED: ['回答中途断开','Response interrupted'],
  STREAM_IDLE_TIMEOUT: ['模型输出停顿超时','The model stopped responding'],
  FIRST_TOKEN_TIMEOUT: ['等待模型首次输出超时','Timed out waiting for model output'],
  INCOMPLETE_TOOL_CALL: ['工具参数不完整，本次调用未执行','Incomplete tool arguments. This call did not run.'],
  INVALID_STREAM: ['模型返回的数据不完整','Invalid model response'],
  OUTPUT_LIMIT: ['已达到模型输出上限','Output limit reached'],
  INSUFFICIENT_QUOTA: ['模型额度不足，请检查账户余额','Check the model account balance'],
  RATE_LIMITED: ['模型请求频率受限，请稍后重试','Model rate limit reached. Try again later.'],
  AUTH_ERROR: ['请检查模型凭据','Check model credentials'],
  CONTEXT_WINDOW_EXCEEDED: ['上下文超过模型限制，请缩短输入或新建会话','Shorten the input or start a new session'],
  EMPTY_RESPONSE: ['模型未返回内容','The model returned no content'],
  TRANSPORT_FAILED: ['无法连接模型服务','Unable to reach the model service'],
  TLS_FAILED: ['无法验证模型服务的证书','Cannot verify the model service certificate'],
};
export function attemptReason(failure: FailureInfo, zh: boolean) {
  return reasons[failure.code]?.[zh ? 0 : 1] ?? (zh ? '模型请求失败' : 'Model request failed');
}
