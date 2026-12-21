import '@testing-library/jest-dom/vitest';
import { expect, it, vi } from 'vitest';
import { createTestUiSdk } from '@agistack/plugin-testkit/ui';
import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { SchedulesPanel } from './SchedulesPanel';

it('creates an interval without a workflow provider or a cross-plugin request', async () => {
  const fetch = vi.fn(async (_path: string, _init?: RequestInit) => []);
  const { sdk } = createTestUiSdk('agistack.orchestration', { fetch });
  render(<SchedulesPanel sdk={sdk} />);
  expect(screen.getByRole('option', { name: 'Weekdays (UTC)' })).toBeInTheDocument();
  fireEvent.change(screen.getByPlaceholderText(/Schedule title/), { target: { value: 'Nightly' } });
  fireEvent.click(screen.getByRole('button', { name: 'Create' }));
  await waitFor(() => expect(fetch).toHaveBeenCalledTimes(3));
  const list = '/schedules?scope=default';
  expect(fetch.mock.calls.map(([path]) => path)).toEqual([list, '/schedules', list]);
  expect(JSON.parse(String(fetch.mock.calls[1][1]?.body))).toMatchObject({ title: 'Nightly', interval_secs: 300 });
  expect(screen.queryByText('Register Workflow')).toBeNull();
});
