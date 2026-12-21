import { useEffect } from 'react';
import { AgentBindings, packages } from '@/integration/packages';
import { testSdk } from '@/integration/render';
import { AgentBindings as AgentPorts } from '@/plugins/packages/AgentProvider';
import { PackageBindings } from '@/plugins/packages/composition';
import { useAgentPorts } from '@agistack/agent-runtime-ui/ports';
import { act, cleanup, render, renderHook, waitFor } from '@testing-library/react';
import { afterEach, expect, it, vi } from 'vitest';
import type { HostRuntimeBridgeApi, PluginUiSdk } from '../../host/PluginUiSdk';
import { useAgentRuntimeController } from '@agistack/agent-runtime-ui/testing';
import { useSessionStore } from '@agistack/agent-runtime-ui/testing';

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
  useSessionStore.getState().reset();
});

it('starts legacy chat with the initial plan handlers and keeps its editor across plan changes', () => {
  const sdk = testSdk('plan-todo');
  const start = vi.fn();
  function LegacyChat() {
    // The 0.2 client restarts its socket whenever the hydration map changes.
    const { refreshByTool } = useAgentPorts();
    useEffect(() => { start([...refreshByTool.keys()]); }, [refreshByTool]);
    return <textarea />;
  }
  const tree = (enabled: boolean) => (
    <packages.plan.PlanProvider sdk={sdk}>
      <PackageBindings value={{ agent: packages.agent, plan: enabled ? packages.plan : undefined }}>
        <AgentPorts><LegacyChat /></AgentPorts>
      </PackageBindings>
    </packages.plan.PlanProvider>
  );
  const view = render(tree(true));
  expect(start).toHaveBeenCalledExactlyOnceWith(expect.arrayContaining(['submit_plan', 'todo_write']));
  const editor = view.getByRole('textbox');
  view.rerender(tree(false));
  expect(view.getByRole('textbox')).toBe(editor);
  view.rerender(tree(true));
  expect(view.getByRole('textbox')).toBe(editor);
});

it('never creates a phantom session after a failed listing, even when a prior create lost its response', async () => {
  vi.stubGlobal('WebSocket', class { close() {} });
  let lists = 0;
  let creates = 0;
  const fetch = vi.fn(async (path: string, init?: RequestInit) => {
    if (path === '/sessions') {
      if (init?.method === 'POST') {
        creates++;
        throw new TypeError('receipt lost');
      }
      if (++lists === 1) throw new TypeError('offline');
      return [];
    }
    if (path === '/permissions') return {preset:'readonly'};
    return [];
  });
  const sdk = { routes: { fetch }, events: {subscribe: () => () => {}} } as unknown as PluginUiSdk;
  const host = { setActiveScopeKey:vi.fn(), setRuntimeError:vi.fn(), setConnectionStatus:vi.fn() } as unknown as HostRuntimeBridgeApi;
  const {result} = renderHook(() => useAgentRuntimeController(sdk, host), { wrapper: AgentBindings });
  await waitFor(() => expect(lists).toBe(1));
  expect(creates).toBe(0);
  await waitFor(() => expect(result.current.restoreIssue).toBe('catalog'));
  act(() => result.current.retryRestore?.());
  await waitFor(() => expect(result.current.restoreIssue).toBe('creation'));
  expect(creates).toBe(1);
  act(() => result.current.retryRestore?.());
  await waitFor(() => expect(lists).toBe(3));
  expect(creates).toBe(1);
});

