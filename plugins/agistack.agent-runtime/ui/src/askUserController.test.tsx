import '@testing-library/jest-dom/vitest';
import { act, cleanup, render } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type {
  HostRuntimeBridgeApi,
  LocalOperation,
  PluginUiSdk,
  RecoveryStore,
} from '@agistack/plugin-ui-sdk';
import type { PendingApprovalDto } from '@agistack/plugin-contracts/generated/PendingApprovalDto';
import type { SessionSnapshotDto } from '@agistack/plugin-contracts/generated/SessionSnapshotDto';
import { AgentPortsProvider, type AgentPorts, type SessionSocket } from './ports';
import { RecoveryProvider } from './recovery';
import { useSessionStore } from './sessionStore';
import {
  useAgentRuntimeController,
  type AgentRuntimeActions,
} from './useAgentRuntimeController';
import { askUserCopy } from './askUserFeedback';

const sampleSnapshot: SessionSnapshotDto = {
  session_id: 'sess-p1',
  event_count: 1,
  plugin_projections: {},
  active_surface_count: 1,
  current_turn: 1,
  total_usage: { prompt_tokens: 0, completion_tokens: 0, cached_tokens: 0, cache_write_tokens: 0 },
  tool_cards: [],
  team_tasks: [],
  pending_inbox_next_turn: 0,
  pending_inbox_next_step: 0,
  pending_hitl_calls: ['ask-p1'],
  last_turn_end_reason: 'awaiting_human',
};

const sampleAsk: PendingApprovalDto = {
  call_id: 'ask-p1',
  session_id: 'sess-p1',
  tool_name: 'ask_user',
  kind: 'ask_user',
  reason: 'Choose read-only option',
  raw_arguments: '{}',
  options: ['Continue'],
  created_at_ms: 1700000001000,
};

function makeHarness(routesFetch: PluginUiSdk['routes']['fetch']) {
  const sdk: PluginUiSdk = {
    pluginId: 'agistack.agent-runtime',
    routes: {
      url: (p) => `/api/v1/p/agistack.agent-runtime${p}`,
      fetch: routesFetch,
      stream: async function* <T>() {
        yield* [] as T[];
      },
    },
    scope: {
      getSnapshot: () => ({
        sessionId: 'sess-p1',
        folderCount: 0,
        locale: 'en',
        projections: {},
      }),
      subscribe: () => () => {},
    },
    commands: {
      available: () => false,
      execute: async () => undefined as never,
    },
    assets: { url: (p) => p },
    events: {
      publish: vi.fn().mockResolvedValue({ delivered: 1 }),
      subscribe: vi.fn(() => () => {}),
    },
    settings: { get: vi.fn().mockResolvedValue({}), update: vi.fn().mockResolvedValue({}) },
    ui: {
      notify: vi.fn(),
      navigate: vi.fn(),
      translate: (k) => k,
      Markdown: () => null,
    },
    auth: { getPrincipal: () => null },
  };
  const hostRuntime: HostRuntimeBridgeApi = {
    setConnectionStatus: vi.fn(),
    setRuntimeError: vi.fn(),
    setActiveScopeKey: vi.fn(),
    notify: vi.fn(),
    navigate: vi.fn(),
  };
  const ports: AgentPorts = {
    createSocket: (): SessionSocket => ({
      connect: vi.fn(),
      close: vi.fn(),
      send: vi.fn(() => true),
    }),
    restoreStage: (_stage, work) => work,
    defaultWorkspaceRoot: null,
    listSkills: async () => [],
    refreshByTool: new Map(),
    onResume: () => () => {},
    mode: 'execute',
    pendingApproval: false,
    todoCount: 0,
    ModeToggle: () => null,
    PlanReviewCard: () => null,
    TodoDock: () => null,
    ModelSelector: () => null,
  };
  return { sdk, hostRuntime, ports };
}

describe('useAgentRuntimeController ask_user offline and recovery truthfulness (P1-1)', () => {
  beforeEach(() => {
    useSessionStore.getState().reset();
  });
  afterEach(() => {
    cleanup();
    useSessionStore.getState().reset();
  });

  it('reports unconfirmed when refresh fails offline and submits cleanly once approval list recovers', async () => {
    let online = false;
    const resolveCalls: string[] = [];
    const routesFetch = vi.fn(async <T,>(path: string, init?: RequestInit): Promise<T> => {
      if (path === '/presets') return [] as T;
      if (path === '/permissions') return { preset: 'read_only' } as T;
      if (path === '/sessions') {
        return [{ session_id: 'sess-p1', title: 'Test', created_at_ms: 1, updated_at_ms: 1 }] as T;
      }
      if (path.endsWith('/events?limit=200')) return [] as T;
      if (path === '/sessions/sess-p1') return sampleSnapshot as T;
      if (path === '/sessions/sess-p1/attachments') return [] as T;
      if (path === '/sessions/sess-p1/approvals') {
        if (!online) throw new Error('offline');
        return (resolveCalls.length > 0 ? [] : [sampleAsk]) as T;
      }
      if (path === '/sessions/sess-p1/approvals/ask-p1' && init?.method === 'POST') {
        if (!online) throw new Error('offline');
        resolveCalls.push(String(init.body));
        return {
          session_id: 'sess-p1',
          turn: 1,
          steps_executed: 0,
          reason: 'completed',
          final_text: null,
        } as T;
      }
      return [] as T;
    }) as PluginUiSdk['routes']['fetch'];

    const { sdk, hostRuntime, ports } = makeHarness(routesFetch);
    let actions!: AgentRuntimeActions;
    function Probe() {
      actions = useAgentRuntimeController(sdk, hostRuntime);
      return null;
    }

    const ops = new Map<string, LocalOperation>();
    const store: RecoveryStore = {
      load: async () => ({ draft: '', operations: Array.from(ops.values()) }),
      saveDraft: async () => {},
      remember: async (op) => {
        ops.set(op.id, op);
        return true;
      },
      onForget: () => () => {},
      forget: async (id) => ops.delete(id),
    };

    render(
      <RecoveryProvider value={() => store}>
        <AgentPortsProvider value={ports}>
          <Probe />
        </AgentPortsProvider>
      </RecoveryProvider>,
    );

    await act(async () => {
      await Promise.resolve();
      useSessionStore.getState().setActiveSession('sess-p1');
      useSessionStore.getState().hydrateSession('sess-p1', [], sampleSnapshot);
      useSessionStore.getState().setApprovals('sess-p1', [sampleAsk]);
    });

    // Attempt 1 while offline: fails with unconfirmed and clears approvals via markApprovalResolving.
    const first = await act(async () => actions.handleResolveApproval('ask-p1', 'answer', 'Draft'));
    expect(first).toEqual({ status: 'unconfirmed', message: askUserCopy('en').unconfirmed });
    expect(useSessionStore.getState().approvalsBySession['sess-p1']).toEqual([]);

    // Attempt 2 while still offline: must still return unconfirmed (never falsely claim stale/refreshed).
    const second = await act(async () => actions.handleResolveApproval('ask-p1', 'answer', 'Draft'));
    expect(second).toEqual({ status: 'unconfirmed', message: askUserCopy('en').unconfirmed });

    // Attempt 3 once back online: refreshes live ask_user and submits explicitly on the same click.
    online = true;
    const third = await act(async () => actions.handleResolveApproval('ask-p1', 'answer', 'Draft'));
    expect(third).toEqual({ status: 'submitted', message: askUserCopy('en').received });
    expect(resolveCalls).toHaveLength(1);
  });
});
