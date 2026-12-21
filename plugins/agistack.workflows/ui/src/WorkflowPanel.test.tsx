import '@testing-library/jest-dom/vitest';
import { afterEach, expect, it, vi } from 'vitest';
import { createTestUiSdk } from '@agistack/plugin-testkit/ui';
import { act, cleanup, fireEvent, render, screen } from '@testing-library/react';
import { WorkflowPanel } from './WorkflowPanel';
import { WorkflowProvider } from './WorkflowProvider';

afterEach(cleanup);

const hostRuntime = {
  notify: vi.fn(),
  navigate: vi.fn(),
  setConnectionStatus: vi.fn(),
  setRuntimeError: vi.fn(),
  setActiveScopeKey: vi.fn(),
};

it('drops slow responses from the previous session and hides the form when disabled', async () => {
  let resolve!: (rows: unknown[]) => void;
  const fetch = vi.fn(async (path: string) =>
    path === '/workflows?session_id=first'
      ? new Promise<unknown[]>((done) => {
          resolve = done;
        })
      : [{ id: 'second', name: 'Current workflow', step_count: 1 }],
  );
  const scope = createTestUiSdk('agistack.workflows', { fetch, scope: { sessionId: 'first' } });
  const { rerender } = render(
    <WorkflowProvider sdk={scope.sdk} hostRuntime={hostRuntime}>
      <WorkflowPanel />
    </WorkflowProvider>,
  );
  act(() => scope.setScope({ sessionId: 'second' }));
  expect(await screen.findByText('Current workflow')).toBeInTheDocument();
  expect(screen.getByText('{{input.project.name}}')).toBeInTheDocument();
  await act(async () => resolve([{ id: 'first', name: 'Stale workflow', step_count: 1 }]));
  expect(screen.queryByText('Stale workflow')).toBeNull();
  expect(fetch.mock.calls.map(([path]) => path)).toEqual([
    '/workflows?session_id=first',
    '/workflows?session_id=second',
  ]);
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
      run_id: 'run-1',
      workflow_id: 'wf',
      session_id: 'review-session',
      status,
      steps: [
        {
          step_id: 'gate',
          kind: 'approval_gate',
          status,
          output: JSON.stringify({
            approval_call_id: 'call-1',
            prompt: 'Allow the following step?',
          }),
        },
      ],
    };
  });
  const scope = createTestUiSdk('agistack.workflows', {
    fetch,
    scope: { sessionId: 'review-session' },
  });
  render(
    <WorkflowProvider sdk={scope.sdk} hostRuntime={hostRuntime}>
      <WorkflowPanel />
    </WorkflowProvider>,
  );
  fireEvent.click(await screen.findByRole('button', { name: 'Run' }));
  fireEvent.click(await screen.findByRole('button', { name: 'Approve' }));
  expect(await screen.findByText('[completed]')).toBeInTheDocument();
  expect(requests[1]).toEqual({
    session_id: 'review-session',
    decision: { run_id: 'run-1', approval_call_id: 'call-1', approve: true },
  });
  await act(async () => {
    scope.setScope({ sessionId: 'next' });
  });
  expect(screen.queryByText(/Last run/)).toBeNull();
});

