import { render } from '@/integration/render';
import { MockWebSocket } from './MockWebSocket';
import { DeliverablesProvider } from '@agistack/deliverables-ui/provider';
import { PlanProvider, usePlan } from '@agistack/plan-todo-ui/provider';
import { createPluginUiSdk } from '@/integration/packages';
import { WorkspaceProvider } from '../../plugins/packages/WorkspaceProvider';
import { useWorkspaceStore } from '@agistack/dev-workspace-ui/testing';
import { act, fireEvent, screen } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { WorkspaceTreeSidebar } from '@/integration/views';
import { clientPluginRegistry } from '../../host/PluginUiSdk';
import { AgentProvider } from '@/plugins/packages/AgentProvider';
import { useAgentRuntime } from '@agistack/agent-runtime-ui/provider';
import { useSessionStore } from '@agistack/agent-runtime-ui/testing';
import { activePackageProviders } from '@/plugins/packages';
import { packages } from '../packages';

import type { EventStreamFrameDto } from '@/generated/EventStreamFrameDto';
import type { SessionSnapshotDto } from '@/generated/SessionSnapshotDto';
import type { HostRuntimeBridgeApi, PluginUiSdk } from '../../host/PluginUiSdk';
import type { AgentRuntimeActions } from '@agistack/agent-runtime-ui/testing';

function makeCard(
  call_id: string,
  name: string,
  turn: number,
  step: number,
): SessionSnapshotDto['tool_cards'][number] {
  return { call_id, name, turn, step, status: 'succeeded', is_error: false, view: null };
}

function makeSnapshot(overrides: Partial<SessionSnapshotDto> = {}): SessionSnapshotDto {
  return {
    session_id: 'sess-1',
    event_count: 1,
    plugin_projections: {},
    active_surface_count: 1,
    current_turn: 1,
    total_usage: {
      prompt_tokens: 10,
      completion_tokens: 5,
      cached_tokens: 0,
      cache_write_tokens: 0,
    },
    tool_cards: [],
    team_tasks: [],
    pending_inbox_next_turn: 0,
    pending_inbox_next_step: 0,
    pending_hitl_calls: [],
    last_turn_end_reason: null,
    ...overrides,
  };
}

function jsonRes(body: unknown, status = 200): Response {
  return {
    ok: status >= 200 && status < 300,
    status,
    statusText: status >= 200 && status < 300 ? 'OK' : 'Error',
    json: async () => body,
    text: async () => JSON.stringify(body),
  } as unknown as Response;
}

function makeSdkAndHost() {
  const sseListeners = new Map<string, (frame: EventStreamFrameDto) => void>();
  const sseDisposers: ReturnType<typeof vi.fn>[] = [];

  const base = createPluginUiSdk('demo.plugin', { getPrincipal: () => null, navigate: vi.fn(), notify: vi.fn() });
  const sdk: PluginUiSdk = {
    ...base,
    pluginId: 'agistack.agent-runtime',
    routes: {
      ...base.routes,
      url: (p) => `/api/v1/p/agistack.agent-runtime${p}`,
      fetch: async <T,>(p: string, init?: RequestInit) => {
        const res = await fetch(`/api/v1/p/agistack.agent-runtime${p}`, init);
        if (!res.ok) throw new Error(`HTTP ${res.status}`);
        return (await res.json()) as T;
      },
      fetchWithHeaders: async <T,>(p: string, init?: RequestInit) => {
        const res = await fetch(`/api/v1/p/agistack.agent-runtime${p}`, init);
        if (!res.ok) throw new Error(`HTTP ${res.status}`);
        return { data: (await res.json()) as T, headers: res.headers };
      },
    },
    assets: { url: (p) => `/api/v1/plugins/agistack.agent-runtime/assets/${p}` },
    events: {
      publish: vi.fn().mockResolvedValue({ delivered: 1 }),
      subscribe: vi.fn((topic: string, listener: (frame: EventStreamFrameDto) => void) => {
        sseListeners.set(topic, listener);
        const dispose = vi.fn(() => {
          sseListeners.delete(topic);
        });
        sseDisposers.push(dispose);
        return dispose;
      }),
    },
    settings: { get: vi.fn().mockResolvedValue({}), update: vi.fn().mockResolvedValue({}) },
    ui: { ...base.ui, navigate: vi.fn(), notify: vi.fn() },
    auth: { getPrincipal: () => null },
  };

  const hostRuntime: HostRuntimeBridgeApi = {
    setConnectionStatus: vi.fn(),
    setRuntimeError: vi.fn(),
    setActiveScopeKey: vi.fn(),
    notify: vi.fn(),
    navigate: vi.fn(),
  };

  return { sdk, hostRuntime, sseListeners, sseDisposers };
}

