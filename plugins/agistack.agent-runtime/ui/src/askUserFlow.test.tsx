import '@testing-library/jest-dom/vitest';
import { act, cleanup, render } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { HostRuntimeBridgeApi, LocalOperation, PluginUiSdk } from '@agistack/plugin-ui-sdk';
import type { OperationReceipt } from '@agistack/plugin-contracts/generated/OperationReceipt';
import type { PendingApprovalDto } from '@agistack/plugin-contracts/generated/PendingApprovalDto';
import type { SessionEventDto } from '@agistack/plugin-contracts/generated/SessionEventDto';
import type { SessionSnapshotDto } from '@agistack/plugin-contracts/generated/SessionSnapshotDto';
import { RecoveryProvider } from './recovery';
import { AgentPortsProvider, type AgentPorts } from './ports';
import type { RecoveryStore } from '@agistack/plugin-ui-sdk';
import { useSessionStore } from './sessionStore';
import { useAgentRuntimeController, type AgentRuntimeActions } from './useAgentRuntimeController';
import { useAgentDelivery } from './useAgentDelivery';
import { createAgentRuntimeClient } from './agentRuntimeClient';

function makePorts(): AgentPorts {
  const NullComp = () => null;
  return {
    createSocket: (_frame, status) => ({
      connect: () => { status(true); },
      close: () => { status(false); },
      send: () => true,
    }),
    restoreStage: (_stage, work) => work,
    defaultWorkspaceRoot: null,
    listSkills: async () => [],
    refreshByTool: new Map(),
    onResume: () => () => {},
    mode: 'execute',
    pendingApproval: false,
    todoCount: 0,
    ModeToggle: NullComp,
    PlanReviewCard: NullComp,
    TodoDock: NullComp,
    ModelSelector: NullComp,
  };
}

function makeSnapshot(overrides: Partial<SessionSnapshotDto> = {}): SessionSnapshotDto {
  return {
    session_id: 'sess-ask',
    event_count: 1,
    plugin_projections: {},
    active_surface_count: 1,
    current_turn: 0,
    total_usage: { prompt_tokens: 0, completion_tokens: 0, cached_tokens: 0, cache_write_tokens: 0 },
    tool_cards: [],
    team_tasks: [],
    pending_inbox_next_turn: 0,
    pending_inbox_next_step: 0,
    pending_hitl_calls: ['ask-1'],
    last_turn_end_reason: 'awaiting_human',
    ...overrides,
  };
}

function makeAskApproval(overrides: Partial<PendingApprovalDto> = {}): PendingApprovalDto {
  return {
    call_id: 'ask-1',
    session_id: 'sess-ask',
    tool_name: 'ask_user',
    kind: 'ask_user',
    reason: 'Pick a synthetic option',
    raw_arguments: '{"question":"Pick a synthetic option","options":["One","Two"]}',
    options: ['One', 'Two'],
    created_at_ms: 1700000001234,
    ...overrides,
  };
}

function makeMemoryRecovery(rememberResult = true) {
  const ops = new Map<string, LocalOperation>();
  const listeners = new Set<(id: string) => void>();
  const store: RecoveryStore = {
    load: vi.fn(async () => ({ draft: '', operations: Array.from(ops.values()) })),
    saveDraft: vi.fn(async () => true),
    remember: vi.fn(async (op: LocalOperation) => {
      if (!rememberResult) return false;
      ops.set(op.id, op);
      return true;
    }),
    forget: vi.fn(async (id: string) => {
      ops.delete(id);
      for (const listener of listeners) listener(id);
      return true;
    }),
    onForget: vi.fn((listener: (id: string) => void) => {
      listeners.add(listener);
      return () => { listeners.delete(listener); };
    }),
  };
  return { store, ops };
}

function makeSdk(fetchImpl: (path: string, init?: RequestInit) => Promise<unknown>): PluginUiSdk {
  return {
    pluginId: 'agistack.agent-runtime',
    scope: {
      getSnapshot: () => ({ sessionId: 'sess-ask', workspaceRoot: null }),
      subscribe: () => () => {},
    },
    commands: { register: () => () => {}, execute: async () => undefined },
    routes: {
      url: (p) => p,
      wsUrl: (p) => p,
      fetch: fetchImpl as PluginUiSdk['routes']['fetch'],
      fetchWithHeaders: async (p, init) => ({
        data: (await fetchImpl(p, init)) as never,
        headers: new Headers(),
      }),
      stream: async function* () {},
      eventSource: async function* () {},
    },
    assets: { url: (p) => p },
    events: {
      publish: vi.fn(async () => ({ delivered: 0 })),
      subscribe: vi.fn(() => () => {}),
    },
    settings: { get: vi.fn(async () => ({})), update: vi.fn(async () => ({})) },
    ui: { navigate: vi.fn(), notify: vi.fn() },
    auth: { getPrincipal: () => null },
  } as unknown as PluginUiSdk;
}

