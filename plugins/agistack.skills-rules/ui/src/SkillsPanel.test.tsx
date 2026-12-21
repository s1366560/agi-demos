import '@testing-library/jest-dom/vitest';
import { expect, it, vi } from 'vitest';
import { createTestUiSdk } from '@agistack/plugin-testkit/ui';
import { act, fireEvent, render, screen, waitFor } from '@testing-library/react';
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

it.each(['rescan','toggle'])('keeps a failed %s pending until a verified read without replay', async kind => {
  const error = Error('/private/diagnostic');
  const rescan = vi.fn().mockRejectedValue(error);
  const ui = {notify:vi.fn(),navigate:vi.fn(),publishNotice:vi.fn(),withdrawNotice:vi.fn()};
  let unavailable = false;
  const fetch = vi.fn(async (path:string, init?:RequestInit) => {
    if (init?.method || unavailable) throw error;
    return path === '/skills' ? [{name:'internal',source_scope:'user',enabled:true,resources:[]}] : [];
  });
  const {sdk} = createTestUiSdk('agistack.skills-rules',{ui,fetch});
  const panel = (visible:boolean) => <SkillsProvider sdk={sdk} hostRuntime={hostRuntime}>
    {visible && <SkillsPanel rescan={rescan} countWorkflows={vi.fn()}/>}
  </SkillsProvider>;
  const mounted = render(panel(true));
  const toggle = await screen.findByRole('checkbox');
  const scan = screen.getByRole('button',{name:'Rescan Workspace'});
  fireEvent.click(kind === 'toggle' ? toggle : scan);
  expect(await screen.findByRole('alert')).not.toHaveTextContent('private');
  expect(toggle).toBeDisabled();
  expect(scan).toBeDisabled();
  const notice = ui.publishNotice.mock.calls.at(-1)?.[0];
  expect(notice.suppressWhenVisible).toBe(true);
  expect(JSON.stringify(notice)).not.toMatch(/internal|private/);
  unavailable = true;
  await act(async () => { fireEvent.click(screen.getByRole('button',{name:'Refresh'})); });
  expect(ui.withdrawNotice).not.toHaveBeenCalledWith(notice.id,'resolved');
  mounted.rerender(panel(false));
  await act(async () => { await notice.action.run(); });
  expect(ui.navigate).toHaveBeenCalledWith('agistack.mcp:mcp');
  unavailable = false;
  mounted.rerender(panel(true));
  await waitFor(()=>expect(ui.withdrawNotice).toHaveBeenCalledWith(notice.id,'resolved'));
  expect(screen.getByRole('checkbox')).toBeEnabled();
  expect(rescan).toHaveBeenCalledTimes(kind === 'rescan' ? 1 : 0);
  expect(fetch.mock.calls.filter(([,init])=>init?.method)).toHaveLength(kind === 'toggle' ? 1 : 0);
  expect(ui.notify).not.toHaveBeenCalled();
  mounted.unmount();
});

it('ignores an old skills read after reopening and losing the response to a write', async () => {
  let finish!: (skills: unknown[]) => void;
  const waiting = new Promise<unknown[]>(resolve => { finish = resolve; });
  const ui = { publishNotice: vi.fn(), withdrawNotice: vi.fn() };
  const fetch = vi.fn().mockReturnValueOnce(waiting).mockResolvedValueOnce([])
    .mockResolvedValueOnce([{name:'internal', source_scope:'user', enabled:true, resources:[]}])
    .mockResolvedValueOnce([]).mockRejectedValueOnce(Error('/private/diagnostic'));
  const { sdk } = createTestUiSdk('agistack.skills-rules', { fetch, ui, scope:{locale:'zh-CN'} });
  const panel = (visible:boolean) => <SkillsProvider sdk={sdk} hostRuntime={hostRuntime}>
    {visible && <SkillsPanel countWorkflows={vi.fn()}/>}
  </SkillsProvider>;
  const mounted = render(panel(true));
  mounted.rerender(panel(false));
  mounted.rerender(panel(true));
  fireEvent.click(await screen.findByRole('checkbox'));
  expect(await screen.findByRole('alert')).toHaveTextContent('技能切换结果尚未确认');
  await act(async () => finish([]));
  expect(screen.getByRole('checkbox')).toBeDisabled();
  expect(screen.getByRole('alert')).toHaveTextContent('技能切换结果尚未确认');
  mounted.unmount();
});

it('lets a reopened panel refresh once when an in-flight rescan finishes', async () => {
  let finish!: () => void;
  const rescan = vi.fn(() => new Promise<void>(resolve => { finish = resolve; }));
  const fetch = vi.fn(async (url:string) => url === '/skills'
    ? [{name:'internal', source_scope:'user', enabled:true, resources:[]}] : []);
  const { sdk } = createTestUiSdk('agistack.skills-rules', { fetch });
  const panel = (visible:boolean) => <SkillsProvider sdk={sdk} hostRuntime={hostRuntime}>
    {visible && <SkillsPanel rescan={rescan} countWorkflows={async () => 2}/>}
  </SkillsProvider>;
  const mounted = render(panel(true));
  fireEvent.click(await screen.findByRole('button',{name:'Rescan Workspace'}));
  mounted.rerender(panel(false));
  mounted.rerender(panel(true));
  expect(screen.queryByRole('checkbox')).toBeNull();
  await act(async () => finish());
  expect(screen.getByRole('checkbox')).toBeEnabled();
  expect(rescan).toHaveBeenCalledTimes(1);
  expect(fetch).toHaveBeenCalledTimes(4);
  mounted.unmount();
});
