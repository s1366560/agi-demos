import { useCallback, useEffect, useRef } from 'react';

import type { EventStreamFrameDto } from '@/generated/EventStreamFrameDto';
import { hostApiClient, subscribeHostEvents } from '@/services/hostApiClient';
import type { SlotRegistry } from '@/slots/SlotRegistry';

export const CLIENT_SLOTS_TOPICS = ['host.ui.client_slots.request'] as const;

/**
 * Listens for `host.ui.client_slots.request` over the Host SSE stream (only
 * active when the caller has `host:events:inspect`) and replies with the live
 * SlotRegistry tree + SlotEntryBoundary render error summaries.
 */
export function useClientSlotsBridge(
  enabled: boolean,
  activeSessionId: string | null,
  slotRegistry: SlotRegistry,
  managedExternally = false,
): (frame: EventStreamFrameDto) => void {
  const activeSessionRef = useRef<string | null>(activeSessionId);
  activeSessionRef.current = activeSessionId;

  const handleFrame = useCallback(
    (frame: EventStreamFrameDto) => {
      if (!enabled || frame.source_plugin !== 'host' || frame.topic !== 'host.ui.client_slots.request') return;
      const requestId =
        typeof frame.payload?.request_id === 'string' ? frame.payload.request_id.trim() : '';
      if (!requestId) return;
      const requestedSession =
        typeof frame.payload?.session_id === 'string' && frame.payload.session_id.trim()
          ? frame.payload.session_id.trim()
          : null;
      const currentSession = activeSessionRef.current;
      if (requestedSession && requestedSession !== currentSession) {
        return;
      }
      const snapshot = slotRegistry.inspectSnapshot(requestedSession ?? currentSession);
      void hostApiClient
        .replyClientSlotsInspect({
          request_id: requestId,
          session_id: snapshot.session_id,
          slots: snapshot.slots,
          errors: snapshot.errors,
        })
        .catch(() => {
          // Best-effort reply; host enforces its own 5000ms timeout.
        });
    },
    [enabled, slotRegistry],
  );

  useEffect(() => {
    if (!enabled || managedExternally) return;
    return subscribeHostEvents(CLIENT_SLOTS_TOPICS, handleFrame);
  }, [enabled, handleFrame, managedExternally]);

  return handleFrame;
}
