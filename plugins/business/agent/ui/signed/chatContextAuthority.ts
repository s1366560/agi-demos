import { useSyncExternalStore } from 'react';
import { controlSubagent } from '@memstack/agent-page-adapter';
import { invoke } from './reviewAuthority';

interface ContextSnapshot {
  compression_level: string;
  from_cache?: boolean;
  messages_in_summary?: number;
  has_summary?: boolean;
  messages_covered_up_to?: number | null;
  summary_schema_version?: number | null;
  summary_tokens?: number;
}

export const agentService = {
  killSubAgent: async (
    conversationId: string,
    subagentId: string,
    options: { expectedRunRevision: number },
  ) => {
    try {
      const receipt = (await controlSubagent({
        action: 'kill_run',
        conversation_id: conversationId,
        run_id: subagentId,
        expected_control_revision: options.expectedRunRevision,
        idempotency_key: crypto.randomUUID(),
      })) as { accepted?: boolean };
      return { accepted: receipt.accepted === true, reason_code: undefined as string | undefined };
    } catch (error) {
      return {
        accepted: false,
        reason_code: error instanceof Error ? error.message : 'control_command_rejected',
      };
    }
  },
  steerSubAgent: async (
    conversationId: string,
    subagentId: string,
    instruction: string,
    options: { expectedRunRevision: number },
  ) => {
    try {
      const receipt = (await controlSubagent({
        action: 'steer',
        conversation_id: conversationId,
        run_id: subagentId,
        instruction,
        expected_control_revision: options.expectedRunRevision,
        idempotency_key: crypto.randomUUID(),
      })) as { accepted?: boolean };
      return { accepted: receipt.accepted === true, reason_code: undefined as string | undefined };
    } catch (error) {
      return {
        accepted: false,
        reason_code: error instanceof Error ? error.message : 'control_command_rejected',
      };
    }
  },
  // The comparison view reads conversations the way the canonical history lists them.
  getConversationMessages: async (conversation_id: string, _project: string, limit: number) => {
    const page = await invoke<{
      messages: {
        id?: string;
        role: string;
        content: string;
        timestamp?: number;
        eventTimeUs?: number;
      }[];
    }>('chat-history', { conversation_id, limit });
    return {
      timeline: page.messages.map((row, index) => ({
        ...row,
        id: row.id ?? `${conversation_id}:${String(index)}`,
        type: row.role,
        timestamp: row.timestamp ?? (row.eventTimeUs ? row.eventTimeUs / 1000 : 0),
      })),
    };
  },
  getContextStatus: (conversation_id: string) =>
    invoke<ContextSnapshot>('chat-project-context', {
      view: 'context-window',
      conversation_id,
    }),
};

function subscribe(listener: () => void) {
  const observer = new MutationObserver(listener);
  observer.observe(document.documentElement, {
    attributes: true,
    attributeFilter: ['class', 'data-theme'],
  });
  return () => observer.disconnect();
}

export function usePageDarkMode() {
  return useSyncExternalStore(subscribe, () => document.documentElement.classList.contains('dark'));
}
export function resolveThemeColor(property: string, fallback = '') {
  return getComputedStyle(document.documentElement).getPropertyValue(property).trim() || fallback;
}
export function useThemeColors<K extends string>(tokens: Record<K, string>) {
  usePageDarkMode();
  return Object.fromEntries(
    Object.entries(tokens).map(([key, property]) => [key, resolveThemeColor(property as string)])
  ) as Record<K, string>;
}
