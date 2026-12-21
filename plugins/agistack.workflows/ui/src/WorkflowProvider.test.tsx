import '@testing-library/jest-dom/vitest';
import { expect, it, vi } from 'vitest';
import { createTestUiSdk } from '@agistack/plugin-testkit/ui';
import type { PluginNotice } from '@agistack/plugin-ui-sdk';
import { act, render, screen, waitFor } from '@testing-library/react';
import { WorkflowPanel } from './WorkflowPanel';
import { WorkflowProvider } from './WorkflowProvider';

const hostRuntime = {
  notify: vi.fn(), navigate: vi.fn(), setConnectionStatus: vi.fn(),
  setRuntimeError: vi.fn(), setActiveScopeKey: vi.fn(),
};

it('reopens the verified workflow from a sanitized notice and clears it on recovery', async () => {
  let active = true;
  let reconnect!: () => void;
  const publishNotice = vi.fn<(n: PluginNotice) => void>();
  const withdrawNotice = vi.fn();
  const navigate = vi.fn();
  const fetch = vi.fn(async (path: string, _init?: RequestInit) => {
    if (path.includes('view=attention')) return active ? [{ run_id: 'run-private', status: 'failed' }] : [];
    if (path.includes('run_id=')) return {
      workflow_id: 'wf', run_id: 'run-private', session_id: 's', status: 'failed',
      steps: [{ step_id: 'step-1', kind: 'agent_prompt', status: 'failed', output: 'private /path token' }]
    };
    return [];
  });
  const scope = createTestUiSdk('agistack.workflows', { scope: { sessionId: 's', locale: 'zh-CN' }, ui: { publishNotice, withdrawNotice, navigate }, fetch });
  const runtime = { ...hostRuntime, onReconnect: (fn: () => void) => { reconnect = fn; return () => { }; } };
  const wrapper = (show: boolean) => <WorkflowProvider sdk={scope.sdk} hostRuntime={runtime}>{show && <WorkflowPanel />}</WorkflowProvider>;
  const { rerender } = render(wrapper(false));
  await waitFor(() => expect(publishNotice).toHaveBeenCalledTimes(1));
  const notice = publishNotice.mock.calls[0][0];
  expect(notice).toMatchObject({ sessionId: 's', suppressWhenVisible: true, viewId: 'agistack.orchestration:schedules' });
  expect(JSON.stringify(notice)).not.toContain('private');
  await act(async () => notice.action?.run());
  expect(navigate).toHaveBeenCalledWith(notice.viewId);
  rerender(wrapper(true));
  expect(await screen.findByText('step-1')).toBeInTheDocument();
  expect(screen.queryByText(/private \/path/)).toBeNull();
  active = false;
  await act(async () => reconnect());
  expect(withdrawNotice).toHaveBeenCalledWith(notice.id, 'resolved');
  await act(async () => scope.setScope({ sessionId: 'other' }));
  await act(async () => notice.action?.run());
  expect(navigate).toHaveBeenCalledTimes(1);
  expect(screen.queryByText('step-1')).toBeNull();
  expect(fetch.mock.calls.every(([, init]) => !init?.method)).toBe(true);
});

it('keeps a late failure after leaving the workflow page and never resends the operation', async () => {
  let finish!: (result: unknown) => void;
  let checked = false;
  const publishNotice = vi.fn<(n: PluginNotice) => void>();
  const fetch = vi.fn(async (path: string, init?: RequestInit) => {
    if (init?.method === 'POST') return new Promise(resolve => { finish = resolve; });
    if (path.includes('view=attention')) {
      checked = true;
      return [];
    }
    return [{ id: 'wf', name: 'Test flow', step_count: 1 }];
  });
  const scope = createTestUiSdk('agistack.workflows', { scope: { sessionId: 's' }, ui: { publishNotice }, fetch });
  const wrapper = (show: boolean) => <WorkflowProvider sdk={scope.sdk} hostRuntime={hostRuntime}>{show && <WorkflowPanel />}</WorkflowProvider>;
  const { rerender } = render(wrapper(true));
  const run = await screen.findByRole('button', { name: 'Run' });
  expect(checked).toBe(true);
  act(() => run.click());
  rerender(wrapper(false));
  await act(async () => finish({
    workflow_id: 'wf', run_id: 'sensitive', session_id: 's', status: 'failed',
    steps: [{ status: 'failed', output: 'private error' }]
  }));
  expect(publishNotice).toHaveBeenCalledTimes(1);
  expect(JSON.stringify(publishNotice.mock.calls)).not.toMatch(/private|sensitive/);
  expect(fetch.mock.calls.filter(([, init]) => init?.method === 'POST')).toHaveLength(1);
});

it('keeps a workflow notice actionable only while its hosting view is available', async () => {
  const publishNotice = vi.fn<(n: PluginNotice) => void>();
  const navigate = vi.fn();
  const { sdk } = createTestUiSdk('agistack.workflows', {
    scope: { sessionId: 's' },
    ui: { publishNotice, navigate }, fetch: async () => [{ run_id: 'r', status: 'failed' }]
  });
  const view = (available: boolean) => {
    const runtime = { ...hostRuntime, isViewAvailable: () => available };
    return <WorkflowProvider sdk={sdk} hostRuntime={runtime}>{null}</WorkflowProvider>;
  };
  const { rerender } = render(view(true));
  await waitFor(() => expect(publishNotice).toHaveBeenCalledTimes(1));
  const old = publishNotice.mock.calls[0][0];
  expect(old.action).toBeDefined();
  rerender(view(false));
  await waitFor(() => expect(publishNotice.mock.calls.at(-1)?.[0].action).toBeUndefined());
  await act(async () => old.action?.run());
  expect(navigate).not.toHaveBeenCalled();
});

it('removes a visible execution record on access revocation without marking it recovered', async () => {
  const publishNotice = vi.fn<(n: PluginNotice) => void>();
  const withdrawNotice = vi.fn();
  let reconnect!: () => void;
  let denied = false;
  const fetch = vi.fn(async (path: string) => {
    if (denied) throw Object.assign(Error('private error'), { status: 403 });
    if (path.includes('view=attention')) return [{ run_id: 'wf-1', status: 'interrupted' }];
    if (path.includes('run_id=wf-1')) return {
      run_id: 'wf-1', workflow_id: 'wf', session_id: 's', status: 'interrupted',
      steps: [{ step_id: 'step-1', status: 'completed', kind: 'agent_prompt', output: 'Authorized prefix' }]
    };
    return [];
  });
  const { sdk } = createTestUiSdk('agistack.workflows', { scope: { sessionId: 's' }, ui: { publishNotice, withdrawNotice }, fetch });
  const runtime = { ...hostRuntime, onReconnect: (fn: () => void) => { reconnect = fn; return () => { }; } };
  render(<WorkflowProvider sdk={sdk} hostRuntime={runtime}><WorkflowPanel /></WorkflowProvider>);
  const open = await screen.findByRole('button', { name: 'View details' });
  act(() => open.click());
  await screen.findByText('Authorized prefix');
  denied = true;
  withdrawNotice.mockClear();
  await act(async () => reconnect());
  expect(screen.queryByText('Authorized prefix')).toBeNull();
  expect(screen.queryByText(/private error/)).toBeNull();
  expect(withdrawNotice).toHaveBeenCalledWith(publishNotice.mock.calls[0][0].id, 'removed');
});