it('loads the original gate by run ID after remount without resubmitting new inputs', async () => {
  const responses = {
    workflow_id: 'same',
    run_id: 'wf-one',
    session_id: 'session-a',
    status: 'awaiting_approval',
    steps: [
      { step_id: 'first', kind: 'agent_prompt', status: 'completed', output: 'Executed once' },
      {
        step_id: 'approval',
        kind: 'approval_gate',
        status: 'awaiting_approval',
        output: JSON.stringify({ approval_call_id: 'original-call', prompt: 'Original approval' }),
      },
    ],
  };
  const sent: unknown[] = [];
  const fetch = vi.fn(async (path: string, init?: RequestInit) => {
    if (path.includes('run_id=')) return responses;
    if (path.endsWith('/run')) {
      sent.push(JSON.parse(String(init?.body)));
      return sent.length === 1 ? responses : { ...responses, status: 'completed', steps: [] };
    }
    return [{ id: 'same', name: 'New definition', step_count: 1 }];
  });
  const scope = createTestUiSdk('agistack.workflows', {
    fetch,
    scope: { sessionId: 'session-a' },
  });
  const mount = () =>
    render(
      <WorkflowProvider sdk={scope.sdk} hostRuntime={hostRuntime}>
        <WorkflowPanel />
      </WorkflowProvider>,
    );
  const first = mount();
  await screen.findByText('New definition');
  const input = screen.getByLabelText('Workflow input (JSON)');
  fireEvent.change(input, { target: { value: '[]' } });
  fireEvent.click(screen.getByRole('button', { name: 'Run' }));
  expect(await screen.findByText('Enter a JSON object for the workflow input.')).toBeInTheDocument();
  expect(sent).toHaveLength(0);
  fireEvent.change(input, { target: { value: '{"code":"A"}' } });
  fireEvent.click(screen.getByRole('button', { name: 'Run' }));
  expect(await screen.findByText('Original approval')).toBeInTheDocument();
  expect(sent).toEqual([{ session_id: 'session-a', input: { code: 'A' } }]);
  first.unmount();
  mount();
  await screen.findByText('New definition');
  fireEvent.change(screen.getByLabelText('Workflow run ID'), { target: { value: 'wf-one' } });
  fireEvent.click(screen.getByRole('button', { name: 'Load run' }));
  expect(await screen.findByText('Executed once')).toBeInTheDocument();
  expect(fetch.mock.calls.map(([path]) => path)).toContain(
    '/workflows?session_id=session-a&run_id=wf-one',
  );
  expect(sent).toHaveLength(1);
  fireEvent.change(screen.getByLabelText('Workflow input (JSON)'), {
    target: { value: '{"code":"B"}' },
  });
  fireEvent.click(screen.getByRole('button', { name: 'Approve' }));
  expect(sent[1]).toEqual({
    session_id: 'session-a',
    decision: { run_id: 'wf-one', approval_call_id: 'original-call', approve: true },
  });
  await act(async () => scope.setScope({ sessionId: 'session-b' }));
  expect(screen.getByLabelText('Workflow input (JSON)')).toHaveValue('');
  expect(screen.getByLabelText('Workflow run ID')).toHaveValue('');
});

it('drops a delayed restore and refuses a different session or run returned by the backend', async () => {
  const pending = {
    workflow_id: 'old',
    run_id: 'wf-1',
    session_id: 'a',
    status: 'awaiting_approval',
    steps: [
      {
        step_id: 'gate',
        kind: 'approval_gate',
        status: 'awaiting_approval',
        output: JSON.stringify({ approval_call_id: 'private', prompt: 'Hidden prompt' }),
      },
    ],
  };
  let release!: (value: unknown) => void;
  const fetch = vi.fn(async (path: string) => {
    if (!path.includes('run_id=')) return [];
    if (path.includes('session_id=a'))
      return new Promise((done) => {
        release = done;
      });
    return pending;
  });
  const scope = createTestUiSdk('agistack.workflows', { fetch, scope: { sessionId: 'a' } });
  render(
    <WorkflowProvider sdk={scope.sdk} hostRuntime={hostRuntime}>
      <WorkflowPanel />
    </WorkflowProvider>,
  );
  const restore = () => {
    fireEvent.change(screen.getByLabelText('Workflow run ID'), { target: { value: 'wf-1' } });
    fireEvent.click(screen.getByRole('button', { name: 'Load run' }));
  };
  restore();
  await act(async () => scope.setScope({ sessionId: 'b' }));
  await act(async () => release(pending));
  expect(screen.queryByText('Hidden prompt')).toBeNull();
  restore();
  expect(
    await screen.findByText('Could not load this run in the selected session.'),
  ).toBeInTheDocument();
  expect(screen.queryByRole('button', { name: 'Approve' })).toBeNull();
});

