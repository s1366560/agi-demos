import { PageActions } from './recovery';
import { checkpointHintKeys } from './budget';
import { createContext, useContext, useState } from 'react';
import { CircleAlert } from 'lucide-react';

import { lookupBotMessage, useBotI18n, type BotMessageKey } from './i18n';
import type { FailureInfo } from '@agistack/plugin-contracts/generated/FailureInfo';
import type { ClientPluginViewProps } from '@agistack/plugin-ui-sdk';

type OpenSettings = ClientPluginViewProps['host']['onOpenSettings'];
export const BotSettings = createContext<OpenSettings | undefined>(undefined);

const failureKeys: Record<string, BotMessageKey> = {
  ...checkpointHintKeys,
  NO_DECISION_CALL: 'bot.failure.NO_DECISION_CALL',
  MULTIPLE_DECISION_CALLS: 'bot.failure.MULTIPLE_DECISION_CALLS',
  MODEL_BINDING_CHANGED: 'bot.failure.MODEL_BINDING_CHANGED',
  REQUIRED_REVIEW_MISSING: 'bot.failure.REQUIRED_REVIEW_MISSING',
  ACP_ENDPOINT_UNAVAILABLE: 'bot.failure.ACP_ENDPOINT_UNAVAILABLE',
  ACP_SNAPSHOT_REJECTED: 'bot.failure.ACP_SNAPSHOT_REJECTED',
  ACP_SELECTION_CHANGED: 'bot.failure.ACP_SELECTION_CHANGED',
  DECISION_FAILED: 'bot.failure.DECISION_FAILED',
  CONTROL_TARGET_REQUIRED: 'bot.failure.CONTROL_TARGET_REQUIRED',
  SSRF_DENIED: 'bot.failure.SSRF_DENIED',
  AUTH_ERROR: 'bot.failure.AUTH_ERROR',
  INSUFFICIENT_QUOTA: 'bot.failure.INSUFFICIENT_QUOTA',
  RATE_LIMITED: 'bot.failure.RATE_LIMITED',
  MODEL_REFUSAL: 'bot.failure.MODEL_REFUSAL',
  FIRST_TOKEN_TIMEOUT: 'bot.failure.FIRST_TOKEN_TIMEOUT',
  STREAM_IDLE_TIMEOUT: 'bot.failure.STREAM_IDLE_TIMEOUT',
  STREAM_INTERRUPTED: 'bot.failure.STREAM_INTERRUPTED',
  INVALID_STREAM: 'bot.failure.INVALID_STREAM',
  OUTPUT_LIMIT: 'bot.failure.OUTPUT_LIMIT',
  INCOMPLETE_TOOL_CALL: 'bot.failure.INCOMPLETE_TOOL_CALL',
  CONTEXT_WINDOW_EXCEEDED: 'bot.failure.CONTEXT_WINDOW_EXCEEDED',
};

export function failureHintKey(failure?: FailureInfo): BotMessageKey {
  if (failure?.effect === 'unknown') return 'bot.failure.unknownEffect';
  return failure && Object.hasOwn(failureKeys, failure.code)
    ? failureKeys[failure.code]
    : 'bot.failure.defaultIncomplete';
}

export function failureHint(failure?: FailureInfo): readonly [string, string] {
  const key = failureHintKey(failure);
  return [lookupBotMessage('zh-CN', key), lookupBotMessage('en', key)];
}

export function FailureNotice({ failure, compact }: { failure?: FailureInfo; compact?: boolean }) {
  const { bt } = useBotI18n();
  const settings = useContext(BotSettings);
  const copy = useContext(PageActions)?.copyDiagnostic ?? navigator.clipboard?.writeText.bind(navigator.clipboard);
  const [copied, setCopied] = useState<'ok' | 'failed'>();
  const network = failure?.code === 'SSRF_DENIED';
  const known = failure && Object.hasOwn(failureKeys, failure.code);
  const open = known && settings && (network || failure.domain === 'model') && failure.actions.includes('open_settings');
  const diagnostic = known && /^(NET-[A-F0-9]{16}|[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12})$/i.test(failure.diagnostic_id)
    ? failure.code + ' ' + failure.diagnostic_id : undefined;
  return <section className="bot-failure bot-row bot-wrap" role="status">
    <CircleAlert size={15} aria-hidden="true" />
    <span className="bot-text">{bt(failureHintKey(failure))}</span>
    {open && <button className="btn sm" onClick={() => settings(network ? 'network' : 'models')}>
      {network ? bt('bot.failure.checkNetworkSettings') : bt('bot.failure.modelSettings')}</button>}
    {!compact && diagnostic && <details>
      <summary>{bt('bot.failure.viewDiagnostic')}</summary>
      <code className="bot-text">{diagnostic}</code>
      {copy && <button className="btn sm" onClick={() => {
        void copy(diagnostic).then(() => setCopied('ok')).catch(() => setCopied('failed'));
      }}>{copied === 'ok' ? bt('bot.failure.copied') : bt('bot.failure.copyDiagnosticId')}</button>}
      {copied === 'failed' && <span role="alert">{bt('bot.failure.copyFailed')}</span>}
    </details>}
  </section>;
}
