import React from 'react';
import { render, waitFor } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { useClientSlotsBridge } from '@/host/useClientSlotsBridge';
import { hostApiClient, subscribeHostEvents } from '@/services/hostApiClient';
import {
  SlotHost,
  SlotRegistry,
  SlotRegistryProvider,
  SlotSessionProvider,
} from '@/slots/SlotRegistry';
import type { EventStreamFrameDto } from '@/generated/EventStreamFrameDto';

vi.mock('@/services/hostApiClient', () => ({
  hostApiClient: {
    replyClientSlotsInspect: vi.fn().mockResolvedValue({ accepted: true, request_id: 'req-1' }),
  },
  subscribeHostEvents: vi.fn(),
}));

function CrashingWidget(): React.JSX.Element {
  throw new Error('dynamic widget exploded');
}

function BridgeHarness({
  registry,
  sessionId,
}: {
  registry: SlotRegistry;
  sessionId: string | null;
}) {
  useClientSlotsBridge(true, sessionId, registry);
  return (
    <SlotRegistryProvider registry={registry}>
      <SlotSessionProvider value={sessionId}>
        <SlotHost name="conversation.chat.turnTail" props={{}} />
      </SlotSessionProvider>
    </SlotRegistryProvider>
  );
}

describe('useClientSlotsBridge & SlotRegistry.inspectSnapshot', () => {
  afterEach(() => {
    vi.clearAllMocks();
  });

  it('ignores inspections for a named session when no session is open', () => {
    let receive: ((frame: EventStreamFrameDto) => void) | undefined;
    vi.mocked(subscribeHostEvents).mockImplementation((_topics, listener) => {
      receive = listener;
      return () => { receive = undefined; };
    });
    render(<BridgeHarness registry={new SlotRegistry()} sessionId={null} />);
    expect(receive).toBeDefined();
    receive?.({
      seq: 1, event_id: 'ev-1', topic: 'host.ui.client_slots.request', source_plugin: 'host',
      tenant_id: 'default', trace_id: 'tr-1', timestamp_ms: 1000,
      payload: { request_id: 'req-other', session_id: 'sess-other' },
    });
    expect(hostApiClient.replyClientSlotsInspect).not.toHaveBeenCalled();
  });

  it('captures SlotEntryBoundary crash summary and replies to host.ui.client_slots.request', async () => {
    const consoleSpy = vi.spyOn(console, 'error').mockImplementation(() => {});
    try {
      const listenerRef: { current: ((frame: EventStreamFrameDto) => void) | null } = {
        current: null,
      };
      vi.mocked(subscribeHostEvents).mockImplementation((_topics, listener) => {
        listenerRef.current = listener;
        return () => {
          listenerRef.current = null;
        };
      });

      const registry = new SlotRegistry();
      registry.defineSlot('conversation.chat.turnTail', 'list');
      registry.register('conversation.chat.turnTail', {
        id: 'dyn-widget',
        pluginId: 'acme.session-widget',
        rev: 'v1',
        scope: 'session',
        order: 10,
        render: () => <CrashingWidget />,
      });

      render(<BridgeHarness registry={registry} sessionId="sess-42" />);

      await waitFor(() => {
        const snap = registry.inspectSnapshot('sess-42');
        expect(snap.errors).toHaveLength(1);
      });

      // Mismatched session_id must be ignored.
      listenerRef.current?.({
        seq: 1,
        event_id: 'ev-1',
        topic: 'host.ui.client_slots.request',
        source_plugin: 'host',
        tenant_id: 'default',
        trace_id: 'tr-1',
        timestamp_ms: 1000,
        payload: { request_id: 'req-other', session_id: 'sess-other' },
      });
      expect(hostApiClient.replyClientSlotsInspect).not.toHaveBeenCalled();

      // Matching session_id triggers reply with live slots + crash error summary.
      listenerRef.current?.({
        seq: 2,
        event_id: 'ev-2',
        topic: 'host.ui.client_slots.request',
        source_plugin: 'host',
        tenant_id: 'default',
        trace_id: 'tr-2',
        timestamp_ms: 1001,
        payload: { request_id: 'req-42', session_id: 'sess-42' },
      });

      await waitFor(() => {
        expect(hostApiClient.replyClientSlotsInspect).toHaveBeenCalledTimes(1);
      });
      const callArg = vi.mocked(hostApiClient.replyClientSlotsInspect).mock.calls[0][0];
      expect(callArg.request_id).toBe('req-42');
      expect(callArg.session_id).toBe('sess-42');
      expect(callArg.slots).toEqual([
        expect.objectContaining({
          name: 'conversation.chat.turnTail',
          mode: 'list',
          entries: [
            expect.objectContaining({
              id: 'dyn-widget',
              plugin_id: 'acme.session-widget',
              rev: 'v1',
              scope: 'session',
            }),
          ],
        }),
      ]);
      expect(callArg.errors[0]).toMatchObject({
        slot: 'conversation.chat.turnTail',
        entry_id: 'dyn-widget',
        plugin_id: 'acme.session-widget',
        rev: 'v1',
        session_id: 'sess-42',
        message: 'dynamic widget exploded',
      });
    } finally {
      consoleSpy.mockRestore();
    }
  });
});
