import { act, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { useSessionDynamicPlugins } from '@/host/useSessionDynamicPlugins';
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
    approveSessionPlugin: vi.fn().mockResolvedValue({ status: 'mounted' }),
    denySessionPlugin: vi.fn().mockResolvedValue({ status: 'denied' }),
    reportSessionPluginRenderError: vi.fn().mockResolvedValue({ recorded: true, session_id: 's1' }),
    installPlugin: vi.fn().mockResolvedValue({ task_id: 't1' }),
    togglePlugin: vi.fn().mockResolvedValue({ id: 'agistack.observability', enabled: true }),
  },
  subscribeHostEvents: vi.fn(),
}));

function Harness({
  registry,
  sessionId,
  onNotify,
  onAssemblyChanged,
}: {
  registry: SlotRegistry;
  sessionId: string;
  onNotify: (msg: string) => void;
  onAssemblyChanged: () => Promise<void>;
}) {
  useSessionDynamicPlugins(true, sessionId, registry, onNotify, onAssemblyChanged);
  return (
    <SlotRegistryProvider registry={registry}>
      <SlotSessionProvider value={sessionId}>
        <SlotHost name="conversation.composer" props={{ sessionId }}>
          <div data-testid="composer-base">composer</div>
        </SlotHost>
        <SlotHost name="conversation.chat.turnTail" props={{ sessionId }} />
      </SlotSessionProvider>
    </SlotRegistryProvider>
  );
}

describe('useSessionDynamicPlugins (Section 3.6.2 & 3.6.3)', () => {
  afterEach(() => {
    vi.clearAllMocks();
  });

  it('approves, mounts, revises, disposes session dynamic plugins and confirms recommendation ActionCards', async () => {
    let listener: ((frame: EventStreamFrameDto) => void) | null = null;
    vi.mocked(subscribeHostEvents).mockImplementation((_topics, cb) => {
      listener = cb;
      return () => {
        listener = null;
      };
    });

    const registry = new SlotRegistry();
    registry.defineSlot('conversation.composer', 'chain');
    registry.defineSlot('conversation.chat.turnTail', 'list');
    const onNotify = vi.fn();
    const onAssemblyChanged = vi.fn().mockResolvedValue(undefined);

    render(
      <Harness
        registry={registry}
        sessionId="s1"
        onNotify={onNotify}
        onAssemblyChanged={onAssemblyChanged}
      />,
    );

    // 1. Propose session dynamic plugin v1 -> approval card in conversation.composer
    act(() => {
      listener?.({
        seq: 1,
        event_id: 'e1',
        topic: 'host.session_plugin.proposed',
        source_plugin: 'host',
        tenant_id: 'default',
        trace_id: 'tr1',
        timestamp_ms: 1000,
        payload: {
          plugin_id: 'acme.dyn',
          rev: 'v1',
          session_id: 's1',
          title: 'Dynamic Chart',
          description: 'Renders chart',
          tools: ['chart_calc'],
          ui_slot: {
            slot: 'conversation.chat.turnTail',
            entry_id: 'chart-entry',
            html: '<p>v1</p>',
          },
        },
      });
    });

    await waitFor(() => {
      expect(screen.getByTestId('session-plugin-approval-card')).toBeTruthy();
    });
    fireEvent.click(screen.getByTestId('session-plugin-approve-btn'));
    expect(hostApiClient.approveSessionPlugin).toHaveBeenCalledWith('s1', {
      plugin_id: 'acme.dyn',
      rev: 'v1',
      reason: null,
    });

    // 2. Mounted event mounts sandboxed iframe and removes approval card
    act(() => {
      listener?.({
        seq: 2,
        event_id: 'e2',
        topic: 'host.session_plugin.mounted',
        source_plugin: 'host',
        tenant_id: 'default',
        trace_id: 'tr2',
        timestamp_ms: 1001,
        payload: {
          plugin_id: 'acme.dyn',
          rev: 'v1',
          session_id: 's1',
          title: 'Dynamic Chart',
          description: 'Renders chart',
          tools: ['chart_calc'],
          ui_slot: {
            slot: 'conversation.chat.turnTail',
            entry_id: 'chart-entry',
            html: '<p>v1</p>',
          },
        },
      });
    });

    await waitFor(() => {
      const iframe = screen.getByTestId('session-plugin-iframe');
      expect(iframe.getAttribute('data-rev')).toBe('v1');
      expect(screen.queryByTestId('session-plugin-approval-card')).toBeNull();
    });

    // 3. Render error reported to Host for next Agent turn
    act(() => {
      registry.recordRenderError({
        slot: 'conversation.chat.turnTail',
        entry_id: 'chart-entry',
        plugin_id: 'acme.dyn',
        rev: 'v1',
        session_id: 's1',
        error_name: 'TypeError',
        message: 'chart data undefined',
        timestamp_ms: 1002,
      });
    });
    expect(hostApiClient.reportSessionPluginRenderError).toHaveBeenCalledTimes(1);

    // 4. Session disposal unmounts iframe
    act(() => {
      listener?.({
        seq: 3,
        event_id: 'e3',
        topic: 'host.session_plugin.disposed',
        source_plugin: 'host',
        tenant_id: 'default',
        trace_id: 'tr3',
        timestamp_ms: 1003,
        payload: { session_id: 's1', disposed_count: 1 },
      });
    });
    await waitFor(() => {
      expect(screen.queryByTestId('session-plugin-iframe')).toBeNull();
    });

    // 5. Plugin recommendation ActionCard triggers Host togglePlugin on confirmation
    act(() => {
      listener?.({
        seq: 4,
        event_id: 'e4',
        topic: 'host.plugin.recommended',
        source_plugin: 'host',
        tenant_id: 'default',
        trace_id: 'tr4',
        timestamp_ms: 1004,
        payload: {
          recommendation_id: 'rec-1',
          session_id: 's1',
          plugin_id: 'agistack.observability',
          title: 'Observability',
          reason: 'Inspect live telemetry',
          action: 'enable',
          permissions: [],
        },
      });
    });
    await waitFor(() => {
      expect(screen.getByTestId('plugin-recommendation-card')).toBeTruthy();
    });
    fireEvent.click(screen.getByTestId('plugin-recommend-confirm-btn'));
    await waitFor(() => {
      expect(hostApiClient.togglePlugin).toHaveBeenCalledWith('agistack.observability', {
        enabled: true,
      });
      expect(onAssemblyChanged).toHaveBeenCalledTimes(1);
    });
  });
});