it('resumes only the returned run without submitting a new input', async () => {
  const requests: unknown[] = [];
  const fetch = vi.fn(async (path: string, init?: RequestInit) => {
    if (!path.endsWith('/run')) return [{ id: 'wf', name: 'Workflow', step_count: 2 }];
    requests.push(JSON.parse(String(init?.body)));
    const status = requests.length === 1 ? 'resumable' : 'completed';
    return {
      run_id: 'wf-1',
      workflow_id: 'wf',
      session_id: 'sid',
      status,
      steps: [
        {
          step_id: 'b',
          kind: 'agent_prompt',
          status,
          output:
            status === 'resumable'
              ? JSON.stringify({
                  operation_id: 'wfstep-1',
                  status: 'failed',
                  revision: 4,
                  actions: ['resume'],
                })
              : '',
        },
      ],
    };
  });
  const scope = createTestUiSdk('agistack.workflows', { fetch, scope: { sessionId: 'sid' } });
  render(
    <WorkflowProvider sdk={scope.sdk} hostRuntime={hostRuntime}>
      <WorkflowPanel />
    </WorkflowProvider>,
  );
  fireEvent.click(await screen.findByRole('button', { name: 'Run' }));
  fireEvent.click(await screen.findByRole('button', { name: 'Resume' }));
  expect(await screen.findByText('[completed]')).toBeInTheDocument();
  expect(requests[1]).toEqual({ session_id: 'sid', resume_run_id: 'wf-1' });
});

it('loads workflow run history via GET /runs and cancels active runs via POST /runs/{id}/cancel', async () => {
  const fetch = vi.fn(async (path: string, init?: RequestInit) => {
    if (path.startsWith('/runs?') && (!init?.method || init.method === 'GET')) {
      return [
        {
          run_id: 'run-hist-1',
          workflow_id: 'wf',
          session_id: 'sid',
          status: 'awaiting_approval',
          steps: [],
        },
      ];
    }
    if (path === '/runs/run-hist-1/cancel' && init?.method === 'POST') {
      return {
        run_id: 'run-hist-1',
        workflow_id: 'wf',
        session_id: 'sid',
        status: 'cancelled',
        steps: [],
      };
    }
    return [];
  });
  const scope = createTestUiSdk('agistack.workflows', { fetch, scope: { sessionId: 'sid' } });
  render(
    <WorkflowProvider sdk={scope.sdk} hostRuntime={hostRuntime}>
      <WorkflowPanel />
    </WorkflowProvider>,
  );

  fireEvent.click(screen.getByRole('button', { name: 'Load history' }));
  expect(await screen.findByText(/run-hist-1/)).toBeInTheDocument();

  fireEvent.click(screen.getByRole('button', { name: 'Cancel run' }));
  expect(await screen.findByText('cancelled')).toBeInTheDocument();
  expect(fetch).toHaveBeenCalledWith('/runs/run-hist-1/cancel', { method: 'POST' });
});

it('keeps an unverified legacy step read-only', async () => {
  const fetch = vi.fn(async (path: string) =>
    path.endsWith('/run')
      ? {
          workflow_id: 'w',
          run_id: 'wf-1',
          session_id: 's',
          status: 'resumable',
          steps: [{ step_id: 'agent', kind: 'agent_prompt', status: 'resumable', output: '{"index":0}' }],
        }
      : [{ id: 'w', name: 'Legacy', step_count: 1 }],
  );
  const scope = createTestUiSdk('agistack.workflows', { fetch, scope: { sessionId: 's' } });
  render(
    <WorkflowProvider sdk={scope.sdk} hostRuntime={hostRuntime}>
      <WorkflowPanel />
    </WorkflowProvider>,
  );
  fireEvent.click(await screen.findByRole('button', { name: 'Run' }));
  expect(await screen.findByText(/no verified operation ID/)).toBeInTheDocument();
  expect(screen.queryByRole('button', { name: /Resume|Check original step/ })).toBeNull();
  expect(fetch.mock.calls.filter(([url]) => url.endsWith('/run'))).toHaveLength(1);
});

