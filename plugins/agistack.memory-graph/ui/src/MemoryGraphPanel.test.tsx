import '@testing-library/jest-dom/vitest';
import { expect, it, vi } from 'vitest';
import { createTestUiSdk } from '@agistack/plugin-testkit/ui';
import { act, fireEvent, render, screen } from '@testing-library/react';
import { MemoryGraphPanel } from './MemoryGraphPanel';

it('uses the current session for distillation and disables it again after leaving the session', async () => {
  const fetch = vi.fn(async (path: string) => {
    if (path.startsWith('/graph?')) return { nodes: [], edges: [] };
    if (path.startsWith('/distill/')) return { skipped: true, rationale: 'No new content' };
    return [];
  });
  const host = createTestUiSdk('agistack.memory-graph', { fetch });
  render(<MemoryGraphPanel sdk={host.sdk} />);
  const button = screen.getByRole('button', { name: 'Distill Active Session' });
  expect(button).toBeDisabled();
  act(() => host.setScope({ sessionId: 'a b' }));
  fireEvent.click(button);
  expect(await screen.findByText(/Distillation skipped/)).toBeInTheDocument();
  expect(fetch.mock.calls.map(([path]) => path)).toContain('/distill/a%20b');
  act(() => host.setScope({ sessionId: null }));
  expect(button).toBeDisabled();
});
