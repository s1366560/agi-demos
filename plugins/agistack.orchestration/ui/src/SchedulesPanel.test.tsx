import '@testing-library/jest-dom/vitest';
import { expect, it, vi } from 'vitest';
import { createTestUiSdk } from '@agistack/plugin-testkit/ui';
import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { SchedulesPanel } from './SchedulesPanel';

it('creates an interval without a workflow provider or a cross-plugin request', async () => {
  const fetch = vi.fn(async (_path: string, _init?: RequestInit) => []);
  const { sdk } = createTestUiSdk('agistack.orchestration', { fetch });
  render(<SchedulesPanel sdk={sdk} />);
  fireEvent.change(screen.getByPlaceholderText(/Schedule title/), { target: { value: 'Nightly' } });
  fireEvent.click(screen.getByRole('button', { name: 'Create' }));
  await waitFor(() => expect(fetch).toHaveBeenCalledTimes(3));
  const list = '/schedules?scope=default';
  expect(fetch.mock.calls.map(([path]) => path)).toEqual([list, '/schedules', list]);
  expect(JSON.parse(String(fetch.mock.calls[1][1]?.body))).toMatchObject({ title: 'Nightly', interval_secs: 300 });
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
