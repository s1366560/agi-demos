import '@testing-library/jest-dom/vitest';
import { expect, it, vi } from 'vitest';
import { createTestUiSdk } from '@agistack/plugin-testkit/ui';
import { SessionProviderHost, type PluginNotice } from '@agistack/plugin-ui-sdk';
import { act, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { SchedulesPanel } from './SchedulesPanel';
import { SchedulesProvider } from './SchedulesProvider';

const hostRuntime = {
  notify: vi.fn(), navigate: vi.fn(), setConnectionStatus: vi.fn(),
  setRuntimeError: vi.fn(), setActiveScopeKey: vi.fn(),
};

it('recovers only current failures, rechecks links without writing and retires stale session links', async () => {
  const publishNotice = vi.fn<(notice: PluginNotice) => void>();
  const withdrawNotice = vi.fn();
  const navigate = vi.fn();
  const listeners = new Set<() => void>();
  let active = true;
  const fetch = vi.fn(async (path: string, _init?: RequestInit) => {
    if (!active) return [];
    if (path === '/schedules?unconfirmed=1&view=attention') return [{ schedule_id: 'private', session_id: 'current', due_ms: 3 }];
    if (path.includes('session_id=current')) return [
      { job_id: 'private', session_id: 'current', status: 'failed', created_at_ms: 1, output_preview: 'secret' },
      { job_id: 'x', session_id: 'current', status: 'completed', created_at_ms: 1 },
      { job_id: 'y', session_id: 'another', status: 'failed', created_at_ms: 1 },
    ];
    return [];
  });
  const scope = createTestUiSdk('agistack.orchestration', {
    scope: { sessionId: 'current', locale: 'zh-CN' }, fetch, ui: { publishNotice, withdrawNotice, navigate },
  });
  const runtime = { ...hostRuntime, onReconnect: (fn: () => void) => { listeners.add(fn); return () => { listeners.delete(fn); }; } };
  const wrapper = (visible: boolean) => <SessionProviderHost provider={
    <SchedulesProvider sdk={scope.sdk} hostRuntime={runtime}>{null}</SchedulesProvider>
  }>{visible && <SchedulesPanel sdk={scope.sdk} />}</SessionProviderHost>;
  const { rerender } = render(wrapper(false));
  await waitFor(() => expect(publishNotice).toHaveBeenCalledTimes(2));
  const notices = publishNotice.mock.calls.map(([entry]) => entry);
  expect(JSON.stringify(notices)).not.toMatch(/secret|private|another/);
  const job = notices.find(n => n.sessionId === 'current')!;
  expect(job).toMatchObject({ viewId: 'agistack.orchestration:schedules', suppressWhenVisible: true });
  await act(async () => job.action?.run());
  expect(navigate).toHaveBeenCalledWith(job.viewId);
  rerender(wrapper(true));
  expect(await screen.findByText(/1 项后台任务失败/)).toBeInTheDocument();
  expect(screen.getByText(/1 次调度结果待核实/)).toBeInTheDocument();
  active = false;
  await act(async () => listeners.forEach(fn => fn()));
  for (const n of notices) expect(withdrawNotice).toHaveBeenCalledWith(n.id, 'resolved');
  await act(async () => scope.setScope({ sessionId: 'other' }));
  await act(async () => job.action?.run());
  expect(navigate).toHaveBeenCalledTimes(1);
  expect(fetch.mock.calls.every(([, init]) => !init?.method)).toBe(true);
});

it('keeps a draft and checks the schedule list instead of repeating an unconfirmed write', async () => {
  const fetch = vi.fn(async (_path: string, init?: RequestInit) => {
    if (init?.method === 'POST') throw Error('private /path token');
    return [];
  });
  const { sdk } = createTestUiSdk('agistack.orchestration', { fetch });
  render(<SchedulesPanel sdk={sdk} />);
  const draft = screen.getByPlaceholderText(/Schedule title/);
  fireEvent.change(draft, { target: { value: 'Draft' } });
  fireEvent.click(screen.getByRole('button', { name: 'Create' }));
  expect(await screen.findByText(/not confirmed/i)).toBeInTheDocument();
  expect(screen.queryByText(/private/)).toBeNull();
  expect(draft).toHaveValue('Draft');
  expect(screen.getByRole('button', { name: 'Create' })).toBeDisabled();
  fireEvent.click(screen.getByRole('button', { name: 'Check schedules' }));
  await waitFor(() => expect(screen.getByRole('button', { name: 'Create' })).toBeEnabled());
  expect(fetch.mock.calls.filter(([, init]) => init?.method === 'POST')).toHaveLength(1);
});

it('drops a pending check after a session switch and removes access-denied notices without claiming recovery', async () => {
  let finish!: (rows: unknown[]) => void;
  let denied = false;
  const fetch = vi.fn(async (path: string) => {
    if (path.startsWith('/schedules')) return [];
    if (path.includes('session_id=previous')) return new Promise<unknown[]>(resolve => { finish = resolve; });
    if (denied) throw Object.assign(Error('secret path'), { status: 403 });
    return [{ job_id: 'j', session_id: 'current', status: 'failed', created_at_ms: 10 }];
  });
  const publishNotice = vi.fn<(n: PluginNotice) => void>();
  const withdrawNotice = vi.fn();
  const navigate = vi.fn();
  const scope = createTestUiSdk('agistack.orchestration', {
    scope: { sessionId: 'previous' }, ui: { publishNotice, withdrawNotice, navigate }, fetch,
  });
  render(<SchedulesProvider sdk={scope.sdk} hostRuntime={hostRuntime}><SchedulesPanel sdk={scope.sdk} /></SchedulesProvider>);
  await act(async () => scope.setScope({ sessionId: 'current' }));
  await act(async () => finish([{ job_id: 'old', session_id: 'previous', status: 'failed', created_at_ms: 1 }]));
  expect(publishNotice).toHaveBeenCalledTimes(1);
  const notice = publishNotice.mock.calls[0][0];
  expect(notice.sessionId).toBe('current');
  denied = true;
  withdrawNotice.mockClear();
  await act(async () => notice.action?.run());
  expect(withdrawNotice).toHaveBeenCalledWith(notice.id, 'removed');
  expect(withdrawNotice).not.toHaveBeenCalledWith(notice.id, 'resolved');
  expect(screen.queryByText(/secret|background job failed/)).toBeNull();
  expect(navigate).not.toHaveBeenCalled();
});

it('distinguishes an explicit schedule failure from an unknown delivery', async () => {
  const publishNotice = vi.fn<(n: PluginNotice) => void>();
  const fetch = vi.fn(async (path: string) => path.includes('unconfirmed=1') ? [
    { schedule_id: 'a', session_id: 's', due_ms: 3, failed: true },
  ] : []);
  const { sdk } = createTestUiSdk('agistack.orchestration', { fetch, ui: { publishNotice } });
  render(<SchedulesProvider sdk={sdk} hostRuntime={hostRuntime}><SchedulesPanel sdk={sdk} /></SchedulesProvider>);
  expect(await screen.findByText(/1 schedule delivery failed/)).toBeInTheDocument();
  await waitFor(() => expect(publishNotice).toHaveBeenCalledTimes(1));
  expect(publishNotice.mock.calls[0][0].title).not.toContain('unconfirmed');
  expect(fetch.mock.calls.map(([path]) => path).sort()).toEqual([
    '/schedules?review=1',
    '/schedules?scope=default',
    '/schedules?unconfirmed=1&view=attention',
  ]);
});
