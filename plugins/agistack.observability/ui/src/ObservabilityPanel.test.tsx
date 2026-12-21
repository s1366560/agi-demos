import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, expect, it, vi } from 'vitest';
import { createTestUiSdk } from '@agistack/plugin-testkit/ui';
import { ObservabilityPanel } from './ObservabilityPanel';

afterEach(cleanup);

it('keeps telemetry and audits available without optional memory or status providers', async () => {
  const fetch = vi.fn(async (path: string) => path.startsWith('/summary?')
    ? { source_instance:'42', version:'0.3.0', failed_stage:null, average_turns_per_session: 1, audit:[], summary:{ kv_cache_hit_rate: 0.25, prompt_tokens: 100, completion_tokens: 20, cached_tokens: 25,
        cache_write_tokens: 0, total_sessions: 1, total_turns: 1, audit_events_count: 0, dynamic_providers: [] } }
    : []);
  const { sdk } = createTestUiSdk('agistack.observability', { fetch, scope: { sessionId: 'sid' } });
  const { unmount } = render(<ObservabilityPanel sdk={sdk} />);
  expect(await screen.findByText('25.0%')).toBeTruthy();
  expect(screen.getByText(/1.00 turns per session/)).toBeTruthy();
  expect(screen.getByText(/Agent #42/)).toBeTruthy();
  expect(screen.getByText(/No audited decisions/)).toBeTruthy();
  expect(screen.queryByRole('button', { name: /Distill Active Session/ })).toBeNull();
  expect(fetch.mock.calls.map(([path]) => path)).toEqual(['/summary?include_audit=true&limit=100']);
  unmount();
});

const summary = { summary: { kv_cache_hit_rate: 0.25 }, audit: [] };

it('limits read failure details to safe localized text and withdraws the badge on recovery', async () => {
  const publishNotice = vi.fn();
  const withdrawNotice = vi.fn();
  const navigate = vi.fn();
  const fetch = vi.fn().mockRejectedValueOnce(new Error('sensitive payload'))
    .mockResolvedValueOnce({ ...summary, failed_stage: 'sensitive stage' })
    .mockResolvedValue(summary);
  const host = createTestUiSdk('agistack.observability', {
    fetch, scope: { locale: 'zh-CN' }, ui: { publishNotice, withdrawNotice, navigate },
  });
  render(<ObservabilityPanel sdk={host.sdk} />);
  await waitFor(() => expect(publishNotice).toHaveBeenCalledWith(expect.objectContaining({
    id: 'audit-load', viewId: 'agistack.observability:observability', suppressWhenVisible: true,
  })));
  publishNotice.mock.calls[0][0].action.run();
  expect(navigate).toHaveBeenCalledWith('agistack.observability:observability');
  expect(document.body.textContent).not.toMatch(/sensitive/);
  fireEvent.click(screen.getByRole('button', { name: '刷新' }));
  await screen.findByText('25.0%');
  expect(document.body.textContent).not.toMatch(/sensitive/);
  expect(JSON.stringify(publishNotice.mock.calls)).not.toMatch(/sensitive/);
  fireEvent.click(screen.getByRole('button', { name: '刷新' }));
  await waitFor(() => expect(withdrawNotice).toHaveBeenCalledWith('audit-load', 'resolved'));
});

it('keeps a confirmed partial write distinct from an unavailable audit and never reruns it on refresh', async () => {
  let writes = 0;
  const host = createTestUiSdk('agistack.observability', {
    scope: { sessionId: 'a' },
    commands: {
      available: key => key === 'memory.distill',
      execute: async <T,>() => {
        writes++;
        return { session_id: 'a', memories_saved: 1, graph_edges_upserted: 2, index_failures: 1, latency_ms: 8 } as T;
      },
    },
    fetch: vi.fn().mockResolvedValueOnce(summary).mockResolvedValueOnce({ ...summary, failed_stage: 'audit' })
      .mockResolvedValue(summary),
  });
  render(<ObservabilityPanel sdk={host.sdk} />);
  await screen.findByText('25.0%');
  fireEvent.click(screen.getByRole('button', { name: 'Distill Active Session' }));
  expect((await screen.findByTestId('distill-outcome')).textContent).toMatch(/1 index update failed.*Saved 1 memories/);
  await screen.findByText(/Audit records could not be refreshed/);
  fireEvent.click(screen.getByRole('button', { name: 'Refresh' }));
  await waitFor(() => expect(screen.queryByText(/Audit records could not be refreshed/)).toBeNull());
  expect(writes).toBe(1);
});

it('isolates stale commands and hides details of an unconfirmed write in the active session', async () => {
  let fail!: (reason: Error) => void;
  const publishNotice = vi.fn();
  const host = createTestUiSdk('agistack.observability', {
    scope: { sessionId: 'a' }, ui: { publishNotice },
    fetch: async () => summary,
    commands: {
      available: key => key === 'memory.distill',
      execute: () => new Promise((_, reject) => { fail = reject; }),
    },
  });
  render(<ObservabilityPanel sdk={host.sdk} />);
  await screen.findByText('25.0%');
  const button = screen.getByRole('button', { name: 'Distill Active Session' });
  fireEvent.click(button);
  act(() => host.setScope({ sessionId: 'b' }));
  await act(async () => fail(new Error('sensitive details')));
  expect(document.body.textContent).not.toMatch(/sensitive/);
  expect(screen.queryByRole('alert')).toBeNull();
  fireEvent.click(button);
  await act(async () => fail(new Error('sensitive details')));
  expect(screen.getByRole('alert').textContent).toMatch(/could not be confirmed/);
  expect(document.body.textContent).not.toMatch(/sensitive/);
  expect(publishNotice).not.toHaveBeenCalled();
});

it('drops old records before the next session loads and keeps a failed filter local', async () => {
  let finish!: (result: unknown) => void;
  const publishNotice = vi.fn();
  const fetch = vi.fn()
    .mockResolvedValueOnce({ ...summary, source_instance: 'previous' })
    .mockImplementationOnce(() => new Promise(resolve => { finish = resolve; }))
    .mockRejectedValueOnce(new Error('sensitive filter'));
  const host = createTestUiSdk('agistack.observability', {
    scope: { sessionId: 'old' }, ui: { publishNotice }, fetch,
  });
  render(<ObservabilityPanel sdk={host.sdk} />);
  await screen.findByText(/Agent #previous/);
  act(() => host.setScope({ sessionId: 'new' }));
  expect(screen.queryByText(/Agent #previous/)).toBeNull();
  await act(async () => finish(summary));
  fireEvent.click(screen.getByRole('button', { name: 'Model Route' }));
  await screen.findByText(/Telemetry and audit records could not be refreshed/);
  expect(document.body.textContent).not.toMatch(/sensitive/);
  expect(publishNotice).not.toHaveBeenCalled();
});

it('requires a complete explicit refresh before another unconfirmed distillation', async () => {
  let writes = 0;
  const host = createTestUiSdk('agistack.observability', {
    scope: { sessionId: 'a' },
    fetch: vi.fn().mockResolvedValueOnce(summary).mockResolvedValueOnce({ ...summary, failed_stage: 'audit' })
      .mockResolvedValue(summary),
    commands: {
      available: key => key === 'memory.distill',
      execute: async () => { writes++; throw new Error('transport failure'); },
    },
  });
  render(<ObservabilityPanel sdk={host.sdk} />);
  await screen.findByText('25.0%');
  const button = screen.getByRole('button', { name: 'Distill Active Session' }) as HTMLButtonElement;
  fireEvent.click(button);
  await screen.findByRole('alert');
  expect(button.disabled).toBe(true);
  fireEvent.click(button);
  fireEvent.click(screen.getByRole('button', { name: 'Refresh' }));
  await screen.findByText(/Audit records could not be refreshed/);
  expect(button.disabled).toBe(true);
  fireEvent.click(screen.getByRole('button', { name: 'Refresh' }));
  await waitFor(() => expect(button.disabled).toBe(false));
  expect(screen.queryByRole('alert')).toBeNull();
  expect(writes).toBe(1);
});
