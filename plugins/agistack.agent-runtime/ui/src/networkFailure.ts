import type { SessionEventDto } from '@agistack/plugin-contracts/generated/SessionEventDto';

/** Only a structured error from the last attempt of this failed turn is actionable. */
export function failedAttempt(
  events: readonly SessionEventDto[],
  endIndex: number,
) {
  const end = events[endIndex]?.payload;
  if (end?.type !== 'turn_end' || end.data.reason !== 'error') return;
  for (let index = endIndex - 1; index >= 0; index--) {
    const payload = events[index].payload;
    switch (payload?.type) {
      case 'turn_start':
      case 'turn_end':
      case 'assistant_message':
        return;
      case 'assistant_attempt':
        if (payload.data.turn !== end.data.turn) return;
        return payload.data;
    }
  }
}

export function failedNetworkAttempt(events: readonly SessionEventDto[], endIndex: number) {
  return failedAttempt(events, endIndex)?.network_error;
}

// Legacy WS errors carry no session id. Use their diagnostic id solely for
// de-duplication. Never infer the settings target from a message or a URL.
const terminalNetworkError =
  /^(?:runtime error: llm error: )?SSRF_DENIED: code=(?:synthetic|mixed|denied|dns_error|invalid|revoked); provider=[a-z0-9_-]{1,64}; diag=(NET-[0-9A-F]{16})$/;

export function isTerminalNetworkError(message: string): boolean {
  return terminalNetworkError.test(message);
}

export function coveredByNetworkNotice(
  message: string | null,
  events?: readonly SessionEventDto[],
): boolean {
  if (!message || !events) return false;
  const id = terminalNetworkError.exec(message)?.[1];
  return !!id && events.some((event, index) =>
    event.payload?.type === 'turn_end' && failedNetworkAttempt(events, index)?.diagnostic_id === id,
  );
}
