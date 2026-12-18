import { act, cleanup, fireEvent, screen, waitFor, within } from '@testing-library/react';
import { afterEach, expect, it, vi } from 'vitest';
import { AgentPortsProvider, AgentRuntimeProvider, ChatWorkbench } from '@agistack/agent-runtime-ui';
import type { AgentPorts } from '@agistack/agent-runtime-ui/ports';
import { useAgentRuntime } from '@agistack/agent-runtime-ui/provider';
import { useSessionStore } from '@agistack/agent-runtime-ui/testing';
import { host, render, testSdk } from '@/integration/render';
import type { SessionSnapshotDto } from '@/generated/SessionSnapshotDto';

afterEach(() => {
  cleanup();
  useSessionStore.getState().reset();
});

function gate() {
  let release!: () => void;
  const pending = new Promise<void>(resolve => { release = resolve; });
  return { pending, release };
}

function start({ workspace = false, empty = false, failFirst = false } = {}) {
  const catalog = gate(), history = gate();
  let attempts = 0;
  const client = testSdk('agent-runtime');
  const fetch = vi.fn(async (path: string, init?: RequestInit) => {
    if (path === '/sessions') {
      if (init?.method === 'POST') return { session_id: 'created' };
      await catalog.pending;
      if (failFirst && attempts++ === 0) throw new Error('offline');
      return empty ? [] : [{ session_id: 'saved' }];
    }
    if (path === '/permissions') return { preset: 'read_only' };
    if (path === '/sessions/saved' || path === '/sessions/created') {
      await history.pending;
      return {
        session_id: path.slice(10), tool_cards: [], pending_hitl_calls: [], current_turn: 0, event_count: 0,
        total_usage: { prompt_tokens: 0, completion_tokens: 0, cached_tokens: 0, cache_write_tokens: 0 },
        active_surface_count: 0, plugin_projections: {}, team_tasks: [], last_turn_end_reason: null,
        pending_inbox_next_turn: 0, pending_inbox_next_step: 0,
      } satisfies SessionSnapshotDto;
    }
    return [];
  });
  const sdk = { ...client, routes: {
    ...client.routes, fetch: fetch as typeof client.routes.fetch,
    fetchWithHeaders: async <T,>(path: string, init?: RequestInit) => ({
      data: await fetch(path, init) as T, headers: new Headers(),
    }),
  } };
  const ports: AgentPorts = {
    workspace: workspace ? {
      ensureRoot: async () => '/project', files: async () => [], reload: async () => {},
      draft: () => ({
        workspace_id: 'local', revision: 1,
        folders: [{ path: '/project', source_root: '/project', branch: null, head: null }],
      }),
    } : undefined,
    createSocket: () => ({ connect() {}, close() {}, send: () => true }),
    restoreStage: (_, work) => work, defaultWorkspaceRoot: null,
    listSkills: async () => [], refreshByTool: new Map(), onResume: () => () => {},
    mode: 'execute', pendingApproval: false, todoCount: 0,
    ModeToggle: () => null, TodoDock: () => null, ModelSelector: () => null, PlanReviewCard: () => null,
  };
  const send = vi.fn();
  function Chat() {
    const runtime = useAgentRuntime();
    return <>
      <button onClick={() => void runtime.handleNewSession()}>New local draft</button>
      <ChatWorkbench sdk={sdk} onSend={send} onSteer={vi.fn()} onCancel={vi.fn()} onFork={vi.fn()} />
    </>;
  }
  render(<AgentPortsProvider value={ports}>
    <AgentRuntimeProvider sdk={sdk} hostRuntime={host}><Chat /></AgentRuntimeProvider>
  </AgentPortsProvider>);
  return { catalog, history, send };
}

it.each([false, true])('waits for a session owner before accepting the first input (workspace %s)', async workspace => {
  const { catalog, history, send } = start({ workspace });
  expect(screen.queryByRole('textbox')).toBeNull();
  expect(document.querySelector('.starter-chip')).toBeNull();
  await act(async () => catalog.release());
  const editor = await screen.findByRole('textbox');
  expect(useSessionStore.getState().activeSessionId).toBe('saved');
  fireEvent.change(editor, { target: { value: 'first message' } });
  await act(async () => history.release());
  expect(screen.getByRole('textbox')).toBe(editor);
  expect(editor).toHaveValue('first message');
  fireEvent.click(document.querySelector('.composer-send-btn')!);
  await waitFor(() => expect(send).toHaveBeenCalledWith('first message'));
});

it('keeps a new workspace draft when an older session listing arrives', async () => {
  const { catalog, send } = start({ workspace: true });
  fireEvent.click(screen.getByText('New local draft'));
  const editor = await screen.findByRole('textbox');
  fireEvent.change(editor, { target: { value: 'private draft' } });
  await act(async () => catalog.release());
  expect(useSessionStore.getState().activeSessionId).toBeNull();
  expect(screen.getByRole('textbox')).toHaveValue('private draft');
  expect(send).not.toHaveBeenCalled();
});

it('can send without a workspace after the last saved session is removed', async () => {
  const { catalog, history, send } = start({ empty: true });
  await act(async () => { catalog.release(); history.release(); });
  await waitFor(() => expect(useSessionStore.getState().activeSessionId).toBe('created'));
  act(() => useSessionStore.getState().removeSessionLocal('created'));
  const editor = await screen.findByRole('textbox');
  fireEvent.change(editor, { target: { value: 'start again' } });
  fireEvent.click(document.querySelector('.composer-send-btn')!);
  await waitFor(() => expect(send).toHaveBeenCalledWith('start again'));
});

it('keeps recovery and local draft creation available after a failed listing', async () => {
  const { catalog } = start({ workspace: true, failFirst: true });
  await act(async () => catalog.release());
  expect(await screen.findByRole('alert')).toBeVisible();
  expect(screen.queryByRole('textbox')).toBeNull();
  fireEvent.click(screen.getByText('New local draft'));
  expect(await screen.findByRole('textbox')).toBeEnabled();
});

it('never moves unbound input into a conversation discovered on retry', async () => {
  const { catalog, history, send } = start({ failFirst: true });
  await act(async () => catalog.release());
  const alert = await screen.findByRole('alert');
  expect(screen.queryByRole('textbox')).toBeNull();
  fireEvent.click(within(alert).getByRole('button'));
  await waitFor(() => expect(useSessionStore.getState().activeSessionId).toBe('saved'));
  await act(async () => history.release());
  expect(screen.getByRole('textbox')).toHaveValue('');
  expect(send).not.toHaveBeenCalled();
});
