import { checkpointHintKeys } from './budget';
import { createContext, useContext, useState } from 'react';
import { CircleAlert } from 'lucide-react';

import { useBotI18n, type BotMessageKey } from './i18n';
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

export function FailureNotice({ failure, fallback, compact }: { failure: FailureInfo; fallback: string; compact?: boolean }) {
  const { bt } = useBotI18n();
  const settings = useContext(BotSettings);
  const [copied, setCopied] = useState(false);
  const network = failure.code === 'SSRF_DENIED';
  const messageKey = failureKeys[failure.code];
  return <section className="bot-alert bot-stack" role="status">
    <strong className="bot-row"><CircleAlert size={16} />{bt('bot.failure.taskIncomplete')}</strong>
    <span className="bot-text">{messageKey ? bt(messageKey) : fallback}</span>
    <div className="bot-row bot-wrap">
      {settings && failure.actions.includes('open_settings') && <button className="btn sm"
        onClick={() => settings(network ? 'network' : 'models')}>{network ? bt('bot.failure.checkNetworkSettings') : bt('bot.failure.modelSettings')}</button>}
      {!compact && <details>
        <summary>{bt('bot.failure.viewDiagnostic')}</summary>
        <code className="bot-text">{failure.code} · {failure.diagnostic_id}</code>
        {navigator.clipboard && <button className="btn sm" onClick={() => {
          void navigator.clipboard.writeText(failure.code + ' ' + failure.diagnostic_id)
            .then(() => setCopied(true)).catch(() => setCopied(false));
        }}>{copied ? bt('bot.failure.copied') : bt('bot.failure.copyDiagnosticId')}</button>}
      </details>}
    </div>
  </section>;
}
