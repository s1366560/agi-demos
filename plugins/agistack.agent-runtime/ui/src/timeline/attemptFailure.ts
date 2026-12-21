import type { FailureInfo } from '@agistack/plugin-contracts/generated/FailureInfo';
import type { I18nKey } from '../locale';

const REASON_KEYS: Readonly<Record<string, I18nKey>> = {
  STREAM_INTERRUPTED: 'timeline.failure.STREAM_INTERRUPTED',
  STREAM_IDLE_TIMEOUT: 'timeline.failure.STREAM_IDLE_TIMEOUT',
  FIRST_TOKEN_TIMEOUT: 'timeline.failure.FIRST_TOKEN_TIMEOUT',
  INCOMPLETE_TOOL_CALL: 'timeline.failure.INCOMPLETE_TOOL_CALL',
  INVALID_STREAM: 'timeline.failure.INVALID_STREAM',
  OUTPUT_LIMIT: 'timeline.failure.OUTPUT_LIMIT',
  INSUFFICIENT_QUOTA: 'timeline.failure.INSUFFICIENT_QUOTA',
  RATE_LIMITED: 'timeline.failure.RATE_LIMITED',
  AUTH_ERROR: 'timeline.failure.AUTH_ERROR',
  CONTEXT_WINDOW_EXCEEDED: 'timeline.failure.CONTEXT_WINDOW_EXCEEDED',
  EMPTY_RESPONSE: 'timeline.failure.EMPTY_RESPONSE',
  TRANSPORT_FAILED: 'timeline.failure.TRANSPORT_FAILED',
  TLS_FAILED: 'timeline.failure.TLS_FAILED',
};

export function attemptReasonKey(failure: FailureInfo): I18nKey {
  return REASON_KEYS[failure.code] ?? 'timeline.failure.DEFAULT';
}

export function attemptReason(failure: FailureInfo, translate: (key: I18nKey) => string): string {
  return translate(attemptReasonKey(failure));
}
