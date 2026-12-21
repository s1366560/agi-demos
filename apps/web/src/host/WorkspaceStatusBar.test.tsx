import { act, cleanup, fireEvent, render, renderHook, screen } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import {
  useWorkspaceStatusEvents,
  WorkspaceStatusBar,
} from '@/host/WorkspaceStatusBar';
import { localeRuntime } from '@/i18n/localeRuntime';
import { hostEventStream } from '@/services/hostEventStream';
import type { EventStreamFrameDto } from '@/generated/EventStreamFrameDto';

describe('WorkspaceStatusBar', () => {
  afterEach(() => {
    cleanup();
    vi.restoreAllMocks();
    act(() => localeRuntime.setLocale('en'));
  });

  it('renders Live, Reconnecting, Auth Expired, Execution Target, and Attention Queue pills', () => {
    vi.spyOn(hostEventStream, 'getConnectionState').mockReturnValue('live');
    vi.spyOn(hostEventStream, 'onConnectionState').mockImplementation((cb) => {
      cb('live');
      return () => {};
    });

    const onJump = vi.fn();
    const { rerender } = render(
      <WorkspaceStatusBar
        profile="desktop"
        runtimeConnected={true}
        hasHealth={true}
        unavailableCount={0}
        onJumpToView={onJump}
      />,
    );

    expect(screen.getByTestId('workspace-connection-pill')).toHaveTextContent('Live');
    expect(screen.getByTestId('workspace-execution-target')).toHaveTextContent('Local Desktop');
    expect(screen.getByTestId('workspace-attention-pill')).toHaveTextContent('All clear');

    rerender(
      <WorkspaceStatusBar
        profile="cloud"
        runtimeConnected={false}
        hasHealth={true}
        unavailableCount={1}
        executionTarget={{ mode: 'remote', label: 'MacBook-Pro' }}
        attentionItems={[{ id: 'apr-1', viewId: 'agistack.orchestration:schedules' }]}
        onJumpToView={onJump}
      />,
    );

    expect(screen.getByTestId('workspace-connection-pill')).toHaveTextContent('Reconnecting');
    expect(screen.getByTestId('workspace-execution-target')).toHaveTextContent('Target: MacBook-Pro');
    expect(screen.getByTestId('workspace-attention-pill')).toHaveTextContent('2 pending');

    fireEvent.click(screen.getByTestId('workspace-attention-pill'));
    expect(onJump).toHaveBeenCalledWith('agistack.orchestration:schedules');
  });

  it('tracks approval/failure attention events and sandbox target changes from multiplexed SSE frames', () => {
    const { result } = renderHook(() => useWorkspaceStatusEvents('desktop'));
    expect(result.current.executionTarget.mode).toBe('local');
    expect(result.current.attentionItems).toHaveLength(0);

    const frame = (topic: string, payload: Record<string, unknown>): EventStreamFrameDto => ({
      seq: 1,
      event_id: 'evt-1',
      trace_id: 'trace-1',
      topic,
      source_plugin: 'agistack.tools-workspace',
      tenant_id: 'default',
      payload,
      timestamp_ms: 1000,
    });

    act(() => {
      result.current.handleStatusFrame(frame('sandbox.config.updated', { backend: 'docker' }));
      result.current.handleStatusFrame(frame('approval.requested', { approval_call_id: 'call-9' }));
    });
    expect(result.current.executionTarget.mode).toBe('cloud');
    expect(result.current.attentionItems).toEqual([
      { id: 'call-9', viewId: 'agistack.agent-runtime:chat' },
    ]);

    act(() => {
      result.current.handleStatusFrame(frame('approval.resolved', { approval_call_id: 'call-9' }));
    });
    expect(result.current.attentionItems).toHaveLength(0);
  });
});
