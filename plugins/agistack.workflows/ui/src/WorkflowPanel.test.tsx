import '@testing-library/jest-dom/vitest';
import { expect, it, vi } from 'vitest';
import { createTestUiSdk } from '@agistack/plugin-testkit/ui';
import { act, fireEvent, render, screen } from '@testing-library/react';
import { WorkflowPanel } from './WorkflowPanel';
import { WorkflowProvider } from './WorkflowProvider';

const hostRuntime = {
  notify: vi.fn(), navigate: vi.fn(), setConnectionStatus: vi.fn(),
  setRuntimeError: vi.fn(), setActiveScopeKey: vi.fn(),
};

it('drops slow responses from the previous session and hides the form when disabled', async () => {
  let resolve!: (rows: unknown[]) => void;
  const fetch = vi.fn(async (path: string) => path === '/workflows?session_id=first'
    ? new Promise<unknown[]>(done => { resolve = done; })
    : [{ id: 'second', name: 'Current workflow', step_count: 1 }]);
  const scope = createTestUiSdk('agistack.workflows', { fetch, scope: { sessionId: 'first' } });
  const { rerender } = render(<WorkflowProvider sdk={scope.sdk} hostRuntime={hostRuntime}>
    <WorkflowPanel />
  </WorkflowProvider>);
  act(() => scope.setScope({ sessionId: 'second' }));
  expect(await screen.findByText('Current workflow')).toBeInTheDocument();
  await act(async () => resolve([{ id: 'first', name: 'Stale workflow', step_count: 1 }]));
  expect(screen.queryByText('Stale workflow')).toBeNull();
  expect(fetch.mock.calls.map(([path]) => path)).toEqual(['/workflows?session_id=first', '/workflows?session_id=second']);
  rerender(<WorkflowPanel />);
  expect(screen.queryByLabelText('Workflow id')).toBeNull();
});

it('decides on the returned workflow gate once and clears it on session change', async () => {
  const requests: unknown[] = [];
  const fetch = vi.fn(async (path: string, init?: RequestInit) => {
    if (!path.endsWith('/run')) return [{ id: 'wf', name: 'Gated workflow', step_count: 1 }];
    requests.push(JSON.parse(String(init?.body)));
    const status = requests.length === 1 ? 'awaiting_approval' : 'completed';
    return {
      run_id: 'run-1', workflow_id: 'wf', session_id: 'review-session', status,
      steps: [{ step_id: 'gate', kind: 'approval_gate', status,
        output: JSON.stringify({ approval_call_id: 'call-1', prompt: 'Allow the following step?' }) }],
    };
  });
  const scope = createTestUiSdk('agistack.workflows', { fetch, scope: { sessionId: 'review-session' } });
  render(<WorkflowProvider sdk={scope.sdk} hostRuntime={hostRuntime}><WorkflowPanel /></WorkflowProvider>);
  fireEvent.click(await screen.findByRole('button', { name: 'Run' }));
  fireEvent.click(await screen.findByRole('button', { name: 'Approve' }));
  expect(await screen.findByText('[completed]')).toBeInTheDocument();
  expect(requests[1]).toEqual({ session_id: 'review-session',
    decision: { run_id: 'run-1', approval_call_id: 'call-1', approve: true } });
  await act(async () => { scope.setScope({ sessionId: 'next' }); });
  expect(screen.queryByText(/Last run/)).toBeNull();
});
