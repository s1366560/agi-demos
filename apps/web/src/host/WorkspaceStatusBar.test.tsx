import { act, cleanup, fireEvent, render, renderHook, screen, within } from '@testing-library/react';
import { useState } from 'react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import type { EventStreamFrameDto } from '@/generated/EventStreamFrameDto';
import { localeRuntime } from '@/i18n/localeRuntime';
import { hostEventStream } from '@/services/hostEventStream';
import { NotificationButton, NotificationCenter } from './notifications/NotificationCenter';
import { NotificationStore } from './notifications/store';
import { useWorkspaceStatusEvents, WorkspaceStatusBar } from './WorkspaceStatusBar';

const frame = (topic: string, payload: Record<string, unknown>, source = 'agistack.tools-workspace'): EventStreamFrameDto => ({
  seq: 1,
  event_id: 'evt-1',
  trace_id: 'trace-1',
  topic,
  source_plugin: source,
  tenant_id: 'default',
  payload,
  timestamp_ms: 1000,
});

describe('WorkspaceStatusBar', () => {
  afterEach(() => {
    cleanup();
    vi.restoreAllMocks();
    act(() => localeRuntime.setLocale('en'));
  });

  it('keeps the connection and execution target without a second bell or a pending count', () => {
    vi.spyOn(hostEventStream, 'getConnectionState').mockReturnValue('live');
    const { rerender } = render(<WorkspaceStatusBar profile="desktop" runtimeConnected hasHealth />);
    expect(screen.getByTestId('workspace-connection-pill')).toHaveTextContent('Live');
    expect(screen.getByTestId('workspace-execution-target')).toHaveTextContent('Local Desktop');
    expect(screen.queryByRole('button')).toBeNull();
    expect(screen.queryByTestId('workspace-attention-pill')).toBeNull();

    rerender(<WorkspaceStatusBar profile="cloud" runtimeConnected={false} hasHealth
      executionTarget={{ mode: 'remote', label: 'MacBook-Pro' }} />);
    expect(screen.getByTestId('workspace-connection-pill')).toHaveTextContent('Reconnecting');
    expect(screen.getByTestId('workspace-execution-target')).toHaveTextContent('Target: MacBook-Pro');
  });

  it('opens a workflow approval through the sole notification button and keeps it pending until resolved', () => {
    const store = new NotificationStore();
    const jump = vi.fn();
    const { result } = renderHook(() => useWorkspaceStatusEvents('desktop', store, jump));
    function Shell() {
      const [origin, setOrigin] = useState<HTMLElement | null>(null);
      return <NotificationCenter store={store} origin={origin} onOpen={setOrigin} refresh={vi.fn()}
        assembly={{ active_plugins: [], slots: [], views: [], commands: [], settings_sections: [] }}
        owner="admin" status={[]} view="host:plugins" session={null}>
        <WorkspaceStatusBar profile="desktop" runtimeConnected hasHealth />
        <NotificationButton />
      </NotificationCenter>;
    }
    render(<Shell />);
    const payload = { approval_call_id: 'private-call', error: 'private diagnostics' };
    act(() => {
      result.current.handleStatusFrame(frame('sandbox.config.updated', { backend: 'docker' }));
      result.current.handleStatusFrame(frame('workflow.approval.requested', payload));
      result.current.handleStatusFrame(frame('workflow.approval.requested', payload));
    });
    expect(result.current.executionTarget.mode).toBe('cloud');
    expect(screen.queryByRole('alert')).toBeNull();
    expect(store.read().current).toHaveLength(1);
    const bell = screen.getByRole('button');
    expect(bell).toHaveAccessibleName(/items need attention/);
    fireEvent.click(bell);
    const dialog = within(screen.getByRole('dialog'));
    expect(dialog.getByText('A workflow needs your approval.')).toBeVisible();
    expect(screen.getByRole('dialog')).not.toHaveTextContent(/private/);
    fireEvent.click(dialog.getByRole('button', { name: 'View details' }));
    expect(jump).toHaveBeenCalledExactlyOnceWith('agistack.orchestration:schedules');
    expect(store.read().current).toHaveLength(1);
    act(() => result.current.handleStatusFrame(frame('workflow.approval.resolved', payload)));
    expect(bell).toHaveAccessibleName('Notifications');
    expect(store.read().current).toHaveLength(0);
    expect(store.read().recent).toHaveLength(1);
  });

  it('separates failures, approvals, sources and sessions even when the correlation IDs match', () => {
    const store = new NotificationStore();
    const { result } = renderHook(() => useWorkspaceStatusEvents('desktop', store, vi.fn()));
    const send = result.current.handleStatusFrame;
    const data = { session_id: 's', run_id: '42', approval_call_id: '42' };
    act(() => {
      send(frame('approval.requested', data));
      send(frame('approval.requested', { ...data, session_id: 'other' }));
      send(frame('approval.requested', data, 'other.source'));
      send(frame('workflow.approval.requested', data));
      send(frame('agent.run.failed', data));
      send(frame('approval.requested', { ...data, tenant_id: 'foreign' }));
      send(frame('approval.requested', {}));
    });
    expect(store.read().current).toHaveLength(5);
    act(() => {
      send(frame('agent.turn.completed', { session_id: 's', run_id: '42' }));
      send(frame('approval.resolved', data));
      send(frame('approval.resolved', data));
    });
    expect(store.read().current).toHaveLength(3);
    expect(store.read().recent).toHaveLength(2);
    expect(store.read().current.map(row => row.sessionId).sort()).toEqual(['other', 's', 's']);
    expect(store.read().current.filter(row => row.source === 'other.source')).toHaveLength(1);
  });

  it('retires actions and streams when access changes and uses the latest navigation and locale', () => {
    const first = new NotificationStore();
    const jump = vi.fn();
    const next = vi.fn();
    const initialProps: { store?: NotificationStore; open: typeof jump } = { store: first, open: jump };
    const { result, rerender, unmount } = renderHook(
      ({ store, open }) =>
        useWorkspaceStatusEvents('desktop', store, open),
      { initialProps },
    );
    const issue = frame('agent.run.failed', { run_id: '42' });
    const old = result.current.handleStatusFrame;
    act(() => old(issue));
    expect(first.read().current[0].title).toBe('An agent run failed.');
    rerender({ store: first, open: next });
    act(() => localeRuntime.setLocale('zh-CN'));
    const current = first.read().current[0];
    expect(current.title).toBe('智能体运行失败。');
    current.action?.run();
    expect(next).toHaveBeenCalledExactlyOnceWith('agistack.agent-runtime:chat');
    rerender({ store: undefined, open: next });
    expect(first.read().current).toHaveLength(0);
    const replacement = new NotificationStore();
    rerender({ store: replacement, open: jump });
    act(() => old(issue));
    current.action?.run();
    expect(next).toHaveBeenCalledOnce();
    expect(jump).not.toHaveBeenCalled();
    expect(replacement.read().current).toHaveLength(0);
    act(() => result.current.handleStatusFrame(issue));
    expect(replacement.read().current).toHaveLength(1);
    unmount();
    expect(replacement.read().current).toHaveLength(0);
  });
});
