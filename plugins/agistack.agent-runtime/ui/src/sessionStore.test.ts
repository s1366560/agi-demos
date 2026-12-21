import '@testing-library/jest-dom/vitest';
import { afterEach, describe, expect, it } from 'vitest';

import { beginPermissionRead, mergeHydratedEvents, sessionPreset, useSessionStore } from './sessionStore';

import type { ServerWireFrame } from '@agistack/plugin-contracts/generated/ServerWireFrame';
import type { SessionSnapshotDto } from '@agistack/plugin-contracts/generated/SessionSnapshotDto';

describe('sessionStore', () => {
  afterEach(() => {
    useSessionStore.getState().reset();
  });

  it('keeps the live cancel target when the events page is newer than its HTTP snapshot', () => {
    const sid = 'stream-b';
    const store = useSessionStore.getState();
    const initial: SessionSnapshotDto = {
      session_id: sid, current_turn: 0, event_count: 0, last_turn_end_reason: null,
      plugin_projections: {}, active_surface_count: 0, tool_cards: [], team_tasks: [],
      pending_inbox_next_turn: 0, pending_inbox_next_step: 0, pending_hitl_calls: [],
      total_usage: { prompt_tokens: 0, completion_tokens: 0, cached_tokens: 0, cache_write_tokens: 0 },
    };
    const event = {
      seq: 0, timestamp_ms: 10, event_type: 'turn_start', text: null,
      payload: { type: 'turn_start' as const, data: { turn: 1 } },
    };
    const live = { ...initial, current_turn: 1, event_count: 1 };
    const snapshot = () => useSessionStore.getState().snapshotsBySession[sid];
    store.ingestWireFrame({ wire: 'session_event', session_id: sid, event });
    store.ingestWireFrame({ wire: 'projection', session_id: sid, snapshot: live });
    store.ingestWireFrame({ wire: 'stream_frame', session_id: sid,
      frame: { frame: 'text_delta', turn: 1, step: 1, text: 'partial' } });
    store.flushStreamBuffer();
    store.hydrateSession(sid, [event], initial);
    expect(snapshot()).toEqual(live);
    expect(useSessionStore.getState().eventsBySession[sid]).toEqual([event]);
    expect(useSessionStore.getState().streamingBySession[sid]?.turn).toBe(snapshot().current_turn);

    // A late projection cannot undo a catch-up read. At the same event count,
    // non-journal changes such as refreshed plugin projections remain valid.
    const ended = { ...live, event_count: 2, last_turn_end_reason: 'aborted' as const };
    store.hydrateSession(sid, [event], ended);
    store.ingestWireFrame({ wire: 'projection', session_id: sid, snapshot: live });
    expect(snapshot()).toEqual(ended);
    store.ingestWireFrame({ wire: 'projection', session_id: sid, snapshot: { ...ended, active_surface_count: 1 } });
    expect(snapshot().active_surface_count).toBe(1);
  });

  it('ignores stale permission replies after opening settings or switching accounts', () => {
    const bootstrap = beginPermissionRead();
    const settings = beginPermissionRead();
    settings('workspace_write');
    bootstrap('full_access');
    expect(useSessionStore.getState().permissionPreset).toBe('workspace_write');
    const old = beginPermissionRead();
    useSessionStore.getState().reset();
    old('full_access');
    expect(useSessionStore.getState().permissionPreset).toBeNull();
  });

  it('isolates explicit preset choices from recorded presets, new sessions and removals', () => {
    const store = useSessionStore.getState();
    const selected = () => sessionPreset(useSessionStore.getState());
    expect(store.permissionPreset).toBeNull();
    store.updateSessionMetaLocal('a', {});
    store.setSessionSummaries([{ ...useSessionStore.getState().sessionSummaries.a, agent_preset: 'recorded' }]);
    store.setPresets([{ id: 'first', name: 'First', display_name: 'First', model: 'inherit',
      can_spawn: false, allowed_tools: [], max_iterations: 1 }]);
    store.setActiveSession('a');
    expect(selected()).toBe('recorded');
    store.setSelectedPresetId('first');
    store.setActiveSession('b');
    expect(selected()).toBeNull();
    store.setActiveSession('a');
    expect(selected()).toBe('first');
    store.setSelectedPresetId(null);
    expect(selected()).toBeNull();
    store.setSelectedPresetId('first');
    store.removeSessionLocal('a');
    store.setActiveSession('a');
    expect(selected()).toBeNull();
  });

  it('ingests the 3 canonical wire frames and batches stream frames cleanly', () => {
    const store = useSessionStore.getState();

    const frames: ServerWireFrame[] = [
      {
        wire: 'stream_frame',
        session_id: 's1',
        frame: { frame: 'start', turn: 1, step: 1 },
      },
      {
        wire: 'stream_frame',
        session_id: 's1',
        frame: { frame: 'thinking_delta', turn: 1, step: 1, text: 'plan ' },
      },
      {
        wire: 'stream_frame',
        session_id: 's1',
        frame: { frame: 'text_delta', turn: 1, step: 1, text: 'Hello ' },
      },
      {
        wire: 'stream_frame',
        session_id: 's1',
        frame: { frame: 'text_delta', turn: 1, step: 1, text: 'AGI Stack' },
      },
    ];

    for (const f of frames) {
      store.ingestWireFrame(f);
    }
    store.flushStreamBuffer();

    const streaming = useSessionStore.getState().streamingBySession['s1'];
    expect(streaming).toBeDefined();
    expect(streaming?.thinking).toBe('plan ');
    expect(streaming?.text).toBe('Hello AGI Stack');
    expect(streaming?.active).toBe(true);

    // Durable assistant_message clears transient stream state and appends to event log.
    store.ingestWireFrame({
      wire: 'session_event',
      session_id: 's1',
      event: {
        seq: 1,
        timestamp_ms: 1700000000000,
        event_type: 'assistant_message',
        text: 'Hello AGI Stack',
        payload: {
          type: 'assistant_message',
          data: {
            turn: 1,
            step: 1,
            content: [{ kind: 'text', text: 'Hello AGI Stack' }],
            tool_calls: [],
            stream: [],
            interrupted: false,
          },
        },
      },
    });

    expect(useSessionStore.getState().streamingBySession['s1']).toBeUndefined();
    expect(useSessionStore.getState().eventsBySession['s1']).toHaveLength(1);

    // Projection snapshot updates usage and HITL metadata.
    store.ingestWireFrame({
      wire: 'projection',
      session_id: 's1',
      snapshot: {
        session_id: 's1',
        event_count: 1,
        plugin_projections: {},
        active_surface_count: 1,
        current_turn: 1,
        total_usage: {
          prompt_tokens: 100,
          completion_tokens: 20,
          cached_tokens: 50,
          cache_write_tokens: 10,
        },
        tool_cards: [],
        team_tasks: [],
        pending_inbox_next_turn: 0,
        pending_inbox_next_step: 0,
        pending_hitl_calls: [],
        last_turn_end_reason: 'completed',
      },
    });

    const snap = useSessionStore.getState().snapshotsBySession['s1'];
    expect(snap?.total_usage.cache_write_tokens).toBe(10);
    expect(snap?.last_turn_end_reason).toBe('completed');
  });

  it('batches 10,000 high-frequency stream frames under 250ms with zero dropped deltas', () => {
    const store = useSessionStore.getState();
    const totalFrames = 10_000;
    const t0 = performance.now();

    store.ingestWireFrame({
      wire: 'stream_frame',
      session_id: 's-stress',
      frame: { frame: 'start', turn: 1, step: 1 },
    });
    for (let i = 0; i < totalFrames; i += 1) {
      store.ingestWireFrame({
        wire: 'stream_frame',
        session_id: 's-stress',
        frame: { frame: 'text_delta', turn: 1, step: 1, text: 'x' },
      });
    }
    store.flushStreamBuffer();
    const elapsedMs = performance.now() - t0;

    const state = useSessionStore.getState().streamingBySession['s-stress'];
    expect(state?.text.length).toBe(totalFrames);
    expect(elapsedMs).toBeLessThan(250);
  });

  it('clears streaming state on turn_end and step_end and preserves tool names across tool_call_delta', () => {
    const store = useSessionStore.getState();

    store.ingestWireFrame({
      wire: 'stream_frame',
      session_id: 's2',
      frame: { frame: 'start', turn: 1, step: 1 },
    });
    store.ingestWireFrame({
      wire: 'stream_frame',
      session_id: 's2',
      frame: { frame: 'tool_call_delta', turn: 1, step: 1, call_id: 'c-read', name: 'read', delta: '' },
    });
    store.ingestWireFrame({
      wire: 'stream_frame',
      session_id: 's2',
      frame: {
        frame: 'tool_call_delta',
        turn: 1,
        step: 1,
        call_id: 'c-read',
        delta: '{"path":"Cargo.toml"}',
      },
    });
    store.ingestWireFrame({
      wire: 'stream_frame',
      session_id: 's2',
      frame: { frame: 'end', turn: 1, step: 1, interrupted: false },
    });
    store.flushStreamBuffer();

    const mid = useSessionStore.getState().streamingBySession['s2'];
    expect(mid?.active).toBe(false);
    expect(mid?.toolCalls?.['c-read']).toEqual({
      callId: 'c-read',
      name: 'read',
      rawArguments: '{"path":"Cargo.toml"}',
    });

    // Rust emits `turn_end` (not `turn_ended`) — must wipe transient streaming cleanly.
    store.ingestWireFrame({
      wire: 'session_event',
      session_id: 's2',
      event: {
        seq: 5,
        timestamp_ms: 1700000005000,
        event_type: 'turn_end',
        text: null,
        payload: { type: 'turn_end', data: { turn: 1, reason: 'completed' } },
      },
    });
    expect(useSessionStore.getState().streamingBySession['s2']).toBeUndefined();
  });

  it('queues optimistic pendingInputs and deduplicates on matching human user_message only', () => {
    const store = useSessionStore.getState();
    store.addPendingInput('s3', {
      id: 'p-1',
      text: 'Fix session timeline',
      placement: 'turn',
      attachmentIds: [],
      createdAtMs: 1000,
    });
    expect(useSessionStore.getState().pendingInputsBySession['s3']).toHaveLength(1);

    // Non-human injected user_message must NOT consume the pending human input
    store.ingestWireFrame({
      wire: 'session_event',
      session_id: 's3',
      event: {
        seq: 1,
        timestamp_ms: 1010,
        event_type: 'user_message',
        text: 'system context',
        payload: {
          type: 'user_message',
          data: {
            message_id: 'm-sys',
            source: { kind: 'injected', producer: 'memory' },
            content: [{ kind: 'text', text: 'system context' }],
          },
        },
      },
    });
    expect(useSessionStore.getState().pendingInputsBySession['s3']).toHaveLength(1);

    // Matching human user_message atomically removes optimistic pending input
    store.ingestWireFrame({
      wire: 'session_event',
      session_id: 's3',
      event: {
        seq: 2,
        timestamp_ms: 1020,
        event_type: 'user_message',
        text: 'Fix session timeline',
        payload: {
          type: 'user_message',
          data: {
            message_id: 'm-user',
            source: { kind: 'user' },
            content: [{ kind: 'text', text: 'Fix session timeline' }],
          },
        },
      },
    });
    expect(useSessionStore.getState().pendingInputsBySession['s3']).toBeUndefined();
  });

  it('isolates stream deltas across steps/turns and prevents stale step_end from wiping newer active stream', () => {
    const store = useSessionStore.getState();

    store.ingestWireFrame({
      wire: 'stream_frame',
      session_id: 's-multi',
      frame: { frame: 'start', turn: 1, step: 1 },
    });
    store.ingestWireFrame({
      wire: 'stream_frame',
      session_id: 's-multi',
      frame: { frame: 'thinking_delta', turn: 1, step: 1, text: 'Step 1 thought' },
    });
    store.ingestWireFrame({
      wire: 'stream_frame',
      session_id: 's-multi',
      frame: { frame: 'text_delta', turn: 1, step: 1, text: 'Step 1 text' },
    });
    store.flushStreamBuffer();

    const step1 = useSessionStore.getState().streamingBySession['s-multi'];
    expect(step1?.thinkingStartedAtMs).toBeTypeOf('number');
    expect(step1?.thinkingEndedAtMs).toBeTypeOf('number');

    // Step 2 delta arrives without an intermediate end -> must NOT concatenate Step 1 text
    store.ingestWireFrame({
      wire: 'stream_frame',
      session_id: 's-multi',
      frame: { frame: 'text_delta', turn: 1, step: 2, text: 'Step 2 fresh text' },
    });
    store.flushStreamBuffer();

    const step2 = useSessionStore.getState().streamingBySession['s-multi'];
    expect(step2?.turn).toBe(1);
    expect(step2?.step).toBe(2);
    expect(step2?.text).toBe('Step 2 fresh text');
    expect(step2?.thinking).toBe('');

    // Late step_end for step 1 must NOT wipe active stream for step 2
    store.ingestWireFrame({
      wire: 'session_event',
      session_id: 's-multi',
      event: {
        seq: 10,
        timestamp_ms: 1700000010000,
        event_type: 'step_end',
        text: null,
        payload: { type: 'step_end', data: { turn: 1, step: 1 } },
      },
    });
    expect(useSessionStore.getState().streamingBySession['s-multi']?.step).toBe(2);
    expect(useSessionStore.getState().streamingBySession['s-multi']?.text).toBe('Step 2 fresh text');

    // Matching step_end for step 2 DOES clear the stream
    store.ingestWireFrame({
      wire: 'session_event',
      session_id: 's-multi',
      event: {
        seq: 11,
        timestamp_ms: 1700000011000,
        event_type: 'step_end',
        text: null,
        payload: { type: 'step_end', data: { turn: 1, step: 2 } },
      },
    });
    expect(useSessionStore.getState().streamingBySession['s-multi']).toBeUndefined();
  });

  it('orders out-of-order session_event seqs, preserves newer live events on stale hydration, and handles HITL resolving lifecycle', () => {
    const store = useSessionStore.getState();

    // Out-of-order seq insertion + duplicate seq deduplication
    store.ingestWireFrame({
      wire: 'session_event',
      session_id: 's-order',
      event: {
        seq: 3,
        timestamp_ms: 300,
        event_type: 'assistant_message',
        text: 'Hi',
        payload: {
          type: 'assistant_message',
          data: {
            turn: 1,
            step: 1,
            content: [{ kind: 'text', text: 'Hi' }],
            tool_calls: [],
            stream: [],
            interrupted: false,
          },
        },
      },
    });
    store.ingestWireFrame({
      wire: 'session_event',
      session_id: 's-order',
      event: { seq: 1, timestamp_ms: 100, event_type: 'turn_start', text: null, payload: { type: 'turn_start', data: { turn: 1 } } },
    });
    store.ingestWireFrame({
      wire: 'session_event',
      session_id: 's-order',
      event: { seq: 2, timestamp_ms: 200, event_type: 'user_message', text: 'Hello', payload: { type: 'user_message', data: { message_id: 'm-hello', source: { kind: 'user' }, content: [{ kind: 'text', text: 'Hello' }] } } },
    });
    store.ingestWireFrame({
      wire: 'session_event',
      session_id: 's-order',
      event: { seq: 2, timestamp_ms: 200, event_type: 'user_message', text: 'Hello', payload: { type: 'user_message', data: { message_id: 'm-hello', source: { kind: 'user' }, content: [{ kind: 'text', text: 'Hello' }] } } },
    });
    expect(useSessionStore.getState().eventsBySession['s-order']?.map((e) => e.seq)).toEqual([1, 2, 3]);

    // Stale HTTP hydrateSession with only seq 1..2 must NOT clobber newer live seq 3
    store.addPendingInput('s-order', {
      id: 'p-hello',
      text: 'Hello',
      placement: 'turn',
      attachmentIds: [],
      createdAtMs: 190,
    });
    store.hydrateSession(
      's-order',
      [
        { seq: 1, timestamp_ms: 100, event_type: 'turn_start', text: null, payload: { type: 'turn_start', data: { turn: 1 } } },
        { seq: 2, timestamp_ms: 200, event_type: 'user_message', text: 'Hello', payload: { type: 'user_message', data: { message_id: 'm-hello', source: { kind: 'user' }, content: [{ kind: 'text', text: 'Hello' }] } } },
      ],
      {
        session_id: 's-order',
        event_count: 2,
        plugin_projections: {},
        active_surface_count: 2,
        current_turn: 1,
        total_usage: { prompt_tokens: 0, completion_tokens: 0, cached_tokens: 0, cache_write_tokens: 0 },
        tool_cards: [],
        team_tasks: [],
        pending_inbox_next_turn: 0,
        pending_inbox_next_step: 0,
        pending_hitl_calls: [],
        last_turn_end_reason: null,
      },
    );
    expect(useSessionStore.getState().eventsBySession['s-order']?.map((e) => e.seq)).toEqual([1, 2, 3]);
    // Hydration also reconciled matching pending input
    expect(useSessionStore.getState().pendingInputsBySession['s-order']).toBeUndefined();

    // HITL markApprovalResolving -> cleared when user_message arrives, NOT prematurely on bare turn_start
    store.setApprovals('s-order', [
      {
        call_id: 'call-99',
        session_id: 's-order',
        tool_name: 'bash',
        kind: 'tool_approval',
        reason: 'Needs approval',
        raw_arguments: '{"command":"ls"}',
        options: [],
        created_at_ms: 350,
      },
    ]);
    store.markApprovalResolving('s-order', 'call-99', 'bash', 'approve_once');
    expect(useSessionStore.getState().approvalsBySession['s-order']).toHaveLength(0);
    expect(useSessionStore.getState().resolvingApprovalsBySession['s-order']?.['call-99']?.decision).toBe('approve_once');

    store.ingestWireFrame({
      wire: 'session_event',
      session_id: 's-order',
      event: { seq: 4, timestamp_ms: 400, event_type: 'turn_start', text: null, payload: { type: 'turn_start', data: { turn: 2 } } },
    });
    expect(useSessionStore.getState().resolvingApprovalsBySession['s-order']?.['call-99']).toBeDefined();

    // HITL continuation user_message clears resolvingApprovals AND does NOT consume a queued human pendingInput
    store.addPendingInput('s-order', {
      id: 'p-next',
      text: 'Next question',
      placement: 'turn',
      attachmentIds: [],
      createdAtMs: 405,
    });
    store.ingestWireFrame({
      wire: 'session_event',
      session_id: 's-order',
      event: {
        seq: 5,
        timestamp_ms: 410,
        event_type: 'user_message',
        text: "[HITL Approved Once] User approved tool 'bash' (call_id=call-99).",
        payload: {
          type: 'user_message',
          data: {
            message_id: 'm-hitl-99',
            source: { kind: 'injected', producer: 'hitl_resolution|approve_once|call-99|bash' },
            content: [{ kind: 'text', text: "[HITL Approved Once] User approved tool 'bash' (call_id=call-99)." }],
          },
        },
      },
    });
    expect(useSessionStore.getState().resolvingApprovalsBySession['s-order']).toBeUndefined();
    expect(useSessionStore.getState().pendingInputsBySession['s-order']).toHaveLength(1);
  });

  it('mergeHydratedEvents preserves live events newer than hydrated snapshot regardless of array length', () => {
    const incoming = [0, 1, 2, 3, 4].map((seq) => ({
      seq,
      timestamp_ms: 1000 + seq,
      event_type: 'user_message',
      text: `msg-${seq}`,
      payload: {
        type: 'user_message' as const,
        data: {
          message_id: `m-${seq}`,
          source: { kind: 'user' as const },
          content: [{ kind: 'text' as const, text: `msg-${seq}` }],
        },
      },
    }));
    const existingLive = [
      {
        seq: 5,
        timestamp_ms: 1005,
        event_type: 'assistant_message',
        text: 'live-5',
        payload: {
          type: 'assistant_message' as const,
          data: {
            turn: 1,
            step: 1,
            content: [{ kind: 'text' as const, text: 'live-5' }],
            tool_calls: [],
            stream: [],
            interrupted: false,
          },
        },
      },
      {
        seq: 6,
        timestamp_ms: 1006,
        event_type: 'turn_end',
        text: null,
        payload: { type: 'turn_end' as const, data: { turn: 1, reason: 'completed' as const } },
      },
    ];

    const merged = mergeHydratedEvents(existingLive, incoming);
    expect(merged.map((e) => e.seq)).toEqual([0, 1, 2, 3, 4, 5, 6]);
    expect(merged[5].text).toBe('live-5');
  });

  it('retains background session error frames and tracks awaiting_approval status per session', () => {
    const store = useSessionStore.getState();
    store.setActiveSession('s-active');

    store.ingestWireFrame({
      wire: 'error',
      session_id: 's-bg',
      message: 'Provider quota exhausted',
    });

    expect(useSessionStore.getState().errorsBySession['s-bg']).toBe('Provider quota exhausted');
    expect(useSessionStore.getState().sessionStatusById['s-bg']).toBe('error');
    expect(useSessionStore.getState().lastError).toBeNull();

    // Switching to the background session surfaces its retained error.
    store.setActiveSession('s-bg');
    expect(useSessionStore.getState().lastError).toBe('Provider quota exhausted');

    store.setApprovals('s-hitl', [
      {
        call_id: 'c-1',
        session_id: 's-hitl',
        tool_name: 'bash',
        kind: 'tool_approval',
        reason: 'Confirm command',
        raw_arguments: '{"command":"rm -rf tmp"}',
        options: [],
        created_at_ms: 1000,
      },
    ]);
    expect(useSessionStore.getState().sessionStatusById['s-hitl']).toBe('awaiting_approval');
  });

  it('evicts oldest idle cached sessions beyond MAX_CACHED_SESSIONS while keeping active and streaming sessions', () => {
    const store = useSessionStore.getState();
    store.setActiveSession('s-0');

    const makeSnap = (sid: string): SessionSnapshotDto => ({
      session_id: sid,
      event_count: 1,
      plugin_projections: {},
      active_surface_count: 0,
      current_turn: 1,
      total_usage: { prompt_tokens: 1, completion_tokens: 1, cached_tokens: 0, cache_write_tokens: 0 },
      tool_cards: [],
      team_tasks: [],
      pending_inbox_next_turn: 0,
      pending_inbox_next_step: 0,
      pending_hitl_calls: [],
      last_turn_end_reason: 'completed',
    });

    for (let i = 0; i < 30; i += 1) {
      const sid = `s-${i}`;
      store.hydrateSession(
        sid,
        [{ seq: 0, timestamp_ms: i, event_type: 'turn_start', text: null, payload: { type: 'turn_start', data: { turn: 1 } } }],
        makeSnap(sid),
      );
    }

    const state = useSessionStore.getState();
    expect(state.cachedSessionOrder.length).toBeLessThanOrEqual(24);
    expect(state.eventsBySession['s-0']).toBeDefined();
    expect(state.eventsBySession['s-1']).toBeUndefined();
    expect(state.eventsBySession['s-29']).toBeDefined();
    expect(state.sessions).toContain('s-1');
  });
});
