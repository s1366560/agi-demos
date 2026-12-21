import '@testing-library/jest-dom/vitest';
import { act, render, screen, waitFor } from '@testing-library/react';
import { expect, it, vi } from 'vitest';
import { createTestUiSdk } from '@agistack/plugin-testkit/ui';
import { SessionProviderHost, type PluginNotice } from '@agistack/plugin-ui-sdk';
import { TeamProvider } from './TeamProvider';
import { TeamBoardView } from './TeamBoardPanel';

const hostRuntime = {
  notify: vi.fn(), navigate: vi.fn(), setConnectionStatus: vi.fn(),
  setRuntimeError: vi.fn(), setActiveScopeKey: vi.fn(),
};
const blocked = { id: 'a', status: 'blocked', blocked_by: ['dep'], subject: 'secret title', write_scopes: ['/private/path'], revision: 2 };

it('follows blocked tasks without leaking task content or acting on obsolete links', async () => {
  const publishNotice = vi.fn<(notice: PluginNotice) => void>();
  const withdrawNotice = vi.fn();
  const navigate = vi.fn();
  const scope = createTestUiSdk('agistack.subagent-team', {
    scope: { sessionId: 's1', locale: 'zh-CN', projections: { team_tasks: [blocked] } },
    ui: { publishNotice, withdrawNotice, navigate },
    fetch: async () => ({}),
  });
  const wrapper = (visible: boolean) => <TeamProvider sdk={scope.sdk} hostRuntime={hostRuntime}>
    {visible && <TeamBoardView sdk={scope.sdk} />}
  </TeamProvider>;
  const { rerender } = render(wrapper(false));
  await waitFor(() => expect(publishNotice).toHaveBeenCalled());
  const first = publishNotice.mock.calls.find(([issue]) => issue.title.includes('受阻'))![0];
  expect(first).toMatchObject({ viewId: 'agistack.subagent-team:team', sessionId: 's1', suppressWhenVisible: true });
  expect(JSON.stringify(first)).not.toMatch(/private|secret/);
  await act(async () => first.action?.run());
  expect(navigate).toHaveBeenCalledWith('agistack.subagent-team:team');
  rerender(wrapper(true));
  expect(screen.getByText('secret title')).toBeInTheDocument();
  expect(screen.getByRole('button', { name: '受阻' })).toHaveAttribute('aria-pressed', 'true');
  act(() => scope.setScope({ projections: { team_tasks: [{ ...blocked, status: 'completed' }] } }));
  expect(withdrawNotice).toHaveBeenCalledWith(first.id, 'resolved');
  act(() => scope.setScope({ sessionId: 's2', projections: { team_tasks: [] } }));
  await act(async () => first.action?.run());
  expect(navigate).toHaveBeenCalledTimes(1);
  expect(screen.queryByText('secret title')).toBeNull();
});

it('checks failures on startup and reconnect without retrying a child task', async () => {
  const publishNotice = vi.fn<(notice: PluginNotice) => void>();
  const withdrawNotice = vi.fn();
  const navigate = vi.fn();
  let reload!: () => void;
  let failed = 2;
  const fetch = vi.fn(async (_path: string, _init?: RequestInit) => failed);
  const { sdk } = createTestUiSdk('agistack.subagent-team', {
    scope: { sessionId: 'current' }, fetch, ui: { publishNotice, withdrawNotice, navigate },
  });
  const runtime = { ...hostRuntime, onReconnect: (fn: () => void) => { reload = fn; return () => { }; } };
  render(<SessionProviderHost provider={<TeamProvider sdk={sdk} hostRuntime={runtime}>{null}</TeamProvider>}>
    <TeamBoardView sdk={sdk} />
  </SessionProviderHost>);
  const notice = await waitFor(() => {
    expect(publishNotice).toHaveBeenCalledTimes(1);
    return publishNotice.mock.calls[0][0];
  });
  expect(screen.getByText(/2 subagents failed/)).toBeInTheDocument();
  await act(async () => notice.action?.run());
  expect(navigate).toHaveBeenCalledWith('agistack.subagent-team:team');
  failed = 0;
  await act(async () => reload());
  expect(withdrawNotice).toHaveBeenCalledWith(notice.id, 'resolved');
  expect(screen.queryByText(/subagents failed/)).toBeNull();
  expect(fetch.mock.calls.every(([path, init]) => path.startsWith('/status?') && path.includes('session_id=current') && !init?.method)).toBe(true);
});
