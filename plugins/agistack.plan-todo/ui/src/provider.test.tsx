import { act, render, screen } from '@testing-library/react';
import { expect, it, vi } from 'vitest';
import { createTestUiSdk } from '@agistack/plugin-testkit/ui';
import { PlanProvider, usePlan } from './provider';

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
