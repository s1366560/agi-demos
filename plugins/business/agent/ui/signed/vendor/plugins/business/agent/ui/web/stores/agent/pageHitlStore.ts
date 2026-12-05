import { create } from 'zustand';

type Status = 'pending' | 'answered' | 'completed' | 'cancelled';

const answered = (eventType: string) =>
  eventType.endsWith('_answered') ||
  eventType === 'env_var_provided' ||
  eventType === 'permission_replied';

/** Page-local HITL status. Responses go through the chat socket, not a host store. */
export const useUnifiedHITLStore = create<{
  requestStatuses: Map<string, Status>;
  handleSSEEvent: (eventType: string, data: Record<string, unknown>, conversationId: string) => void;
}>((set, get) => ({
  requestStatuses: new Map(),
  handleSSEEvent: (eventType, data) => {
    const requestId = typeof data.request_id === 'string' ? data.request_id : '';
    if (!requestId) return;
    const status: Status = eventType === 'hitl_cancelled' ? 'cancelled' : answered(eventType) ? 'completed' : 'pending';
    const requestStatuses = new Map(get().requestStatuses);
    requestStatuses.set(requestId, status);
    set({ requestStatuses });
  },
}));
