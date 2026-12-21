import '@testing-library/jest-dom/vitest';
import { expect, it, vi } from 'vitest';
import { createTestUiSdk } from '@agistack/plugin-testkit/ui';
import { act, render, screen } from '@testing-library/react';
import { SkillsPanel } from './SkillsPanel';
import { SkillsProvider } from './SkillsProvider';

const hostRuntime = {
  notify: vi.fn(), navigate: vi.fn(), setConnectionStatus: vi.fn(),
  setRuntimeError: vi.fn(), setActiveScopeKey: vi.fn(),
};

it('renders rules only while mounted and cannot rescan without an active workspace', async () => {
  const fetch = vi.fn(async (path: string) =>
    path === '/rules' ? [{ name: 'AGENTS.md', path: '/docs/AGENTS.md', byte_len: 14 }] : []);
  const { sdk } = createTestUiSdk('agistack.skills-rules', { fetch });
  const resources = <SkillsPanel countWorkflows={vi.fn()} />;
  const { rerender } = render(resources);
  expect(fetch).not.toHaveBeenCalled();
  rerender(<SkillsProvider sdk={sdk} hostRuntime={hostRuntime}>{resources}</SkillsProvider>);
  expect(await screen.findByText('AGENTS.md (14 B)')).toBeInTheDocument();
  expect(screen.getByText('0 enabled / 0')).toBeInTheDocument();
  expect(screen.getByRole('button', { name: 'Rescan Workspace' })).toBeDisabled();
  expect(fetch.mock.calls.map(([path]) => path)).toEqual(['/skills', '/rules']);
  await act(async () => rerender(resources));
  expect(screen.queryByText('AGENTS.md (14 B)')).toBeNull();
  expect(fetch).toHaveBeenCalledTimes(2);
});
