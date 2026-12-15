import '@testing-library/jest-dom/vitest';
import { describe, expect, it } from 'vitest';

import { assembleTimeline, classifyToolCategory } from './timelineAssembler';

import type { SessionEventDto } from '@agistack/plugin-contracts/generated/SessionEventDto';
import type { SessionSnapshotDto } from '@agistack/plugin-contracts/generated/SessionSnapshotDto';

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
        payload: { type: 'turn_start', data: { turn: 1 } },
      },
      {
        seq: 2,
        timestamp_ms: 1010,
        event_type: 'user_message',
        text: 'Inspect lib.rs and update it',
        payload: {
          type: 'user_message',
          data: {
            message_id: 'm-inspect',
            source: { kind: 'user' },
            content: [{ kind: 'text', text: 'Inspect lib.rs and update it' }],
          },
        },
      },
      {
        seq: 3,
        timestamp_ms: 1100,
        event_type: 'tool_call',
        text: null,
        payload: {
          type: 'tool_call',
          data: {
            turn: 1,
            step: 1,
            call_id: 'call-1',
            name: 'read_file',
            raw_arguments: '{"path":"crates/core/src/lib.rs"}',
          },
        },
      },
      {
        seq: 4,
        timestamp_ms: 1200,
        event_type: 'tool_result',
        text: 'pub mod agent;',
        payload: {
          type: 'tool_result',
          data: {
            turn: 1,
            step: 1,
            call_id: 'call-1',
            is_error: false,
            content: [{ kind: 'text', text: 'pub mod agent;' }],
          },
        },
      },
      {
        seq: 5,
        timestamp_ms: 1400,
        event_type: 'tool_call',
        text: null,
        payload: {
          type: 'tool_call',
          data: {
            turn: 1,
            step: 2,
            call_id: 'call-2',
            name: 'edit',
            raw_arguments: '{"path":"crates/core/src/lib.rs"}',
          },
        },
      },
      {
        seq: 6,
        timestamp_ms: 1600,
        event_type: 'tool_result',
        text: 'patched',
        payload: {
          type: 'tool_result',
          data: {
            turn: 1,
            step: 2,
            call_id: 'call-2',
            is_error: false,
            content: [{ kind: 'text', text: 'patched' }],
          },
        },
      },
      {
        seq: 7,
        timestamp_ms: 1800,
        event_type: 'assistant_message',
        text: 'Updated `crates/core/src/lib.rs`.',
        payload: {
          type: 'assistant_message',
          data: {
            turn: 1,
            step: 2,
            content: [{ kind: 'text', text: 'Updated `crates/core/src/lib.rs`.' }],
            tool_calls: [],
            stream: [{ kind: 'thinking_delta', text: 'Checking exports first.' }],
            interrupted: false,
          },
        },
      },
      {
        seq: 8,
        timestamp_ms: 2000,
        event_type: 'turn_end',
        text: null,
        payload: { type: 'turn_end', data: { turn: 1, reason: 'completed' } },
      },
    ];

    const snapshot: SessionSnapshotDto = {
      session_id: 's1',
      event_count: 8,
      plugin_projections: {},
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
          payload: {
            type: 'user_message',
            data: {
              message_id: 'm-hello-stream',
              source: { kind: 'user' },
              content: [{ kind: 'text', text: 'Hello' }],
            },
          },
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

  it('recovers persisted thinking_delta from AssistantMessage.stream and preserves strict chronological interleaving', () => {
    const events: SessionEventDto[] = [
      { seq: 1, timestamp_ms: 1000, event_type: 'turn_start', text: null, payload: { type: 'turn_start', data: { turn: 1 } } },
      {
        seq: 2,
        timestamp_ms: 1010,
        event_type: 'user_message',
        text: 'Audit Cargo.toml\n[image:att-9]',
        payload: {
          type: 'user_message',
          data: {
            message_id: 'm-audit',
            source: { kind: 'user' },
            content: [
              { kind: 'text', text: 'Audit Cargo.toml' },
              { kind: 'image_ref', media_id: 'att-9', mime_type: 'image/png', offloaded: false },
            ],
          },
        },
      },
      {
        seq: 3,
        timestamp_ms: 1100,
        event_type: 'assistant_message',
        text: 'Let me inspect Cargo.toml first.',
        payload: {
          type: 'assistant_message',
          data: {
            turn: 1,
            step: 1,
            content: [{ kind: 'text', text: 'Let me inspect Cargo.toml first.' }],
            stream: [
              { kind: 'thinking_delta', text: 'Step 1: ' },
              { kind: 'thinking_delta', text: 'read workspace manifest.' },
            ],
            tool_calls: [{ call_id: 'c1', name: 'read', raw_arguments: '{"path":"Cargo.toml"}' }],
            usage: { prompt_tokens: 120, completion_tokens: 30, cached_tokens: 40, cache_write_tokens: 0 },
            interrupted: false,
          },
        },
      },
      {
        seq: 4,
        timestamp_ms: 1120,
        event_type: 'tool_call',
        text: null,
        payload: { type: 'tool_call', data: { turn: 1, step: 1, call_id: 'c1', name: 'read', raw_arguments: '{"path":"Cargo.toml"}' } },
      },
      {
        seq: 5,
        timestamp_ms: 1200,
        event_type: 'tool_result',
        text: '[workspace]',
        payload: { type: 'tool_result', data: { turn: 1, step: 1, call_id: 'c1', is_error: false, content: [{ kind: 'text', text: '[workspace]' }] } },
      },
      {
        seq: 6,
        timestamp_ms: 1500,
        event_type: 'assistant_message',
        text: 'Workspace manifest looks clean.',
        payload: {
          type: 'assistant_message',
          data: {
            turn: 1,
            step: 2,
            content: [{ kind: 'text', text: 'Workspace manifest looks clean.' }],
            stream: [{ kind: 'thinking_delta', text: 'All crates accounted for.' }],
            tool_calls: [],
            usage: { prompt_tokens: 200, completion_tokens: 25, cached_tokens: 100, cache_write_tokens: 0 },
            interrupted: false,
          },
        },
      },
      { seq: 7, timestamp_ms: 1600, event_type: 'turn_end', text: null, payload: { type: 'turn_end', data: { turn: 1, reason: 'completed' } } },
    ];

    // Even if a stale inactive stream object lingers, a completed turn must NEVER resurrect to `running`.
    const turns = assembleTimeline(events, {
      turn: 1,
      step: 2,
      text: 'Workspace manifest looks clean.',
      thinking: 'All crates accounted for.',
      toolCallDeltas: {},
      active: false,
      interrupted: false,
    });

    expect(turns).toHaveLength(1);
    const t = turns[0];
    expect(t.status).toBe('completed');
    expect(t.userMessages[0].text).toBe('Audit Cargo.toml');
    expect(t.userMessages[0].images).toEqual(['att-9']);
    expect(t.usage).toEqual({
      prompt_tokens: 320,
      completion_tokens: 55,
      cached_tokens: 140,
      cache_write_tokens: 0,
    });

    // Exact chronological interleaving: G1[think1] -> reply1 -> G2[tool c1, think2] -> reply2(final)
    expect(t.items.map((it) => it.kind)).toEqual([
      'process_group',
      'assistant_reply',
      'process_group',
      'assistant_reply',
    ]);
    const g1 = t.items[0];
    expect(g1.kind === 'process_group' ? g1.reasoning[0]?.text : '').toBe(
      'Step 1: read workspace manifest.',
    );
    const r1 = t.items[1];
    expect(r1.kind === 'assistant_reply' && r1.hasToolCalls).toBe(true);
    expect(r1.kind === 'assistant_reply' && r1.isFinalAnswer).toBe(false);
    const r2 = t.items[3];
    expect(r2.kind === 'assistant_reply' && r2.isFinalAnswer).toBe(true);
  });

  it('classifies MessageSource variants, keeps mid-turn steering in same turn, and handles abort/error/max_steps cleanly', () => {
    const events: SessionEventDto[] = [
      { seq: 1, timestamp_ms: 100, event_type: 'turn_start', text: null, payload: { type: 'turn_start', data: { turn: 1 } } },
      {
        seq: 2,
        timestamp_ms: 110,
        event_type: 'user_message',
        text: 'Subagent finished',
        payload: {
          type: 'user_message',
          data: {
            message_id: 'm-sub',
            source: { kind: 'subagent_settled', sender_session_id: 'child-1', summary: 'Tests green', stop_reason: 'completed' },
            content: [{ kind: 'text', text: 'All child tests passed.' }],
          },
        },
      },
      {
        seq: 3,
        timestamp_ms: 120,
        event_type: 'user_message',
        text: 'Compaction checkpoint',
        payload: {
          type: 'user_message',
          data: {
            message_id: 'm-cmp',
            source: { kind: 'compaction_checkpoint', compaction_id: 'cmp-1' },
            content: [{ kind: 'text', text: 'Summary checkpoint' }],
          },
        },
      },
      {
        seq: 4,
        timestamp_ms: 130,
        event_type: 'user_message',
        text: 'Injected hint',
        payload: {
          type: 'user_message',
          data: {
            message_id: 'm-inj',
            source: { kind: 'injected', producer: 'memory' },
            content: [{ kind: 'text', text: 'Remember workspace uses Rust 2021.' }],
          },
        },
      },
      {
        seq: 5,
        timestamp_ms: 140,
        event_type: 'tool_call',
        text: null,
        payload: { type: 'tool_call', data: { turn: 1, step: 1, call_id: 'c-bash', name: 'bash', raw_arguments: '{"command":"cargo test"}' } },
      },
      {
        seq: 6,
        timestamp_ms: 150,
        event_type: 'inbox_spliced',
        text: null,
        payload: {
          type: 'inbox_spliced',
          data: {
            target: 'next_step',
            start: 0,
            delete_count: 0,
            inserted: [
              {
                message_id: 'q1',
                content: [{ kind: 'text', text: 'Only run core tests' }],
                source: { kind: 'user' },
              },
            ],
          },
        },
      },
      {
        seq: 7,
        timestamp_ms: 151,
        event_type: 'user_message',
        text: 'Only run core tests',
        payload: {
          type: 'user_message',
          data: {
            message_id: 'm-steer',
            source: { kind: 'user' },
            content: [{ kind: 'text', text: 'Only run core tests' }],
          },
        },
      },
      { seq: 8, timestamp_ms: 200, event_type: 'turn_end', text: null, payload: { type: 'turn_end', data: { turn: 1, reason: 'aborted' } } },
    ];

    const turns = assembleTimeline(events);
    expect(turns).toHaveLength(1);
    const t = turns[0];
    expect(t.trigger?.kind).toBe('subagent_settled');
    expect(t.trigger?.summary).toBe('Tests green');
    expect(t.userMessages).toHaveLength(0); // compaction_checkpoint & injected did NOT become user bubbles
    expect(t.hasHumanInterruption).toBe(true);
    expect(t.status).toBe('stopped');

    // inbox_spliced + durable user_message deduplicated to ONE steering node
    const steers = t.items.filter((i) => i.kind === 'steering');
    expect(steers).toHaveLength(1);
    expect(steers[0].kind === 'steering' ? steers[0].text : '').toBe('Only run core tests');

    // Aborted turn synthesizes `stopped` on running tool and emits NO turn_error card
    const pg = t.items.find((i) => i.kind === 'process_group');
    expect(pg && pg.kind === 'process_group' ? pg.tools[0]?.status : '').toBe('stopped');
    expect(pg && pg.kind === 'process_group' ? pg.contexts[0]?.producer : '').toBe('memory');
    expect(t.items.some((i) => i.kind === 'turn_error')).toBe(false);
  });

  it('surfaces real tool names during preparing stream frames', () => {
    const turns = assembleTimeline(
      [
        {
          seq: 1,
          timestamp_ms: 100,
          event_type: 'user_message',
          text: 'Write main.rs',
          payload: {
            type: 'user_message',
            data: {
              message_id: 'm-write',
              source: { kind: 'user' },
              content: [{ kind: 'text', text: 'Write main.rs' }],
            },
          },
        },
      ],
      {
        turn: 1,
        step: 1,
        text: '',
        thinking: '',
        toolCallDeltas: { 'c-w': '{"path":"src/main.rs","content":"fn main() {' },
        toolCalls: {
          'c-w': {
            callId: 'c-w',
            name: 'write_file',
            rawArguments: '{"path":"src/main.rs","content":"fn main() {',
          },
        },
        active: true,
      },
    );

    const pg = turns[0].items.find((i) => i.kind === 'process_group');
    expect(pg && pg.kind === 'process_group' ? pg.tools[0]?.name : '').toBe('write_file');
    expect(pg && pg.kind === 'process_group' ? pg.tools[0]?.category : '').toBe('write');
    expect(pg && pg.kind === 'process_group' ? pg.tools[0]?.status : '').toBe('preparing');
  });

  it('handles authentic Rust LoopDriver next_turn inbox_spliced journal without phantom turns and honors assistant_message.interrupted', () => {
    const events: SessionEventDto[] = [
      {
        seq: 1,
        timestamp_ms: 1000,
        event_type: 'inbox_spliced',
        text: null,
        payload: {
          type: 'inbox_spliced',
          data: {
            target: 'next_turn',
            start: 0,
            delete_count: 0,
            inserted: [
              {
                message_id: 'msg-1',
                content: [{ kind: 'text', text: 'hello' }],
                source: { kind: 'user' },
              },
            ],
          },
        },
      },
      { seq: 2, timestamp_ms: 1002, event_type: 'turn_start', text: null, payload: { type: 'turn_start', data: { turn: 1 } } },
      { seq: 3, timestamp_ms: 1003, event_type: 'inbox_spliced', text: null, payload: { type: 'inbox_spliced', data: { target: 'next_turn', start: 0, delete_count: 1, inserted: [] } } },
      {
        seq: 4,
        timestamp_ms: 1004,
        event_type: 'user_message',
        text: 'hello',
        payload: {
          type: 'user_message',
          data: {
            message_id: 'msg-1',
            content: [{ kind: 'text', text: 'hello' }],
            source: { kind: 'user' },
          },
        },
      },
      {
        seq: 5,
        timestamp_ms: 1050,
        event_type: 'assistant_message',
        text: 'Partial answer before stop',
        payload: {
          type: 'assistant_message',
          data: {
            turn: 1,
            step: 1,
            content: [{ kind: 'text', text: 'Partial answer before stop' }],
            tool_calls: [],
            stream: [],
            interrupted: true,
          },
        },
      },
      { seq: 6, timestamp_ms: 1060, event_type: 'turn_end', text: null, payload: { type: 'turn_end', data: { turn: 1, reason: 'aborted' } } },
    ];

    const turns = assembleTimeline(events);
    expect(turns).toHaveLength(1);
    expect(turns[0].anchorSeq).toBe(2);
    expect(turns[0].userMessages).toHaveLength(1);
    expect(turns[0].userMessages[0].text).toBe('hello');
    expect(turns[0].items.filter((i) => i.kind === 'steering')).toHaveLength(0);
    const reply = turns[0].items.find((i) => i.kind === 'assistant_reply');
    expect(reply && reply.kind === 'assistant_reply' ? reply.interrupted : false).toBe(true);
  });
});
