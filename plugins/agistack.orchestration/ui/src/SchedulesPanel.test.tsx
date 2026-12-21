import '@testing-library/jest-dom/vitest';
import { afterEach, expect, it, vi } from 'vitest';
import { createTestUiSdk } from '@agistack/plugin-testkit/ui';
import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { SchedulesPanel } from './SchedulesPanel';

afterEach(cleanup);

it('creates an interval without a workflow provider or a cross-plugin request', async () => {
  const fetch = vi.fn(async (_path: string, _init?: RequestInit) => []);
  const { sdk } = createTestUiSdk('agistack.orchestration', { fetch });
  render(<SchedulesPanel sdk={sdk} />);
  expect(screen.getByRole('option', { name: 'Weekly (days@HH:MM)' })).toBeInTheDocument();
  fireEvent.change(screen.getByPlaceholderText(/Schedule title/), { target: { value: 'Nightly' } });
  fireEvent.click(screen.getByRole('button', { name: 'Create' }));
  await waitFor(() => expect(fetch).toHaveBeenCalledTimes(4));
  const list = '/schedules?scope=default';
  expect(
    fetch.mock.calls.map(([path]) => path).filter((path) => path !== '/schedules?review=1'),
  ).toEqual([list, '/schedules', list]);
  expect(
    JSON.parse(String(fetch.mock.calls.find(([, r]) => r?.method === 'POST')?.[1]?.body)),
  ).toMatchObject({ title: 'Nightly', interval_secs: 300 });
  expect(screen.queryByText('Register Workflow')).toBeNull();
});

it('exposes all 7 civil-time schedule kinds and loads /jobs and /goals tabs on demand', async () => {
  const fetch = vi.fn(async (path: string) => {
    if (path.startsWith('/jobs')) return [{ id: 'j-1', title: 'Index workspace', status: 'running' }];
    if (path.startsWith('/goals/')) return { summary: 'Ship Phase 5', status: 'active' };
    return [];
  });
  const { sdk } = createTestUiSdk('agistack.orchestration', {
    fetch,
    scope: { sessionId: 'sess-goal' },
  });
  render(<SchedulesPanel sdk={sdk} />);

  const options = screen.getAllByRole('option').map((el) => (el as HTMLOptionElement).value);
  expect(options).toEqual(['after', 'at', 'every', 'daily', 'weekly', 'cron', 'rrule']);

  fireEvent.click(screen.getByRole('tab', { name: 'Background Jobs' }));
  expect(await screen.findByText('Index workspace')).toBeInTheDocument();

  fireEvent.click(screen.getByRole('tab', { name: 'Session Goal' }));
  expect(await screen.findByText('Ship Phase 5')).toBeInTheDocument();
});

it('binds the supervision decision to one occurrence without cancelling its schedule', async () => {
  const row = {
    schedule_id: 'sched-1',
    session_id: 's',
    due_ms: 1234,
    operation_id: 'sched-2',
    status: 'awaiting_user',
    code: 'SUPERVISOR_UNAVAILABLE',
    revision: 11,
    actions: ['reassess', 'end_task'],
  };
  let done = false;
  const fetch = vi.fn(async (path: string, init?: RequestInit) => {
    if (path === '/schedules?review=1') return done ? [] : [row];
    if (path === '/schedules?action=supervision' && init?.method === 'POST') {
      done = true;
      return { ...row, status: 'cancelled' };
    }
    return [];
  });
  const { sdk } = createTestUiSdk('agistack.orchestration', { fetch });
  render(<SchedulesPanel sdk={sdk} />);
  expect(await screen.findByText(/SUPERVISOR_UNAVAILABLE/)).toBeInTheDocument();
  expect(screen.queryByRole('button', { name: /skip/i })).toBeNull();
  fireEvent.click(screen.getByRole('button', { name: 'End this occurrence' }));
  await waitFor(() => expect(screen.queryByText(/SUPERVISOR_UNAVAILABLE/)).toBeNull());
  const writes = fetch.mock.calls.filter(([, r]) => r?.method === 'POST');
  expect(writes).toHaveLength(1);
  expect(JSON.parse(String(writes[0][1]?.body))).toMatchObject({
    schedule_id: 'sched-1',
    due_ms: 1234,
    operation_id: 'sched-2',
    supervision: { session_id: 's', expected_revision: 11, action: 'end_task' },
  });
  expect(fetch.mock.calls.some(([, r]) => r?.method === 'DELETE')).toBe(false);
});

it('resumes only the reserved decision against its exact parent without new guidance', async () => {
  const row = {
    schedule_id: 's1',
    session_id: 's',
    due_ms: 512,
    operation_id: 'sched-root',
    current_operation_id: 'step-2',
    status: 'awaiting_user',
    revision: 4,
    actions: ['guide', 'end_task'],
    reserved_supervision_action: 'guide',
  };
  const fetch = vi.fn(async (path: string, init?: RequestInit) => {
    if (path === '/schedules?review=1') return [row];
    if (init?.method === 'POST') return row;
    return [];
  });
  const { sdk } = createTestUiSdk('agistack.orchestration', { fetch });
  render(<SchedulesPanel sdk={sdk} />);
  const retry = await screen.findByRole('button', { name: 'Resume saved decision' });
  expect(screen.queryByLabelText('Occurrence guidance')).toBeNull();
  expect(screen.queryByRole('button', { name: 'End this occurrence' })).toBeNull();
  fireEvent.click(retry);
  const send = fetch.mock.calls.find(([, r]) => r?.method === 'POST');
  expect(JSON.parse(String(send?.[1]?.body))).toEqual({
    schedule_id: 's1',
    due_ms: 512,
    operation_id: 'sched-root',
    current_operation_id: 'step-2',
    supervision: {
      action: 'guide',
      request_id: expect.any(String),
      session_id: 's',
      expected_revision: 4,
    },
  });
  await waitFor(() => expect(retry).toBeEnabled());
});

it('requires a fresh review and an explicit choice after a 409, never replays the old decision', async () => {
  const row = {
    schedule_id: 's1',
    session_id: 's',
    due_ms: 512,
    operation_id: 'sched-root',
    current_operation_id: 'sched-root',
    status: 'awaiting_user',
    actions: ['end_task'],
  };
  const revisions: number[] = [];
  let reads = 0;
  const fetch = vi.fn(async (path: string, init?: RequestInit) => {
    if (path === '/schedules?review=1') {
      reads++;
      return revisions.length === 2 ? [] : [{ ...row, revision: revisions.length + 1 }];
    }
    if (init?.method === 'POST') {
      revisions.push(JSON.parse(String(init.body)).supervision.expected_revision);
      if (revisions.length === 1) throw Object.assign(new Error('stale'), { status: 409 });
      return { ...row, status: 'cancelled' };
    }
    return [];
  });
  const { sdk } = createTestUiSdk('agistack.orchestration', { fetch });
  render(<SchedulesPanel sdk={sdk} />);
  const end = { name: 'End this occurrence' };
  fireEvent.click(await screen.findByRole('button', end));
  expect(await screen.findByRole('alert')).toHaveTextContent(/Check the original occurrence/);
  expect(screen.queryByRole('button', end)).toBeNull();
  expect(reads).toBe(1);
  fireEvent.click(screen.getByRole('button', { name: 'Check pending occurrences' }));
  const next = await screen.findByRole('button', end);
  expect(revisions).toEqual([1]);
  fireEvent.click(next);
  await waitFor(() => expect(screen.queryByRole('button', end)).toBeNull());
  expect(revisions).toEqual([1, 2]);
});