function workspaceSdk(sdk: PluginUiSdk): PluginUiSdk {
  return {
    ...sdk,
    pluginId: 'agistack.dev-workspace',
    routes: {
      ...sdk.routes,
      url: (p) => '/api/v1/p/agistack.dev-workspace' + p,
      fetch: async (p, init) => (await fetch('/api/v1/p/agistack.dev-workspace' + p, init)).json(),
    },
  };
}

function ModeProbe() {
  return <span data-testid="plan-mode">{usePlan().mode}</span>;
}

function AgentRuntimeProvider(props: React.ComponentProps<typeof AgentProvider>) {
  const scoped = (id: string) => ({
    ...createPluginUiSdk(id, { getPrincipal: () => null, navigate: vi.fn(), notify: vi.fn() }),
    events: props.sdk.events,
  });
  return (
    <PlanProvider sdk={scoped('agistack.plan-todo')}>
      <ModeProbe />
      <DeliverablesProvider sdk={scoped('agistack.deliverables')}>
        <AgentProvider {...props} />
      </DeliverablesProvider>
    </PlanProvider>
  );
}

function ActionsProbe({ onActions }: { onActions: (actions: AgentRuntimeActions) => void }) {
  const actions = useAgentRuntime();
  onActions(actions);
  return <div data-testid="child">mounted</div>;
}

