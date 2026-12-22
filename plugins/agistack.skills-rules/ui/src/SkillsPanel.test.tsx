import '@testing-library/jest-dom/vitest';
import { expect, it, vi } from 'vitest';
import { createTestUiSdk } from '@agistack/plugin-testkit/ui';
import { act, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { SkillsPanel, SkillsSettingsView } from './SkillsPanel';
import { SkillsProvider, useListSkills } from './SkillsProvider';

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
  // The inline alert commits before the provider's effect publishes to the host.
  const refresh = screen.getByRole('button',{name:'Refresh'});
  await waitFor(() => {
    expect(refresh).toBeEnabled();
    expect(ui.publishNotice).toHaveBeenLastCalledWith(expect.objectContaining({
      id:'skills-workspace', viewId:'agistack.mcp:mcp', suppressWhenVisible:true,
      action:expect.objectContaining({id:'open_record'}),
    }));
  });
  const notice = ui.publishNotice.mock.calls.at(-1)?.[0];
  expect(JSON.stringify(notice)).not.toMatch(/internal|private/);
  unavailable = true;
  await act(async () => { fireEvent.click(refresh); });
  expect(fetch.mock.calls.filter(([path])=>path === '/skills')).toHaveLength(2);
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

it('toggles skills safely, filters by policy, and inspects lazy skill details', async () => {
  const fetch = vi.fn(async (path: string, init?: RequestInit) => {
    if (path === '/rules') return [];
    if (path === '/skills') {
      return [
        {
          name: 'rust-perf',
          description: 'Profile Rust crates',
          source_scope: 'workspace',
          enabled: true,
          allowed_tools: ['bash'],
          resources: [],
          invocation: { model_invocable: true, user_invocable: true },
        },
        {
          name: 'prod-deploy',
          description: 'Manual production deploy',
          source_scope: 'user',
          enabled: true,
          allowed_tools: [],
          resources: [],
          invocation: { model_invocable: false, user_invocable: true },
        },
      ];
    }
    if (path === '/skills/rust-perf' && init?.method === 'PUT') {
      return {
        name: 'rust-perf',
        description: 'Profile Rust crates',
        source_scope: 'workspace',
        enabled: false,
        allowed_tools: ['bash'],
        resources: [],
        invocation: { model_invocable: true, user_invocable: true },
      };
    }
    if (path === '/skills/rust-perf') {
      return {
        summary: {
          name: 'rust-perf',
          description: 'Profile Rust crates',
          source_scope: 'workspace',
          enabled: false,
          allowed_tools: ['bash'],
          resources: ['references/checklist.md'],
          invocation: { model_invocable: true, user_invocable: true },
          resource_base: { kind: 'directory', path: '/repo/.agents/skills/rust-perf' },
        },
        content: '---\nname: rust-perf\ndescription: Profile Rust crates\n---\nMeasure first.',
        revision: 1,
        editable: true,
      };
    }
    return {};
  });
  const { sdk } = createTestUiSdk('agistack.skills-rules', { fetch });
  render(
    <SkillsProvider sdk={sdk} hostRuntime={hostRuntime}>
      <SkillsPanel countWorkflows={vi.fn(async () => 0)} />
    </SkillsProvider>,
  );

  expect(await screen.findByText('rust-perf')).toBeInTheDocument();
  expect(screen.getByText('prod-deploy')).toBeInTheDocument();

  fireEvent.click(screen.getByLabelText('Enable skill rust-perf'));
  await waitFor(() => expect(screen.getByText('1 enabled / 2')).toBeInTheDocument());

  fireEvent.click(screen.getAllByRole('button', { name: 'Inspect' })[0]);
  expect(await screen.findByTestId('skill-detail-drawer')).toBeInTheDocument();
  expect(await screen.findByText('references/checklist.md')).toBeInTheDocument();
  fireEvent.click(screen.getByRole('button', { name: 'Close' }));
  expect(screen.queryByTestId('skill-detail-drawer')).toBeNull();

  fireEvent.click(screen.getByRole('button', { name: 'User only' }));
  expect(screen.queryByText('rust-perf')).toBeNull();
  expect(screen.getByText('prod-deploy')).toBeInTheDocument();
});

it('displays scan diagnostics, renders Markdown preview with Raw toggle, and auto-refreshes on skills.changed', async () => {
  let skillList = [
    {
      name: 'alpha-skill',
      description: 'First version',
      source_scope: 'workspace',
      enabled: true,
      allowed_tools: [],
      resources: [],
      invocation: { model_invocable: true, user_invocable: true },
    },
  ];
  const fetch = vi.fn(async (path: string) => {
    if (path === '/rules') return [];
    if (path === '/skills/alpha-skill') {
      return {
        summary: skillList[0],
        content: '---\nname: alpha-skill\ndescription: First version\n---\n\n## Rendered Body\nDetails here.',
        revision: 1,
        editable: true,
      };
    }
    if (path === '/reload') return { skills_count: skillList.length, rules_count: 0 };
    return skillList;
  });
  const fetchWithHeaders = vi.fn(async (path: string) => ({
    data: await fetch(path),
    headers: new Headers({
      'x-agistack-skills-scan': JSON.stringify({
        read_errors: 0,
        oversized: 1,
        truncated: 0,
        invalid_frontmatter: 2,
      }),
    }),
  }));
  const { sdk, emit } = createTestUiSdk('agistack.skills-rules', {
    fetch,
    fetchWithHeaders,
    ui: {
      Markdown: ({ text }: { text: string }) => <div data-testid="mock-md">{text}</div>,
    },
  });

  render(
    <SkillsSettingsView
      sdk={sdk}
      section={{} as never}
      canManageConfig
      onClose={() => {}}
      onRefreshAssembly={async () => {}}
      onSave={async () => {}}
    />,
  );

  expect(await screen.findByText('alpha-skill')).toBeInTheDocument();
  const diag = screen.getByTestId('skills-scan-diagnostics');
  expect(diag).toHaveTextContent('2 invalid frontmatter');
  expect(diag).toHaveTextContent('1 oversized');

  fireEvent.click(screen.getByRole('button', { name: 'Inspect' }));
  const md = await screen.findByTestId('skill-detail-markdown');
  expect(md).toHaveTextContent('## Rendered Body');
  expect(md).not.toHaveTextContent('name: alpha-skill');
  fireEvent.click(screen.getByTestId('skill-detail-mode-toggle'));
  expect(screen.getByTestId('skill-detail-raw')).toHaveTextContent('name: alpha-skill');
  fireEvent.click(screen.getByRole('button', { name: 'Close' }));

  skillList = [
    ...skillList,
    {
      name: 'hot-added',
      description: 'Live watched',
      source_scope: 'workspace',
      enabled: true,
      allowed_tools: [],
      resources: [],
      invocation: { model_invocable: true, user_invocable: true },
    },
  ];
  act(() => {
    emit('skills.changed', { reason: 'fs_watch' });
  });
  expect(await screen.findByText('hot-added')).toBeInTheDocument();
});

it('queries /skills?workspace=none for no-workspace drafts in useListSkills', async () => {
  const fetch = vi.fn(async (_path: string) => []);
  const { sdk } = createTestUiSdk('agistack.skills-rules', { fetch });
  let listFn!: ReturnType<typeof useListSkills>;
  function Capture() {
    listFn = useListSkills();
    return null;
  }
  render(
    <SkillsProvider sdk={sdk} hostRuntime={hostRuntime}>
      <Capture />
    </SkillsProvider>,
  );
  await listFn(null, null);
  await listFn(null, { workspace_id: 'w1', revision: 1, folders: [] });
  expect(fetch.mock.calls.map(([p]) => p)).toEqual([
    '/skills?workspace=none',
    '/skills?workspace=none',
  ]);
});
