import { describe, expect, it } from 'vitest';

import { assembleTimeline, classifyToolCategory } from '@/timeline/timelineAssembler';

import type { SessionEventDto } from '@/generated/SessionEventDto';
import type { SessionSnapshotDto } from '@/generated/SessionSnapshotDto';

describe('assembleTimeline', () => {
  it('classifies tool names into semantic process categories', () => {
    expect(classifyToolCategory('read_file')).toBe('read');
    expect(classifyToolCategory('grep')).toBe('search');
    expect(classifyToolCategory('apply_patch')).toBe('edit');
    expect(classifyToolCategory('bash')).toBe('commands');
    expect(classifyToolCategory('run_code')).toBe('code');
    expect(classifyToolCategory('memory_search')).toBe('memory');
  });

  it('assembles multi-turn events with process groups, streaming deltas, and modified-file rollups', () => {
    const events: SessionEventDto[] = [
      {
        seq: 1,
        timestamp_ms: 1000,
        event_type: 'turn_start',
        text: null,
        payload: { type: 'turn_start', turn: 1 },
      },
      {
        seq: 2,
        timestamp_ms: 1010,
        event_type: 'user_message',
        text: 'Inspect lib.rs and update it',
        payload: { type: 'user_message' },
      },
      {
        seq: 3,
        timestamp_ms: 1100,
        event_type: 'tool_call',
        text: null,
        payload: {
          type: 'tool_call',
          call_id: 'call-1',
          name: 'read_file',
          raw_arguments: '{"path":"crates/core/src/lib.rs"}',
        },
      },
      {
        seq: 4,
        timestamp_ms: 1200,
        event_type: 'tool_result',
        text: 'pub mod agent;',
        payload: { type: 'tool_result', call_id: 'call-1', is_error: false },
      },
      {
        seq: 5,
        timestamp_ms: 1400,
        event_type: 'tool_call',
        text: null,
        payload: {
          type: 'tool_call',
          call_id: 'call-2',
          name: 'edit',
          raw_arguments: '{"path":"crates/core/src/lib.rs"}',
        },
      },
      {
        seq: 6,
        timestamp_ms: 1600,
        event_type: 'tool_result',
        text: 'patched',
        payload: { type: 'tool_result', call_id: 'call-2', is_error: false },
      },
      {
        seq: 7,
        timestamp_ms: 1800,
        event_type: 'assistant_message',
        text: 'Updated `crates/core/src/lib.rs`.',
        payload: { type: 'assistant_message', thinking: 'Checking exports first.' },
      },
      {
        seq: 8,
        timestamp_ms: 2000,
        event_type: 'turn_end',
        text: null,
        payload: { type: 'turn_end', turn: 1, reason: 'completed' },
      },
    ];

    const snapshot: SessionSnapshotDto = {
      session_id: 's1',
      event_count: 8,
      active_surface_count: 8,
      current_turn: 1,
      total_usage: {
        prompt_tokens: 100,
        completion_tokens: 50,
        cached_tokens: 0,
        cache_write_tokens: 0,
      },
      tool_cards: [
        {
          call_id: 'call-2',
          name: 'edit',
          turn: 1,
          step: 2,
          status: 'succeeded',
          is_error: false,
          view: {
            card: 'diff',
            title: 'Edit lib.rs',
            path: 'crates/core/src/lib.rs',
            added_lines: 5,
            removed_lines: 2,
          },
        },
      ],
      team_tasks: [],
      pending_inbox_next_turn: 0,
      pending_inbox_next_step: 0,
      pending_hitl_calls: [],
      last_turn_end_reason: 'completed',
    };

    const turns = assembleTimeline(events, undefined, snapshot);
    expect(turns).toHaveLength(1);
    expect(turns[0].status).toBe('completed');
    expect(turns[0].durationMs).toBe(1000);
    expect(turns[0].userMessages[0].text).toBe('Inspect lib.rs and update it');
    expect(turns[0].modifiedFiles).toEqual([
      { path: 'crates/core/src/lib.rs', addedLines: 5, removedLines: 2 },
    ]);
    expect(turns[0].items.some((item) => item.kind === 'process_group')).toBe(true);
    expect(turns[0].items.some((item) => item.kind === 'assistant_reply')).toBe(true);
  });

  it('overlays live streaming text and thinking onto an active turn', () => {
    const turns = assembleTimeline(
      [
        {
          seq: 1,
          timestamp_ms: 100,
          event_type: 'user_message',
          text: 'Hello',
          payload: { type: 'user_message' },
        },
      ],
      {
        turn: 1,
        step: 1,
        text: 'Streaming answer...',
        thinking: 'Reasoning step',
        toolCallDeltas: {},
        active: true,
      },
    );

    expect(turns).toHaveLength(1);
    expect(turns[0].status).toBe('running');
    const reply = turns[0].items.find((i) => i.kind === 'assistant_reply');
    expect(reply && reply.kind === 'assistant_reply' ? reply.text : '').toBe('Streaming answer...');
  });
});