it.each(['delete', 'new', 'fork'])('keeps C and its preset when %s finishes after the user left A', async (operation) => {
  vi.stubGlobal('WebSocket', class { close() {} });
  let finish!: () => void;
  const snapshotReads: string[] = [];
  const fetch = async (path: string, init?: RequestInit) => {
    if (path === '/sessions' && init?.method !== 'POST') return ['A', 'B', 'C'].map(session_id => ({session_id}));
    if (path === '/permissions') return {preset: 'read_only'};
    if (path === '/sessions/A' && init?.method === 'DELETE') {
      await new Promise<void>(resolve => { finish = resolve; });
      return {id: 'A', deleted: true};
    }
    if ((path === '/sessions' || path === '/sessions/A/fork') && init?.method === 'POST') {
      await new Promise<void>(resolve => { finish = resolve; });
      return {session_id: 'D'};
    }
    if (/^\/sessions\/[ABCD]$/.test(path)) {
      snapshotReads.push(path);
      return {
        session_id: path.at(-1), tool_cards: [], pending_hitl_calls: [],
        event_count: 0, current_turn: 0, last_turn_end_reason: null,
      };
    }
    return [];
  };
  const sdk = { routes: { fetch }, events: {subscribe: () => () => {}} } as unknown as PluginUiSdk;
  const host = { navigate: vi.fn(), setActiveScopeKey:vi.fn(), setRuntimeError:vi.fn(), setConnectionStatus:vi.fn() } as unknown as HostRuntimeBridgeApi;
  const {result} = renderHook(() => useAgentRuntimeController(sdk, host), { wrapper: AgentBindings });
  await waitFor(() => expect(useSessionStore.getState().activeSessionId).toBe('A'));
  const pending = operation === 'delete' ? result.current.handleDeleteSession('A')
    : operation === 'new' ? result.current.handleNewSession() : result.current.handleFork();
  await act(async () => result.current.selectAndHydrate('C'));
  act(() => useSessionStore.getState().setSelectedPresetId('selected-for-C'));
  await act(async () => { finish(); await pending; });
  expect(useSessionStore.getState().sessions).toEqual(operation === 'delete' ? ['B', 'C'] : ['D', 'A', 'B', 'C']);
  expect(useSessionStore.getState().activeSessionId).toBe('C');
  expect(useSessionStore.getState().presetOverrides.C).toBe('selected-for-C');
  expect(snapshotReads).toEqual(['/sessions/A', '/sessions/C']);
  expect(host.navigate).not.toHaveBeenCalled();
});

it('does not reinsert session data from late writes after the agent store resets', async () => {
  vi.stubGlobal('WebSocket', class { close() {} });
  let finish!: () => void;
  const pending = new Promise<void>(resolve => { finish = resolve; });
  const fetch = async (path: string, init?: RequestInit) => {
    if (init?.method === 'PUT' || init?.method === 'POST') {
      await pending;
      return { session_id: 'created', updated: true };
    }
    if (path === '/sessions') return [{ session_id: 'A' }];
    if (path === '/permissions') return { preset: 'read_only' };
    if (path === '/sessions/A') return {
      session_id: 'A', tool_cards: [], pending_hitl_calls: [],
      event_count: 0, current_turn: 0, last_turn_end_reason: null,
    };
    return [];
  };
  const sdk = { routes: { fetch }, events: { subscribe: () => () => {} } } as unknown as PluginUiSdk;
  const host = {
    setActiveScopeKey: vi.fn(), setRuntimeError: vi.fn(), setConnectionStatus: vi.fn(),
  } as unknown as HostRuntimeBridgeApi;
  const {result} = renderHook(() => useAgentRuntimeController(sdk, host), { wrapper: AgentBindings });
  await waitFor(() => expect(useSessionStore.getState().activeSessionId).toBe('A'));
  const rename = result.current.handleRenameSession('A', 'previous title');
  const meta = result.current.handleUpdateSessionMeta('A', {pinned: true});
  act(() => useSessionStore.getState().setActiveSession(null));
  const send = result.current.handleSendMessage('previous draft');
  act(() => useSessionStore.getState().reset());
  await act(async () => { finish(); await Promise.all([rename, meta, send]); });
  expect(useSessionStore.getState().sessionSummaries).toEqual({});
  expect(useSessionStore.getState().sessions).toEqual([]);
  expect(useSessionStore.getState().activeSessionId).toBeNull();
});
