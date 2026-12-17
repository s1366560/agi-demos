import '@testing-library/jest-dom/vitest';
import { act, cleanup, fireEvent, render, screen } from '@testing-library/react';
import { afterEach, expect, it, vi } from 'vitest';
import { createTestUiSdk } from '@agistack/plugin-testkit/ui';
import { PlanPreviewTab } from './PlanPreviewTab';
import { PlanProvider } from './provider';

afterEach(cleanup);

it('shows planning mode after selection instead of offering the same action again', async () => {
  const fetch = vi.fn(async () => ({ mode: 'plan' }));
  const { sdk } = createTestUiSdk('agistack.plan-todo', { scope: { sessionId: 's1' }, fetch });
  render(<PlanProvider sdk={sdk}><PlanPreviewTab sdk={sdk} host={{ onOpenFile: vi.fn() }}/></PlanProvider>);
  fireEvent.click(screen.getByRole('button', { name: 'composer.cmd.plan' }));
  expect(await screen.findByText('rightbar.plan.waiting')).toBeInTheDocument();
  expect(screen.queryByRole('button', { name: 'composer.cmd.plan' })).toBeNull();
  expect(fetch).toHaveBeenCalledWith('/sessions/s1/mode', expect.objectContaining({ method: 'PUT' }));
});

it('localizes the status and prevents conflicting decisions during submission', async () => {
  const plan = { status: 'pending_approval', version: 2, title: 'Plan', content_markdown: 'Steps' };
  let complete!: (result: unknown) => void;
  const fetch = vi.fn(async (path: string) => {
    if (path.endsWith('/mode')) return { mode: 'plan' };
    if (path.endsWith('/approve')) return new Promise(resolve => { complete = resolve; });
    return plan;
  });
  const { sdk, emit } = createTestUiSdk('agistack.plan-todo', { scope: { sessionId: 's1' }, fetch });
  render(<PlanProvider sdk={sdk}><PlanPreviewTab sdk={sdk} host={{ onOpenFile: vi.fn() }}/></PlanProvider>);
  await act(async () => emit('plan.updated', { session_id: 's1' }));
  expect(screen.getByText('hitl.planPending')).toBeInTheDocument();
  fireEvent.click(screen.getByRole('button', { name: 'hitl.planApprove' }));
  const revise = screen.getByRole('button', { name: 'hitl.planRevise' });
  expect(revise).toBeDisabled();
  fireEvent.click(revise);
  expect(fetch.mock.calls.filter(([path]) => path.endsWith('/approve'))).toHaveLength(1);
  await act(async () => complete({ plan: { ...plan, status: 'approved' } }));
  expect(screen.getByText('rightbar.plan.approved')).toBeInTheDocument();
});

it('shows a session hint instead of an inert plan mode action before a session exists', () => {
  const { sdk } = createTestUiSdk('agistack.plan-todo');
  render(<PlanProvider sdk={sdk}><PlanPreviewTab sdk={sdk} host={{ onOpenFile: vi.fn() }}/></PlanProvider>);
  expect(screen.getByText('rightbar.plan.sessionRequired')).toBeInTheDocument();
  expect(screen.queryByRole('button')).toBeNull();
});