it('reuses an accepted workflow decision without accepting replacement guidance', async () => {
  const sent: unknown[] = [];
  const fetch = vi.fn(async (path: string, init?: RequestInit) => {
    if (!path.endsWith('/run')) return [{ id: 'w', name: 'Steps', step_count: 1 }];
    sent.push(JSON.parse(String(init?.body)));
    if (sent.length > 1) {
      return { workflow_id: 'w', run_id: 'wf-a', session_id: 's', status: 'completed', steps: [] };
    }
    return {
      workflow_id: 'w',
      run_id: 'wf-a',
      session_id: 's',
      status: 'resumable',
      steps: [
        {
          step_id: 'agent',
          kind: 'agent_prompt',
          status: 'resumable',
          output: JSON.stringify({
            operation_id: 'wf-step',
            current_operation_id: 'child',
            status: 'awaiting_user',
            revision: 3,
            actions: ['guide', 'skip_once'],
            reserved_supervision_action: 'guide',
          }),
        },
      ],
    };
  });
  const scope = createTestUiSdk('agistack.workflows', { fetch, scope: { sessionId: 's' } });
  render(
    <WorkflowProvider sdk={scope.sdk} hostRuntime={hostRuntime}>
      <WorkflowPanel />
    </WorkflowProvider>,
  );
  fireEvent.click(await screen.findByRole('button', { name: 'Run' }));
  const retry = await screen.findByRole('button', { name: 'Resume saved decision' });
  expect(screen.queryByLabelText('Step guidance')).toBeNull();
  expect(screen.queryByRole('button', { name: /skip/i })).toBeNull();
  fireEvent.click(retry);
  await screen.findAllByText('completed');
  expect(sent[1]).toEqual({
    session_id: 's',
    resume_run_id: 'wf-a',
    intervention: {
      operation_id: 'child',
      supervision: {
        action: 'guide',
        request_id: expect.any(String),
        session_id: 's',
        expected_revision: 3,
      },
    },
  });
});

it('sends guidance only to the bound step and never approves a paused supervision check', async () => {
  const sent: unknown[] = [];
  const fetch = vi.fn(async (path: string, init?: RequestInit) => {
    if (!path.endsWith('/run')) return [{ id: 'w', name: 'Steps', step_count: 2 }];
    sent.push(JSON.parse(String(init?.body)));
    if (sent.length > 1) {
      return { workflow_id: 'w', run_id: 'wf-a', session_id: 's', status: 'completed', steps: [] };
    }
    return {
      workflow_id: 'w',
      run_id: 'wf-a',
      session_id: 's',
      status: 'resumable',
      steps: [
        {
          step_id: 'agent',
          kind: 'agent_prompt',
          status: 'resumable',
          output: JSON.stringify({
            operation_id: 'wf-step',
            status: 'awaiting_user',
            code: 'LOOP_PAUSED',
            actions: ['guide', 'end_task'],
            revision: 7,
          }),
        },
      ],
    };
  });
  const scope = createTestUiSdk('agistack.workflows', { fetch, scope: { sessionId: 's' } });
  render(
    <WorkflowProvider sdk={scope.sdk} hostRuntime={hostRuntime}>
      <WorkflowPanel />
    </WorkflowProvider>,
  );
  fireEvent.click(await screen.findByRole('button', { name: 'Run' }));
  expect(await screen.findByText(/LOOP_PAUSED/)).toBeInTheDocument();
  expect(screen.queryByRole('button', { name: 'Approve' })).toBeNull();
  expect(screen.queryByRole('button', { name: /skip/i })).toBeNull();
  fireEvent.change(screen.getByLabelText('Step guidance'), {
    target: { value: 'Use existing data' },
  });
  fireEvent.click(screen.getByRole('button', { name: 'Send guidance' }));
  await screen.findAllByText('completed');
  expect(sent[1]).toMatchObject({
    session_id: 's',
    resume_run_id: 'wf-a',
    intervention: {
      operation_id: 'wf-step',
      supervision: {
        session_id: 's',
        action: 'guide',
        expected_revision: 7,
        guidance: 'Use existing data',
      },
    },
  });
});
