import { useSyncExternalStore } from 'react';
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

const unavailable = () => Promise.reject(new Error('page_capability_unavailable'));

export const agentService = {
  killSubAgent: unavailable,
  steerSubAgent: unavailable,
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
