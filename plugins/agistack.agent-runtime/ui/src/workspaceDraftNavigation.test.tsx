import { act, cleanup, renderHook, waitFor } from '@testing-library/react';
import { afterEach, expect, it, vi } from 'vitest';
import { createTestUiSdk } from '@agistack/plugin-testkit/ui';
import type { HostRuntimeBridgeApi } from '@agistack/plugin-ui-sdk';
import { AgentPortsProvider, type AgentPorts } from './ports';
import { useSessionStore } from './sessionStore';
import { useAgentRuntimeController } from './useAgentRuntimeController';
import { useComposerDraft } from './composer/useComposerDraft';

afterEach(() => {
  cleanup();
  useSessionStore.getState().reset();
});

async function setup() {
  const fetch = vi.fn(async (path: string, init?: RequestInit) => {
    if (path === '/sessions') return [{ session_id: 'saved' }];
    if (path === '/sessions/saved') return { session_id: 'saved', tool_cards: [], pending_hitl_calls: [] };
    if (path.endsWith('/attachments') && init?.method === 'POST') {
      const { session_id, filename } = JSON.parse(String(init.body));
      return { session_id, filename, id: 'uploaded' };
    }
    return [];
  });
  const { sdk } = createTestUiSdk('agistack.agent-runtime', { fetch });
  let command!: (name: string) => void;
  const host: HostRuntimeBridgeApi = {
    setConnectionStatus: vi.fn(), setRuntimeError: vi.fn(), setActiveScopeKey: vi.fn(),
    notify: vi.fn(), navigate: vi.fn(),
    onMenuCommand: cb => { command = cb; return () => {}; },
  };
  const connect = vi.fn();
  const close = vi.fn();
  const ports: AgentPorts = {
    workspace: {
      ensureRoot: async () => '/default', files: async () => [], reload: async () => {},
      draft: (path = '/default') => ({
        workspace_id: path, revision: 1, folders: [{ path, source_root: path, branch: null, head: null }],
      }),
    },
    createSocket: () => ({ connect, close, send: () => true }),
    restoreStage: (_, work) => work, defaultWorkspaceRoot: '/default',
    listSkills: async () => [], refreshByTool: new Map(), onResume: () => () => {},
    mode: 'execute', pendingApproval: false, todoCount: 0,
    ModeToggle: () => null, TodoDock: () => null, ModelSelector: () => null, PlanReviewCard: () => null,
  };
  const { result, rerender, unmount } = renderHook(() => {
    const actions = useAgentRuntimeController(sdk, host);
    const active = useSessionStore(s => s.activeSessionId);
    const editor = useComposerDraft(active, sdk.routes, 'en', actions.localSession?.id);
    return { actions, active, editor };
  }, { wrapper: ({ children }) => <AgentPortsProvider value={ports}>{children}</AgentPortsProvider> });
  await waitFor(() => expect(result.current.active).toBe('saved'));
  await act(() => result.current.actions.handleNewSession('/project'));
  act(() => {
    result.current.actions.editDraft?.({ mode: 'plan', preset: 'reviewer' });
    result.current.editor.setDraft('unfinished');
  });
  await act(() => result.current.editor.attachFiles([new File(['hello'], 'proof.txt')] as unknown as FileList));
  const draft = result.current.actions.localSession!;
  const attachment = result.current.editor.staged[0];
  await act(() => result.current.actions.selectAndHydrate('saved'));
  expect(result.current.editor.text).toBe('');
  expect(result.current.editor.staged).toEqual([]);
  act(() => result.current.editor.setDraft('saved session input'));
  return { result, draft, attachment, fetch, host, menu: () => command('new-session'),
    ports, connect, close, rerender, unmount };
}

it('reports the failed session action without copying a server diagnostic into the shell', async () => {
  const { result, host, fetch } = await setup();
  fetch.mockRejectedValueOnce(new Error('private server response'));
  await act(() => result.current.actions.handleRenameSession('saved', 'new title'));
  expect(host.notify).toHaveBeenCalledWith('Could not rename the session.');
  expect(result.current.editor.text).toBe('saved session input');
});

it('keeps the active transport and composer when a hydration provider changes', async () => {
  const { ports, result, fetch, rerender, unmount, connect, close } = await setup();
  fetch.mockClear();
  await act(async () => {
    Object.assign(ports, { refreshByTool: new Map([['review', vi.fn()]]) });
    rerender();
  });
  expect(close).not.toHaveBeenCalled();
  expect(connect).toHaveBeenCalledTimes(1);
  expect(fetch).not.toHaveBeenCalled();
  expect(result.current.editor.text).toBe('saved session input');
  unmount();
  expect(close).toHaveBeenCalledTimes(1);
});

it('resumes unsent input, environment and staged files on global New after visiting a saved session', async () => {
  const { result, draft, attachment, menu, fetch } = await setup();
  act(menu);
  expect(result.current.actions.localSession).toEqual(draft);
  expect(result.current.editor.text).toBe('unfinished');
  expect(result.current.editor.staged).toEqual([attachment]);
  expect(fetch.mock.calls.every(([, init]) => init?.method !== 'POST')).toBe(true);
  await act(async () => {
    expect(await result.current.editor.uploadStaged(draft.id, [attachment.id])).toEqual(['uploaded']);
  });
  expect(fetch).toHaveBeenCalledWith('/sessions/' + draft.id + '/attachments', expect.objectContaining({ method: 'POST' }));
});

it.each(['workspace', 'copy'])('starts empty for an explicit %s action', async action => {
  const { result, draft } = await setup();
  if (action === 'workspace') await act(() => result.current.actions.handleNewSession('/project'));
  else act(() => result.current.actions.copyEnvironment?.(draft.selection!));
  expect(result.current.actions.localSession?.id).not.toBe(draft.id);
  expect(result.current.actions.localSession).toMatchObject({ selection: draft.selection, mode: 'execute', preset: null });
  expect(result.current.editor.text).toBe('');
  expect(result.current.editor.staged).toEqual([]);
});
