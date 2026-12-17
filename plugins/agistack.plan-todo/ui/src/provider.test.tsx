import { act, fireEvent, render, renderHook, screen } from '@testing-library/react';
import { expect, it, vi } from 'vitest';
import { createTestUiSdk } from '@agistack/plugin-testkit/ui';
import { PlanProvider, usePlan } from './provider';
import { ModeToggle } from './composer';

it('lets a draft choose its mode before the first session is created', () => {
  const fetch = vi.fn();
  const { sdk } = createTestUiSdk('agistack.plan-todo', { fetch });
  const change = vi.fn();
  const view = render(<PlanProvider sdk={sdk}><ModeToggle /></PlanProvider>);
  expect(screen.queryByRole('group')).toBeNull();
  view.rerender(<PlanProvider sdk={sdk}>
    <ModeToggle draftMode="execute" onChangeExecutionMode={change} />
  </PlanProvider>);
  expect(screen.getByRole('button', { name: 'composer.mode.execute' }).getAttribute('aria-pressed')).toBe('true');
  fireEvent.click(screen.getByRole('button', { name: 'composer.mode.plan' }));
  expect(change).toHaveBeenCalledWith('plan');
  expect(fetch).not.toHaveBeenCalled();
  view.unmount();
});

it('requires a confirmed mode for the created session even if another session now has focus', async () => {
  const fetch = vi.fn().mockRejectedValueOnce(new Error('offline'))
    .mockResolvedValueOnce({ mode: 'execute' }).mockResolvedValueOnce({ mode: 'plan' });
  const { sdk } = createTestUiSdk('agistack.plan-todo', { scope: { sessionId: 'other' }, fetch });
  const { result, unmount } = renderHook(() => usePlan(), {
    wrapper: ({ children }) => <PlanProvider sdk={sdk}>{children}</PlanProvider>,
  });
  await expect(result.current.applyDraftMode('created', 'plan')).rejects.toThrow('offline');
  await expect(result.current.applyDraftMode('created', 'plan')).rejects.toThrow();
  await result.current.applyDraftMode('created', 'plan');
  expect(fetch).toHaveBeenCalledTimes(3);
  expect(fetch).toHaveBeenLastCalledWith('/sessions/created/mode', {
    method: 'PUT', body: JSON.stringify({ mode: 'plan' }),
  });
  expect(result.current.mode).toBe('unknown');
  unmount();
});

it.each(['execute', 'plan'] as const)('shows the confirmed %s mode as the draft becomes active', async mode => {
  const fetch = vi.fn().mockResolvedValue({ mode });
  const host = createTestUiSdk('agistack.plan-todo', { fetch });
  const { result, unmount } = renderHook(() => usePlan(), {
    wrapper: ({ children }) => <PlanProvider sdk={host.sdk}>{children}</PlanProvider>,
  });
  await act(() => result.current.applyDraftMode('created', mode));
  expect(result.current.mode).toBe('unknown');
  act(() => host.setScope({ sessionId: 'created' }));
  expect(result.current.mode).toBe(mode);
  act(() => host.setScope({ sessionId: 'another' }));
  expect(result.current.mode).toBe('unknown');
  expect(fetch).toHaveBeenCalledOnce();
  unmount();
});

function Probe() {
  const { plan, mode } = usePlan();
  return <span>{mode} {plan?.title}</span>;
}

it('subscribes only while active and drops stale plan responses on session switch', async () => {
  let finish!: (value: unknown) => void;
  const fetch = vi.fn(async (path: string) => {
    if (path.endsWith('/mode')) return { mode: 'plan' };
    if (path === '/sessions/one/plan') return new Promise(resolve => { finish = resolve; });
    return { title: 'Current' };
  });
  const host = createTestUiSdk('agistack.plan-todo', { scope: { sessionId: 'one' }, fetch });
  const { unmount } = render(<PlanProvider sdk={host.sdk}><Probe /></PlanProvider>);
  expect(host.topics).toEqual(['plan.updated', 'plan.approved']);
  act(() => host.emit('plan.updated', { session_id: 'other' }));
  expect(fetch).not.toHaveBeenCalled();
  act(() => host.emit('plan.updated', { session_id: 'one' }));
  await act(async () => {
    host.setScope({ sessionId: 'two' });
    host.emit('plan.approved', { session_id: 'two' });
  });
  await act(async () => finish({ title: 'Stale' }));
  expect(screen.getByText('plan Current')).toBeTruthy();
  expect(screen.queryByText(/Stale/)).toBeNull();
  unmount();
  expect(host.topics).toEqual([]);
});

it('does not infer execute mode when a mode read fails', async () => {
  const host = createTestUiSdk('agistack.plan-todo', {
    scope: { sessionId: 'one' },
    fetch: async path => {
      if (path.endsWith('/mode')) throw new Error('offline');
      return { title: 'Pending' };
    },
  });
  const { unmount } = render(<PlanProvider sdk={host.sdk}><Probe /></PlanProvider>);
  expect(screen.getByText('unknown')).toBeTruthy();
  await act(async () => host.emit('plan.updated', { session_id: 'one' }));
  expect(screen.getByText('unknown Pending')).toBeTruthy();
  unmount();
});

it('keeps a pending mode write authoritative over earlier reads and concurrent plan events', async () => {
  let resolveGet!: (data: unknown) => void;
  let resolvePut!: (data: unknown) => void;
  const fetch = vi.fn(async (path: string, init?: RequestInit) => {
    if (init?.method === 'PUT') return new Promise(resolve => { resolvePut = resolve; });
    if (path.endsWith('/mode')) return new Promise(resolve => { resolveGet = resolve; });
    return { title: 'Plan refreshed' };
  });
  const host = createTestUiSdk('agistack.plan-todo', { scope: { sessionId: 'one' }, fetch });
  function SwitchMode() {
    const { changeMode } = usePlan();
    return <button onClick={() => void changeMode('plan')}>Choose plan</button>;
  }
  const { unmount } = render(<PlanProvider sdk={host.sdk}><Probe /><SwitchMode /></PlanProvider>);
  act(() => host.emit('plan.updated', { session_id: 'one' }));
  fireEvent.click(screen.getByRole('button', { name: 'Choose plan' }));
  await act(async () => resolveGet({ mode: 'execute' }));
  expect(screen.getByText('unknown Plan refreshed')).toBeTruthy();
  await act(async () => host.emit('plan.updated', { session_id: 'one' }));
  expect(fetch.mock.calls.filter(([p]) => p.endsWith('/plan'))).toHaveLength(2);
  expect(fetch.mock.calls.filter(([p, init]) => p.endsWith('/mode') && !init)).toHaveLength(1);
  await act(async () => resolvePut({ mode: 'plan' }));
  expect(screen.getByText('plan Plan refreshed')).toBeTruthy();
  unmount();
});