const baseHostRuntime = (): HostRuntimeBridgeApi => ({
  setConnectionStatus: vi.fn(),
  setRuntimeError: vi.fn(),
  setActiveScopeKey: vi.fn(),
  notify: vi.fn(),
  navigate: vi.fn(),
});

afterEach(() => {
  cleanup();
  useSessionStore.getState().reset();
});

beforeEach(() => {
  useSessionStore.getState().reset();
});

describe('ask_user controller and delivery regression flows', () => {
  it('derives expected_turn from tool_call events when snapshot current_turn lags at 0 and guards duplicate rapid calls', async () => {
    const postCalls: Array<{ path: string; body: Record<string, unknown> }> = [];
    let releasePost!: () => void;
    const sdk = makeSdk(async (path, init) => {
      if (path === '/presets') return [];
      if (path === '/permissions') return { preset: 'full_access' };
      if (path === '/sessions') return [{ session_id: 'sess-ask', title: 'Ask' }];
      if (path === '/sessions/sess-ask/approvals') return [];
      if (path === '/sessions/sess-ask/approvals/ask-1' && init?.method === 'POST') {
        const body = JSON.parse(String(init.body ?? '{}')) as Record<string, unknown>;
        postCalls.push({ path, body });
        await new Promise<void>((r) => { releasePost = r; });
        return { operation_id: body.operation_id, status: 'completed' };
      }
      if (path.startsWith('/sessions/sess-ask/events')) return [];
      if (path === '/sessions/sess-ask') return makeSnapshot({ current_turn: 2 });
      return [];
    });

    const host = baseHostRuntime();
    const { store } = makeMemoryRecovery(true);
    let actions!: AgentRuntimeActions;
    function Probe() {
      actions = useAgentRuntimeController(sdk, host);
      return null;
    }

    render(
      <AgentPortsProvider value={makePorts()}>
        <RecoveryProvider value={() => store}>
          <Probe />
        </RecoveryProvider>
      </AgentPortsProvider>,
    );

    const toolCallEvent: SessionEventDto = {
      seq: 3,
      timestamp_ms: 1700000001000,
      event_type: 'tool_call',
      text: null,
      payload: {
        type: 'tool_call',
        data: { turn: 2, step: 1, call_id: 'ask-1', name: 'ask_user', raw_arguments: '{}' },
      },
    };
    act(() => {
      const s = useSessionStore.getState();
      s.setActiveSession('sess-ask');
      s.hydrateSession('sess-ask', [toolCallEvent], makeSnapshot({ current_turn: 0 }));
      s.setApprovals('sess-ask', [makeAskApproval()]);
    });

    let p1!: Promise<unknown>;
    let p2!: Promise<unknown>;
    act(() => {
      p1 = actions.handleResolveApproval('ask-1', 'answer', 'One');
      p2 = actions.handleResolveApproval('ask-1', 'answer', 'One');
    });

    await vi.waitFor(() => {
      expect(postCalls).toHaveLength(1);
    });
    expect(postCalls[0].body.expected_turn).toBe(2);
    releasePost();
    await act(async () => {
      await Promise.all([p1, p2]);
    });
    expect(postCalls).toHaveLength(1);
    expect(store.forget).toHaveBeenCalledTimes(1);
  });

  it('surfaces visible failure when recovery storage refuses remember without silently dropping submission', async () => {
    const sdk = makeSdk(async (path) => {
      if (path === '/presets') return [];
      if (path === '/permissions') return { preset: 'full_access' };
      if (path === '/sessions') return [{ session_id: 'sess-ask', title: 'Ask' }];
      if (path === '/sessions/sess-ask/approvals') return [makeAskApproval()];
      if (path.startsWith('/sessions/sess-ask/events')) return [];
      if (path === '/sessions/sess-ask') return makeSnapshot({ current_turn: 1 });
      return [];
    });

    const host = baseHostRuntime();
    const { store } = makeMemoryRecovery(false);
    let actions!: AgentRuntimeActions;
    function Probe() {
      actions = useAgentRuntimeController(sdk, host);
      return null;
    }

    render(
      <AgentPortsProvider value={makePorts()}>
        <RecoveryProvider value={() => store}>
          <Probe />
        </RecoveryProvider>
      </AgentPortsProvider>,
    );

    act(() => {
      const s = useSessionStore.getState();
      s.setActiveSession('sess-ask');
      s.hydrateSession('sess-ask', [], makeSnapshot({ current_turn: 1 }));
      s.setApprovals('sess-ask', [makeAskApproval()]);
    });

    const outcome = await actions.handleResolveApproval('ask-1', 'answer', 'Draft reply');
    expect(outcome).toMatchObject({ ok: false });
    expect(host.notify).toHaveBeenCalled();
  });

  it('forgets confirmed 409 rejected ask_user reply, refreshes approvals, and returns non-approval error feedback', async () => {
    const sdk = makeSdk(async (path, init) => {
      if (path === '/presets') return [];
      if (path === '/permissions') return { preset: 'full_access' };
      if (path === '/sessions') return [{ session_id: 'sess-ask', title: 'Ask' }];
      if (path === '/sessions/sess-ask/approvals') return [makeAskApproval({ created_at_ms: 1700000009999 })];
      if (path === '/sessions/sess-ask/approvals/ask-1' && init?.method === 'POST') {
        throw Object.assign(new Error('HTTP 409'), {
          status: 409,
          failure: { code: 'STALE_OPERATION' },
        });
      }
      if (path.startsWith('/sessions/sess-ask/events')) return [];
      if (path === '/sessions/sess-ask') return makeSnapshot({ current_turn: 1 });
      return [];
    });

    const host = baseHostRuntime();
    const { store, ops } = makeMemoryRecovery(true);
    let actions!: AgentRuntimeActions;
    function Probe() {
      actions = useAgentRuntimeController(sdk, host);
      return null;
    }

    render(
      <AgentPortsProvider value={makePorts()}>
        <RecoveryProvider value={() => store}>
          <Probe />
        </RecoveryProvider>
      </AgentPortsProvider>,
    );

    act(() => {
      const s = useSessionStore.getState();
      s.setActiveSession('sess-ask');
      s.hydrateSession('sess-ask', [], makeSnapshot({ current_turn: 1 }));
      s.setApprovals('sess-ask', [makeAskApproval()]);
    });

    const outcome = await actions.handleResolveApproval('ask-1', 'answer', 'One');
    expect(outcome).toMatchObject({ ok: false });
    expect(ops.size).toBe(0);
    expect(store.forget).toHaveBeenCalledTimes(1);
    expect(host.notify).toHaveBeenCalledWith(expect.not.stringMatching(/Approval outcome unknown/));
  });

  it('clears rejected approval recovery entries on reload instead of leaving a phantom deferred pendingInput', async () => {
    const { store, ops } = makeMemoryRecovery(true);
    ops.set('op-stale-approval', { id: 'op-stale-approval', kind: 'approval', turn: 1 });

    const receipt: OperationReceipt = {
      operation_id: 'op-stale-approval',
      status: 'rejected',
      revision: 2,
      session_id: 'sess-ask',
      message_id: 'op-op-stale-approval',
      task_id: null,
      successor_id: null,
      session_created_at_ms: null,
      final_text: null,
      failure: {
        domain: 'coordination',
        code: 'STALE_OPERATION',
        effect: 'none',
        diagnostic_id: 'diag-1',
        operation_id: 'op-stale-approval',
        retry_after_ms: null,
        actions: [],
      },
      tool_review: null,
      tool_reviews: null,
    };

    const sdk = makeSdk(async (path) => {
      if (path.startsWith('/operations/op-stale-approval')) return receipt;
      if (path.startsWith('/sessions/sess-ask/events')) return [];
      if (path === '/sessions/sess-ask') return makeSnapshot({ current_turn: 1 });
      return [];
    });

    const client = createAgentRuntimeClient(sdk);
    const socketRef = { current: null };
    function DeliveryProbe() {
      useAgentDelivery(sdk, client, socketRef, 'sess-ask', true);
      return null;
    }

    act(() => {
      useSessionStore.getState().setActiveSession('sess-ask');
    });

    render(
      <RecoveryProvider value={() => store}>
        <DeliveryProbe />
      </RecoveryProvider>,
    );

    await vi.waitFor(() => {
      expect(store.forget).toHaveBeenCalledWith('op-stale-approval');
    });
    expect(ops.size).toBe(0);
    expect(useSessionStore.getState().pendingInputsBySession['sess-ask'] ?? []).toHaveLength(0);
  });
});