describe('useAgentRuntimeController targeted hydration & SSE lifecycle', () => {
  const origWs = globalThis.WebSocket;
  const origFetch = globalThis.fetch;

  beforeEach(() => {
    vi.useFakeTimers();
    MockWebSocket.instances = [];
    globalThis.WebSocket = MockWebSocket as unknown as typeof WebSocket;
    act(() => {
      useSessionStore.getState().reset();
    });
  });

  afterEach(() => {
    vi.useRealTimers();
    globalThis.WebSocket = origWs;
    globalThis.fetch = origFetch;
    vi.restoreAllMocks();
    act(() => {
      useSessionStore.getState().reset();
    });
  });

  it('fires 0 aux GETs on normal tools, targeted GETs on submit_plan/todo_write/present_deliverable/HITL/turn_end, and disposes SSE+WS cleanly on unmount', async () => {
    const requestedUrls: string[] = [];
    const { sdk, hostRuntime, sseListeners, sseDisposers } = makeSdkAndHost();

    const initialSnapshot = makeSnapshot({
      tool_cards: [makeCard('hist-read-1', 'read', 1, 1)],
      last_turn_end_reason: 'completed',
    });

    globalThis.fetch = vi.fn(async (input: RequestInfo | URL) => {
      const url = String(input);
      requestedUrls.push(url);
      if (url === '/api/v1/p/agistack.dev-workspace/workspace') {
        return jsonRes({ current_root: '/repo/a', recent_workspaces: ['/repo/a'] });
      }
      if (url === '/api/v1/p/agistack.agent-runtime/presets') return jsonRes([]);
      if (url === '/api/v1/p/agistack.agent-runtime/permissions') {
        return jsonRes({ preset: 'full_access' });
      }
      if (url === '/api/v1/p/agistack.agent-runtime/sessions') {
        return jsonRes([{ session_id: 'sess-1', title: 'Initial',
          agent_preset: 'builtin:workspace-planner', agent_preset_available: true }]);
      }
      if (url.startsWith('/api/v1/p/agistack.agent-runtime/sessions/sess-1/events')) return jsonRes([]);
      if (url === '/api/v1/p/agistack.agent-runtime/sessions/sess-1') {
        return jsonRes(initialSnapshot);
      }
      if (url === '/api/v1/p/agistack.agent-runtime/sessions/sess-1/approvals') return jsonRes([]);
      if (url === '/api/v1/p/agistack.agent-runtime/sessions/sess-1/attachments') {
        return jsonRes([]);
      }
      if (url === '/api/v1/p/agistack.plan-todo/sessions/sess-1/mode') {
        return jsonRes({ mode: 'execute' });
      }
      if (url === '/api/v1/p/agistack.plan-todo/sessions/sess-1/plan') return jsonRes(null);
      if (url === '/api/v1/p/agistack.plan-todo/sessions/sess-1/todos') return jsonRes([]);
      if (url === '/api/v1/p/agistack.deliverables/sessions/sess-1/deliverables?limit=32') {
        return jsonRes([]);
      }
      return jsonRes({}, 404);
    }) as unknown as typeof fetch;

    const { unmount } = render(
      <WorkspaceProvider sdk={workspaceSdk(sdk)} hostRuntime={hostRuntime}>
      <AgentRuntimeProvider sdk={sdk} hostRuntime={hostRuntime}>
        <div data-testid="child">mounted</div>
      </AgentRuntimeProvider>
      </WorkspaceProvider>,
    );

    await act(async () => {
      await vi.advanceTimersByTimeAsync(250);
    });
    expect(useSessionStore.getState().activeSessionId).toBe('sess-1');
    expect(useSessionStore.getState().sessionSummaries['sess-1'].agent_preset_available).toBe(true);
    expect(hostRuntime.setActiveScopeKey).toHaveBeenCalledWith('sess-1');
    expect(sseListeners.has('plan.updated')).toBe(true);
    expect(sseListeners.has('plan.approved')).toBe(true);
    expect(sseListeners.has('workspace.switched')).toBe(true);

    requestedUrls.length = 0;

    // 1. Completing normal tools (read/bash/grep) triggers 0 aux GETs
    act(() => {
      useSessionStore.getState().ingestWireFrame({
        wire: 'projection',
        session_id: 'sess-1',
        snapshot: makeSnapshot({
          current_turn: 2,
          last_turn_end_reason: null,
          tool_cards: [
            ...initialSnapshot.tool_cards,
            makeCard('live-read-2', 'read', 2, 1),
            makeCard('live-bash-3', 'bash', 2, 2),
          ],
        }),
      });
    });
    await act(async () => {
      await vi.advanceTimersByTimeAsync(200);
    });
    expect(requestedUrls).toEqual([]);

    // 2. Completing submit_plan triggers ONLY /plan and /mode (2 GETs)
    act(() => {
      useSessionStore.getState().ingestWireFrame({
        wire: 'projection',
        session_id: 'sess-1',
        snapshot: makeSnapshot({
          current_turn: 2,
          last_turn_end_reason: null,
          tool_cards: [
            ...initialSnapshot.tool_cards,
            makeCard('live-read-2', 'read', 2, 1),
            makeCard('live-bash-3', 'bash', 2, 2),
            makeCard('live-plan-4', 'submit_plan', 2, 3),
          ],
        }),
      });
    });
    await act(async () => {
      await vi.advanceTimersByTimeAsync(200);
    });
    expect(requestedUrls.sort()).toEqual([
      '/api/v1/p/agistack.plan-todo/sessions/sess-1/mode',
      '/api/v1/p/agistack.plan-todo/sessions/sess-1/plan',
    ]);
    requestedUrls.length = 0;

    // 3. Completing todo_write triggers ONLY /todos (1 GET)
    act(() => {
      useSessionStore.getState().ingestWireFrame({
        wire: 'projection',
        session_id: 'sess-1',
        snapshot: makeSnapshot({
          current_turn: 2,
          last_turn_end_reason: null,
          tool_cards: [
            ...initialSnapshot.tool_cards,
            makeCard('live-plan-4', 'submit_plan', 2, 3),
            makeCard('live-todo-5', 'todo_write', 2, 4),
          ],
        }),
      });
    });
    await act(async () => {
      await vi.advanceTimersByTimeAsync(200);
    });
    expect(requestedUrls).toEqual(['/api/v1/p/agistack.plan-todo/sessions/sess-1/todos']);
    requestedUrls.length = 0;

    // 4. Completing present_deliverable triggers ONLY /deliverables (1 GET)
    act(() => {
      useSessionStore.getState().ingestWireFrame({
        wire: 'projection',
        session_id: 'sess-1',
        snapshot: makeSnapshot({
          current_turn: 2,
          last_turn_end_reason: null,
          tool_cards: [makeCard('live-deliv-6', 'present_deliverable', 2, 5)],
        }),
      });
    });
    await act(async () => {
      await vi.advanceTimersByTimeAsync(200);
    });
    expect(requestedUrls).toEqual([
      '/api/v1/p/agistack.deliverables/sessions/sess-1/deliverables?limit=32',
    ]);
    requestedUrls.length = 0;

    // 5. HITL transition triggers ONLY /approvals
    act(() => {
      useSessionStore.getState().ingestWireFrame({
        wire: 'projection',
        session_id: 'sess-1',
        snapshot: makeSnapshot({
          current_turn: 2,
          pending_hitl_calls: ['hitl-call-7'],
          last_turn_end_reason: null,
        }),
      });
    });
    await act(async () => {
      await vi.advanceTimersByTimeAsync(200);
    });
    expect(requestedUrls).toEqual(['/api/v1/p/agistack.agent-runtime/sessions/sess-1/approvals']);
    requestedUrls.length = 0;

    // 6. Turn end triggers ONLY summaries refresh (GET /sessions), not 6 aux GETs
    act(() => {
      useSessionStore.getState().ingestWireFrame({
        wire: 'projection',
        session_id: 'sess-1',
        snapshot: makeSnapshot({
          current_turn: 2,
          pending_hitl_calls: ['hitl-call-7'],
          last_turn_end_reason: 'completed',
        }),
      });
    });
    await act(async () => {
      await vi.advanceTimersByTimeAsync(200);
    });
    expect(requestedUrls).toEqual(['/api/v1/p/agistack.agent-runtime/sessions']);
    requestedUrls.length = 0;

    // 7. Additive SSE event workspace.switched refreshes workspace info
    act(() => {
      sseListeners.get('workspace.switched')?.({
        seq: 10,
        event_id: 'ev-ws',
        topic: 'workspace.switched',
        source_plugin: 'agistack.dev-workspace',
        tenant_id: 'default',
        trace_id: 'tr-ws',
        payload: { root: '/repo/b' },
        timestamp_ms: 2000,
      });
    });
    await act(async () => {
      await vi.advanceTimersByTimeAsync(50);
    });
    expect(requestedUrls).toEqual(['/api/v1/p/agistack.dev-workspace/workspace']);

    // 8. Unmounting provider disposes all 3 SSE subscriptions and closes WebSocket cleanly
    unmount();
    expect(sseDisposers).toHaveLength(3);
    for (const d of sseDisposers) {
      expect(d).toHaveBeenCalledTimes(1);
    }
    expect(MockWebSocket.instances[0]?.closed).toBe(true);
  });

  it('replays from the last contiguous sequence when event 41 is missing on WebSocket reconnect and refreshes /plan + /mode on SSE plan.updated and plan.approved', async () => {
    const requestedUrls: string[] = [];
    const { sdk, hostRuntime, sseListeners } = makeSdkAndHost();
    let currentMode = 'execute';

    globalThis.fetch = vi.fn(async (input: RequestInfo | URL) => {
      const url = String(input);
      requestedUrls.push(url);
      if (url === '/api/v1/p/agistack.dev-workspace/workspace') {
        return jsonRes({ current_root: '/repo/a', recent_workspaces: ['/repo/a'] });
      }
      if (url === '/api/v1/p/agistack.agent-runtime/presets') return jsonRes([]);
      if (url === '/api/v1/p/agistack.agent-runtime/permissions') {
        return jsonRes({ preset: 'full_access' });
      }
      if (url === '/api/v1/p/agistack.agent-runtime/sessions') {
        return jsonRes([{ session_id: 'sess-1', title: 'Reconnect Test' }]);
      }
      if (url.startsWith('/api/v1/p/agistack.agent-runtime/sessions/sess-1/events')) {
        return jsonRes([
          { seq: 40, timestamp_ms: 1000, payload: { type: 'user_message', content: 'hi' } },
          { seq: 42, timestamp_ms: 1005, payload: { type: 'assistant_message', content: 'ok' } },
        ]);
      }
      if (url === '/api/v1/p/agistack.agent-runtime/sessions/sess-1') {
        return jsonRes(makeSnapshot({ session_id: 'sess-1', event_count: 2 }));
      }
      if (url.endsWith('/mode')) return jsonRes({ mode: currentMode });
      if (url.endsWith('/plan')) {
        return jsonRes({ title: 'Plan v1', status: 'draft', markdown: '# Plan' });
      }
      if (
        url.endsWith('/approvals') ||
        url.endsWith('/attachments') ||
        url.endsWith('/todos') ||
        url.endsWith('/deliverables?limit=32')
      ) {
        return jsonRes([]);
      }
      return jsonRes({}, 404);
    }) as unknown as typeof fetch;

    const { unmount } = render(
      <AgentRuntimeProvider sdk={sdk} hostRuntime={hostRuntime}>
        <div />
      </AgentRuntimeProvider>,
    );

    await act(async () => {
      await vi.advanceTimersByTimeAsync(250);
    });

    expect(MockWebSocket.instances).toHaveLength(1);
    act(() => {
      MockWebSocket.instances[0].triggerOpen();
    });

    // Disconnect -> backoff -> reconnect -> sends Subscribe { session_id, after_seq: 40 }
    act(() => {
      MockWebSocket.instances[0].triggerClose();
    });
    await act(async () => {
      await vi.advanceTimersByTimeAsync(600);
    });
    expect(MockWebSocket.instances).toHaveLength(2);
    act(() => {
      MockWebSocket.instances[1].triggerOpen();
    });
    await act(async () => {
      await vi.advanceTimersByTimeAsync(50);
    });

    const reconnectFrames = MockWebSocket.instances[1].sent.map((raw) => JSON.parse(raw));
    expect(reconnectFrames).toContainEqual({
      type: 'subscribe',
      session_id: 'sess-1',
      after_seq: 40,
    });

    // Additive SSE plan.updated sets mode & fetches ONLY /plan + /mode
    requestedUrls.length = 0;
    currentMode = 'plan';
    act(() => {
      sseListeners.get('plan.updated')?.({
        seq: 11,
        event_id: 'ev-plan-upd',
        topic: 'plan.updated',
        source_plugin: 'agistack.plan-todo',
        tenant_id: 'default',
        trace_id: 'tr-plan-1',
        payload: { session_id: 'sess-1', mode: 'plan' },
        timestamp_ms: 2100,
      });
    });
    await act(async () => {
      await vi.advanceTimersByTimeAsync(50);
    });
    expect(screen.getByTestId('plan-mode').textContent).toBe('plan');
    expect(requestedUrls.sort()).toEqual([
      '/api/v1/p/agistack.plan-todo/sessions/sess-1/mode',
      '/api/v1/p/agistack.plan-todo/sessions/sess-1/plan',
    ]);

    // Additive SSE plan.approved triggers targeted /plan + /mode refresh
    requestedUrls.length = 0;
    currentMode = 'execute';
    act(() => {
      sseListeners.get('plan.approved')?.({
        seq: 12,
        event_id: 'ev-plan-app',
        topic: 'plan.approved',
        source_plugin: 'agistack.plan-todo',
        tenant_id: 'default',
        trace_id: 'tr-plan-2',
        payload: { session_id: 'sess-1' },
        timestamp_ms: 2200,
      });
    });
    await act(async () => {
      await vi.advanceTimersByTimeAsync(50);
    });
    expect(screen.getByTestId('plan-mode').textContent).toBe('execute');
    expect(requestedUrls.sort()).toEqual([
      '/api/v1/p/agistack.plan-todo/sessions/sess-1/mode',
      '/api/v1/p/agistack.plan-todo/sessions/sess-1/plan',
    ]);

    unmount();
  });

  it('prevents spurious aux GET bursts on cached A -> B -> A switch, guards out-of-order A -> B switch, and seeds empty tracking on handleNewSession', async () => {
    const requestedUrls: string[] = [];
    const { sdk, hostRuntime } = makeSdkAndHost();

    const snapA = makeSnapshot({
      session_id: 'sess-A',
      current_turn: 2,
      last_turn_end_reason: 'completed',
      pending_hitl_calls: ['hitl-a-1'],
      tool_cards: [
        makeCard('a-plan-1', 'submit_plan', 1, 1),
        makeCard('a-todo-1', 'todo_write', 1, 2),
        makeCard('a-deliv-1', 'present_deliverable', 2, 1),
      ],
    });
    const snapB = makeSnapshot({
      session_id: 'sess-B',
      current_turn: 1,
      last_turn_end_reason: 'completed',
      tool_cards: [
        makeCard('b-plan-1', 'submit_plan', 1, 1),
        makeCard('b-todo-1', 'todo_write', 1, 2),
      ],
    });

    let deferSnapA = false;
    let resolveDeferredSnapA: ((res: Response) => void) | null = null;

    globalThis.fetch = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      requestedUrls.push(url);
      if (url === '/api/v1/p/agistack.dev-workspace/workspace') {
        return jsonRes({ current_root: '/repo/a', recent_workspaces: ['/repo/a'] });
      }
      if (url === '/api/v1/p/agistack.agent-runtime/presets') return jsonRes([]);
      if (url === '/api/v1/p/agistack.agent-runtime/permissions') {
        return jsonRes({ preset: 'full_access' });
      }
      if (url === '/api/v1/p/agistack.agent-runtime/sessions' && init?.method === 'POST') {
        return jsonRes({ session_id: 'sess-fresh' });
      }
      if (url === '/api/v1/p/agistack.agent-runtime/sessions') {
        return jsonRes([
          { session_id: 'sess-A', title: 'Session A' },
          { session_id: 'sess-B', title: 'Session B' },
        ]);
      }
      if (url === '/api/v1/p/agistack.agent-runtime/sessions/sess-A') {
        if (deferSnapA) {
          return new Promise<Response>((resolve) => {
            resolveDeferredSnapA = resolve;
          });
        }
        return jsonRes(snapA);
      }
      if (url === '/api/v1/p/agistack.agent-runtime/sessions/sess-B') return jsonRes(snapB);
      if (url === '/api/v1/p/agistack.agent-runtime/sessions/sess-fresh') {
        return jsonRes({ error: 'not found' }, 404);
      }
      if (url.endsWith('/mode')) return jsonRes({ mode: 'execute' });
      if (url.endsWith('/plan')) return jsonRes(null);
      if (
        url.includes('/events') ||
        url.endsWith('/approvals') ||
        url.endsWith('/attachments') ||
        url.endsWith('/todos') ||
        url.endsWith('/deliverables?limit=32')
      ) {
        return jsonRes([]);
      }
      return jsonRes({}, 404);
    }) as unknown as typeof fetch;

    let capturedActions!: AgentRuntimeActions;
    const { unmount } = render(
      <AgentRuntimeProvider sdk={sdk} hostRuntime={hostRuntime}>
        <ActionsProbe
          onActions={(a) => {
            capturedActions = a;
          }}
        />
      </AgentRuntimeProvider>,
    );

    await act(async () => {
      await vi.advanceTimersByTimeAsync(250);
    });
    expect(useSessionStore.getState().activeSessionId).toBe('sess-A');

    // Switch A -> B so both A and B are hydrated/cached
    await act(async () => {
      await capturedActions.selectAndHydrate('sess-B');
      await vi.advanceTimersByTimeAsync(250);
    });
    expect(useSessionStore.getState().activeSessionId).toBe('sess-B');

    // 1. Cached switch B -> A with delayed getSnapshot('sess-A'): 0 spurious transition GETs while pending
    requestedUrls.length = 0;
    deferSnapA = true;
    let switchBackPromise!: Promise<void>;
    act(() => {
      switchBackPromise = capturedActions.selectAndHydrate('sess-A');
    });
    await act(async () => {
      await vi.advanceTimersByTimeAsync(250);
    });
    expect(requestedUrls.sort()).toEqual([
      '/api/v1/p/agistack.agent-runtime/sessions/sess-A',
      '/api/v1/p/agistack.agent-runtime/sessions/sess-A/events?limit=200',
    ]);

    // Resolve delayed getSnapshot('sess-A') -> runs hydrateAuxState('sess-A') once (0 duplicate transition GETs)
    requestedUrls.length = 0;
    await act(async () => {
      resolveDeferredSnapA?.(jsonRes(snapA));
      await switchBackPromise;
      await vi.advanceTimersByTimeAsync(250);
    });
    expect(requestedUrls.sort()).toEqual([
      '/api/v1/p/agistack.agent-runtime/sessions/sess-A/approvals',
      '/api/v1/p/agistack.agent-runtime/sessions/sess-A/attachments',
      '/api/v1/p/agistack.deliverables/sessions/sess-A/deliverables?limit=32',
      '/api/v1/p/agistack.plan-todo/sessions/sess-A/mode',
      '/api/v1/p/agistack.plan-todo/sessions/sess-A/plan',
      '/api/v1/p/agistack.plan-todo/sessions/sess-A/todos',
    ]);

    // 2. Rapid out-of-order switch: slow selectAndHydrate('sess-A') followed immediately by selectAndHydrate('sess-B')
    deferSnapA = true;
    resolveDeferredSnapA = null;
    let slowSelectA!: Promise<void>;
    act(() => {
      slowSelectA = capturedActions.selectAndHydrate('sess-A');
    });
    await act(async () => {
      await capturedActions.selectAndHydrate('sess-B');
      await vi.advanceTimersByTimeAsync(250);
    });
    expect(useSessionStore.getState().activeSessionId).toBe('sess-B');

    // Stale sess-A resolves AFTER sess-B -> MUST NOT hydrate sess-A or clobber sess-B tracking
    requestedUrls.length = 0;
    await act(async () => {
      resolveDeferredSnapA?.(jsonRes(snapA));
      await slowSelectA;
      await vi.advanceTimersByTimeAsync(250);
    });
    expect(useSessionStore.getState().activeSessionId).toBe('sess-B');
    expect(requestedUrls).toEqual([]);

    // Subsequent normal read tool on sess-B fires 0 aux GETs (B's historical tools were NOT wiped)
    act(() => {
      useSessionStore.getState().ingestWireFrame({
        wire: 'projection',
        session_id: 'sess-B',
        snapshot: makeSnapshot({
          session_id: 'sess-B',
          current_turn: 2,
          last_turn_end_reason: null,
          tool_cards: [...snapB.tool_cards, makeCard('b-read-2', 'read', 2, 1)],
        }),
      });
    });
    await act(async () => {
      await vi.advanceTimersByTimeAsync(250);
    });
    expect(requestedUrls).toEqual([]);

    // 3. handleNewSession seeds empty tracking so fresh session's first live submit_plan triggers /plan + /mode
    deferSnapA = false;
    await act(async () => {
      await capturedActions.handleNewSession();
      await vi.advanceTimersByTimeAsync(250);
    });
    expect(useSessionStore.getState().activeSessionId).toBe('sess-fresh');

    requestedUrls.length = 0;
    act(() => {
      useSessionStore.getState().ingestWireFrame({
        wire: 'projection',
        session_id: 'sess-fresh',
        snapshot: makeSnapshot({
          session_id: 'sess-fresh',
          current_turn: 1,
          last_turn_end_reason: null,
          tool_cards: [makeCard('fresh-plan-1', 'submit_plan', 1, 1)],
        }),
      });
    });
    await act(async () => {
      await vi.advanceTimersByTimeAsync(200);
    });
    expect(requestedUrls.sort()).toEqual([
      '/api/v1/p/agistack.plan-todo/sessions/sess-fresh/mode',
      '/api/v1/p/agistack.plan-todo/sessions/sess-fresh/plan',
    ]);

    unmount();
  });

  it.each([1, 2])('defers every desktop entry and reconciles a lost create response (%i folders)', async count => {
    const { sdk, hostRuntime } = makeSdkAndHost();
    const folders = [
      { path: '/repo/a', name: 'a', is_primary: true },
      { path: '/repo/b', name: 'b', is_primary: false },
    ].slice(0,count);
    const info = {
      current_root: '/repo/a', workspace_id:'alpha', revision:5,
      recent_workspaces: ['/repo/a', '/repo/c'], folders,
      workspaces: [
        {workspace_id:'alpha',primary_root:'/repo/a',name:'a',folders},
        {workspace_id:'other',primary_root:'/repo/c',name:'c',folders:[{path:'/repo/c',name:'c',is_primary:true}]},
      ],
    };
    const posted: import('@/generated/CreateSessionRequest').CreateSessionRequest[] = [];
    let actions!: AgentRuntimeActions;
    globalThis.fetch = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      if (url.endsWith('/workspace')) return jsonRes(info);
      if (url.endsWith('/sessions') && init?.method === 'POST') {
        posted.push(JSON.parse(String(init.body)));
        throw new Error('lost response');
      }
      if (url.endsWith('/sessions')) return jsonRes(posted.map(row=>({...row,workspace_root:'/repo/a'})));
      if (url.endsWith('/permissions')) return jsonRes({ preset: 'workspace_write' });
      if (url.endsWith('/mode')) return jsonRes({ mode: 'execute' });
      if (url.endsWith('/plan')) return jsonRes(null);
      return jsonRes([]);
    });
    const { getByRole, unmount } = render(
      <WorkspaceProvider sdk={workspaceSdk(sdk)} hostRuntime={hostRuntime}>
      <AgentRuntimeProvider sdk={sdk} hostRuntime={hostRuntime}>
        <ActionsProbe onActions={value=>{actions=value;}}/>
        <WorkspaceTreeSidebar sdk={sdk} host={{
          principal: null, sidebarOpen: true, rightbarOpen: false,
          onToggleSidebar: vi.fn(), onToggleRightbar: vi.fn(),
          onOpenFile: vi.fn(), onOpenChanges: vi.fn(), onOpenSettings: vi.fn(),
          onOpenCommandPalette: vi.fn(), onNavigateView: vi.fn(),
          onNotify: vi.fn(), onAssemblyChanged: vi.fn(),
        }} />
      </AgentRuntimeProvider>
      </WorkspaceProvider>,
    );
    await act(async () => { await vi.advanceTimersByTimeAsync(10); });
    const click = async (name: string) => act(async () => {
      fireEvent.click(getByRole('button', { name }));
      await vi.advanceTimersByTimeAsync(10);
    });
    expect(actions.localSession?.selection?.folders).toHaveLength(count);
    await click('New session');
    await click('New session in c');
    expect(actions.localSession?.selection?.workspace_id).toBe('other');
    expect(useWorkspaceStore.getState().workspaceInfo?.current_root).toBe('/repo/a');
    await click('New session in a');
    expect(posted).toEqual([]);
    const id = actions.localSession!.id;
    act(()=>actions.editDraft?.({preset:'chosen'}));
    await act(async () => {
      await Promise.all([actions.handleSendMessage('hello'),actions.handleSendMessage('hello')]);
    });
    expect(posted).toHaveLength(1);
    expect(posted[0]).toMatchObject({session_id:id,preset_id:'chosen',workspace_binding:{
      workspace_id:'alpha',revision:5,folders:folders.map(f=>({source_root:f.path,path:f.path})),
    }});
    expect(useSessionStore.getState().activeSessionId).toBe(id);
    expect(useSessionStore.getState().sessionSummaries[id].workspace_binding?.folders).toHaveLength(count);
    expect(screen.getByTestId('plan-mode').textContent).toBe('execute');
    unmount();
  });

  it('mounts the authorized observability view and AgentRuntimeProvider without a static registration', async () => {
    const { agistackUi, ObservabilityPanel } = await import('@agistack/observability-ui');
    expect(agistackUi.views.observability).toBe(ObservabilityPanel);
    expect(agistackUi.views).not.toHaveProperty('telemetry');
    expect(clientPluginRegistry.getView('agistack.observability:observability')).toBeUndefined();
    expect(clientPluginRegistry.getView('agistack.observability:telemetry')).toBeUndefined();
    const providers = activePackageProviders(['agistack.agent-runtime'], packages);
    expect(providers.map((p) => p.pluginId)).toEqual(['agistack.agent-runtime']);
    expect(providers[0].provider).toBe(AgentProvider);
  });
});
