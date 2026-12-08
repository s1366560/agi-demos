import { afterEach, describe, expect, it } from 'vitest';

import { useSessionStore } from '@/stores/sessionStore';

import type { ServerWireFrame } from '@/generated/ServerWireFrame';

describe('sessionStore', () => {
  afterEach(() => {
    useSessionStore.getState().reset();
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
        payload: { type: 'assistant_message' },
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
});
