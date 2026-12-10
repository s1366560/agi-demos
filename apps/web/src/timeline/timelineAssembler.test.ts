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

  it('recovers persisted thinking_delta from AssistantMessage.stream and preserves strict chronological interleaving', () => {
    const events: SessionEventDto[] = [
      { seq: 1, timestamp_ms: 1000, event_type: 'turn_start', text: null, payload: { type: 'turn_start', turn: 1 } },
      {
        seq: 2,
        timestamp_ms: 1010,
        event_type: 'user_message',
        text: 'Audit Cargo.toml\n[image:att-9]',
        payload: {
          type: 'user_message',
          source: { kind: 'user' },
          content: [
            { kind: 'text', text: 'Audit Cargo.toml' },
            { kind: 'image_ref', media_id: 'att-9', mime_type: 'image/png', offloaded: false },
          ],
        },
      },
      {
        seq: 3,
        timestamp_ms: 1100,
        event_type: 'assistant_message',
        text: 'Let me inspect Cargo.toml first.',
        payload: {
          type: 'assistant_message',
          turn: 1,
          step: 1,
          content: [{ kind: 'text', text: 'Let me inspect Cargo.toml first.' }],
          stream: [
            { kind: 'thinking_delta', text: 'Step 1: ' },
            { kind: 'thinking_delta', text: 'read workspace manifest.' },
          ],
          tool_calls: [{ call_id: 'c1', name: 'read', raw_arguments: '{"path":"Cargo.toml"}' }],
          usage: { prompt_tokens: 120, completion_tokens: 30, cached_tokens: 40, cache_write_tokens: 0 },
        },
      },
      {
        seq: 4,
        timestamp_ms: 1120,
        event_type: 'tool_call',
        text: null,
        payload: { type: 'tool_call', turn: 1, step: 1, call_id: 'c1', name: 'read', raw_arguments: '{"path":"Cargo.toml"}' },
      },
      {
        seq: 5,
        timestamp_ms: 1200,
        event_type: 'tool_result',
        text: '[workspace]',
        payload: { type: 'tool_result', call_id: 'c1', is_error: false, content: [{ kind: 'text', text: '[workspace]' }] },
      },
      {
        seq: 6,
        timestamp_ms: 1500,
        event_type: 'assistant_message',
        text: 'Workspace manifest looks clean.',
        payload: {
          type: 'assistant_message',
          turn: 1,
          step: 2,
          content: [{ kind: 'text', text: 'Workspace manifest looks clean.' }],
          stream: [{ kind: 'thinking_delta', text: 'All crates accounted for.' }],
          tool_calls: [],
          usage: { prompt_tokens: 200, completion_tokens: 25, cached_tokens: 100, cache_write_tokens: 0 },
        },
      },
      { seq: 7, timestamp_ms: 1600, event_type: 'turn_end', text: null, payload: { type: 'turn_end', turn: 1, reason: 'completed' } },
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
      { seq: 1, timestamp_ms: 100, event_type: 'turn_start', text: null, payload: { type: 'turn_start', turn: 1 } },
      {
        seq: 2,
        timestamp_ms: 110,
        event_type: 'user_message',
        text: 'Subagent finished',
        payload: {
          type: 'user_message',
          source: { kind: 'subagent_settled', sender_session_id: 'child-1', summary: 'Tests green', stop_reason: 'completed' },
          content: [{ kind: 'text', text: 'All child tests passed.' }],
        },
      },
      {
        seq: 3,
        timestamp_ms: 120,
        event_type: 'user_message',
        text: 'Compaction checkpoint',
        payload: {
          type: 'user_message',
          source: { kind: 'compaction_checkpoint', compaction_id: 'cmp-1' },
          content: [{ kind: 'text', text: 'Summary checkpoint' }],
        },
      },
      {
        seq: 4,
        timestamp_ms: 130,
        event_type: 'user_message',
        text: 'Injected hint',
        payload: {
          type: 'user_message',
          source: { kind: 'injected', producer: 'memory' },
          content: [{ kind: 'text', text: 'Remember workspace uses Rust 2021.' }],
        },
      },
      {
        seq: 5,
        timestamp_ms: 140,
        event_type: 'tool_call',
        text: null,
        payload: { type: 'tool_call', turn: 1, step: 1, call_id: 'c-bash', name: 'bash', raw_arguments: '{"command":"cargo test"}' },
      },
      {
        seq: 6,
        timestamp_ms: 150,
        event_type: 'inbox_spliced',
        text: null,
        payload: {
          type: 'inbox_spliced',
          turn: 1,
          inserted: [{ id: 'q1', content: [{ kind: 'text', text: 'Only run core tests' }] }],
        },
      },
      {
        seq: 7,
        timestamp_ms: 151,
        event_type: 'user_message',
        text: 'Only run core tests',
        payload: {
          type: 'user_message',
          source: { kind: 'user' },
          content: [{ kind: 'text', text: 'Only run core tests' }],
        },
      },
      { seq: 8, timestamp_ms: 200, event_type: 'turn_end', text: null, payload: { type: 'turn_end', turn: 1, reason: 'aborted' } },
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
          payload: { type: 'user_message' },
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

  it('absorbs HITL approval pause, optimistic click, bare turn_start, and continuation into one clean turn without red error or raw prompt bubbles', () => {
    const pausedEvents: SessionEventDto[] = [
      { seq: 1, timestamp_ms: 1000, event_type: 'turn_start', text: null, payload: { type: 'turn_start', data: { turn: 1 } } },
      { seq: 2, timestamp_ms: 1005, event_type: 'step_start', text: null, payload: { type: 'step_start', data: { turn: 1, step: 1 } } },
      {
        seq: 3,
        timestamp_ms: 1010,
        event_type: 'user_message',
        text: 'Run cargo check',
        payload: { type: 'user_message', data: { source: { kind: 'user' }, content: [{ kind: 'text', text: 'Run cargo check' }] } },
      },
      {
        seq: 4,
        timestamp_ms: 1500,
        event_type: 'assistant_message',
        text: '',
        payload: {
          type: 'assistant_message',
          data: {
            turn: 1,
            step: 1,
            content: [],
            stream: [{ kind: 'thinking_delta', text: 'Need to run cargo check.' }],
            tool_calls: [{ call_id: 'c-bash-1', name: 'bash', raw_arguments: '{"command":"cargo check"}' }],
          },
        },
      },
      {
        seq: 5,
        timestamp_ms: 1510,
        event_type: 'tool_call',
        text: null,
        payload: { type: 'tool_call', data: { turn: 1, step: 1, call_id: 'c-bash-1', name: 'bash', raw_arguments: '{"command":"cargo check"}' } },
      },
      {
        seq: 6,
        timestamp_ms: 1520,
        event_type: 'tool_result',
        text: 'Approval required',
        payload: {
          type: 'tool_result',
          data: {
            call_id: 'c-bash-1',
            is_error: true,
            error: { code: 'APPROVAL_REQUIRED', reason: 'Approve bash execution' },
            content: [{ kind: 'text', text: 'Approval required' }],
          },
        },
      },
      { seq: 7, timestamp_ms: 1530, event_type: 'turn_end', text: null, payload: { type: 'turn_end', data: { turn: 1, reason: 'awaiting_human' } } },
    ];

    // 1. Paused state: turn is awaiting_human, tool is awaiting_human (NOT failed), persisted thinking has durationMs
    const paused = assembleTimeline(pausedEvents);
    expect(paused).toHaveLength(1);
    expect(paused[0].status).toBe('awaiting_human');
    const pausedPg = paused[0].items.find((i) => i.kind === 'process_group');
    expect(pausedPg && pausedPg.kind === 'process_group' ? pausedPg.tools[0]?.status : '').toBe('awaiting_human');
    expect(pausedPg && pausedPg.kind === 'process_group' ? pausedPg.tools[0]?.isError : true).toBe(false);
    expect(pausedPg && pausedPg.kind === 'process_group' ? pausedPg.reasoning[0]?.durationMs : 0).toBe(495);

    // 2. Immediately after clicking Approve Once (optimistic resolvingApprovals) -> transitions to running
    const resolving = {
      'c-bash-1': {
        callId: 'c-bash-1',
        toolName: 'bash',
        decision: 'approve_once',
        startedAtMs: 1600,
      },
    };
    const optimistic = assembleTimeline(pausedEvents, undefined, undefined, undefined, resolving);
    expect(optimistic).toHaveLength(1);
    expect(optimistic[0].status).toBe('running');
    expect(optimistic[0].items.some((i) => i.kind === 'hitl_resolution' && i.pending)).toBe(true);

    // 3. Bare turn_start(2) arrives before user_message -> still absorbed into Turn 1 (zero transient Turn 2)
    const bareStart = assembleTimeline(
      [
        ...pausedEvents,
        { seq: 8, timestamp_ms: 1610, event_type: 'turn_start', text: null, payload: { type: 'turn_start', data: { turn: 2 } } },
      ],
      undefined,
      undefined,
      undefined,
      resolving,
    );
    expect(bareStart).toHaveLength(1);
    expect(bareStart[0].status).toBe('running');

    // 4. Full continuation turn completes with live ToolCardView meta -> 1 logical turn, 1 human user bubble
    const completedEvents: SessionEventDto[] = [
      ...pausedEvents,
      { seq: 8, timestamp_ms: 1610, event_type: 'turn_start', text: null, payload: { type: 'turn_start', data: { turn: 2 } } },
      {
        seq: 9,
        timestamp_ms: 1620,
        event_type: 'user_message',
        text: "[HITL Approved Once] User approved tool 'bash' (call_id=c-bash-1).",
        payload: {
          type: 'user_message',
          data: {
            source: { kind: 'injected', producer: 'hitl_resolution|approve_once|c-bash-1|bash' },
            content: [{ kind: 'text', text: "[HITL Approved Once] User approved tool 'bash' (call_id=c-bash-1)." }],
          },
        },
      },
      {
        seq: 10,
        timestamp_ms: 1700,
        event_type: 'tool_call',
        text: null,
        payload: { type: 'tool_call', data: { turn: 2, step: 1, call_id: 'c-bash-2', name: 'bash', raw_arguments: '{"command":"cargo check"}' } },
      },
      {
        seq: 11,
        timestamp_ms: 1850,
        event_type: 'tool_result',
        text: 'Finished dev',
        payload: {
          type: 'tool_result',
          data: {
            call_id: 'c-bash-2',
            is_error: false,
            content: [{ kind: 'text', text: 'Finished dev' }],
            meta: { card: 'terminal', title: 'bash', command: 'cargo check', exit_code: 0 },
          },
        },
      },
      {
        seq: 12,
        timestamp_ms: 2000,
        event_type: 'assistant_message',
        text: 'cargo check succeeded.',
        payload: { type: 'assistant_message', data: { turn: 2, step: 2, content: [{ kind: 'text', text: 'cargo check succeeded.' }], tool_calls: [] } },
      },
      { seq: 13, timestamp_ms: 2010, event_type: 'turn_end', text: null, payload: { type: 'turn_end', data: { turn: 2, reason: 'completed' } } },
    ];

    const done = assembleTimeline(completedEvents);
    expect(done).toHaveLength(1);
    expect(done[0].status).toBe('completed');
    expect(done[0].userMessages).toHaveLength(1);
    expect(done[0].userMessages[0].text).toBe('Run cargo check');
    const hitlRow = done[0].items.find((i) => i.kind === 'hitl_resolution');
    expect(hitlRow && hitlRow.kind === 'hitl_resolution' ? hitlRow.decision : '').toBe('approve_once');
    // Live meta hydrated tool card even without a projection snapshot
    const allTools = done[0].items
      .filter((i): i is Extract<typeof i, { kind: 'process_group' }> => i.kind === 'process_group')
      .flatMap((g) => g.tools);
    expect(allTools.find((t) => t.callId === 'c-bash-1')?.hitlDecision).toBe('approve_once');
    expect(allTools.find((t) => t.callId === 'c-bash-2')?.card?.view?.card).toBe('terminal');
  });

  it('settles ignored HITL turn when user sends a fresh prompt and keeps multi-turn user bubble above streaming reply', () => {
    const events: SessionEventDto[] = [
      { seq: 1, timestamp_ms: 100, event_type: 'turn_start', text: null, payload: { type: 'turn_start', data: { turn: 1 } } },
      { seq: 2, timestamp_ms: 110, event_type: 'user_message', text: 'First task', payload: { type: 'user_message', data: { source: { kind: 'user' }, content: [{ kind: 'text', text: 'First task' }] } } },
      { seq: 3, timestamp_ms: 120, event_type: 'tool_call', text: null, payload: { type: 'tool_call', data: { turn: 1, step: 1, call_id: 'c-ask', name: 'ask_user', raw_arguments: '{"question":"Which env?"}' } } },
      {
        seq: 4,
        timestamp_ms: 130,
        event_type: 'tool_result',
        text: 'Awaiting answer',
        payload: { type: 'tool_result', data: { call_id: 'c-ask', is_error: true, error: { code: 'AWAITING_HUMAN' }, content: [{ kind: 'text', text: 'Awaiting answer' }] } },
      },
      { seq: 5, timestamp_ms: 140, event_type: 'turn_end', text: null, payload: { type: 'turn_end', data: { turn: 1, reason: 'awaiting_human' } } },
    ];

    // User ignores HITL and sends a brand new Turn 2 prompt while Turn 2 starts streaming
    const turns = assembleTimeline(
      events,
      {
        turn: 2,
        step: 1,
        text: 'Starting fresh task...',
        thinking: '',
        toolCallDeltas: {},
        active: true,
        startedAtMs: 210,
      },
      undefined,
      [
        {
          id: 'p-turn2',
          text: 'Never mind, do task 2 instead',
          placement: 'turn',
          attachmentIds: [],
          createdAtMs: 200,
        },
      ],
    );

    expect(turns).toHaveLength(2);
    expect(turns[0].status).toBe('stopped');
    expect(turns[1].status).toBe('running');
    expect(turns[1].userMessages[0]?.text).toBe('Never mind, do task 2 instead');
    const t2Reply = turns[1].items.find((i) => i.kind === 'assistant_reply');
    expect(t2Reply && t2Reply.kind === 'assistant_reply' ? t2Reply.text : '').toBe(
      'Starting fresh task...',
    );
  });

  it('keeps explicit-lifecycle multi-step turn running between step 1 tool_result and step 2 stream start', () => {
    const midTurnEvents: SessionEventDto[] = [
      { seq: 1, timestamp_ms: 100, event_type: 'turn_start', text: null, payload: { type: 'turn_start', data: { turn: 1 } } },
      { seq: 2, timestamp_ms: 110, event_type: 'user_message', text: 'Inspect files', payload: { type: 'user_message', data: { source: { kind: 'user' }, content: [{ kind: 'text', text: 'Inspect files' }] } } },
      {
        seq: 3,
        timestamp_ms: 120,
        event_type: 'assistant_message',
        text: 'Let me check Cargo.toml.',
        payload: {
          type: 'assistant_message',
          data: {
            turn: 1,
            step: 1,
            content: [{ kind: 'text', text: 'Let me check Cargo.toml.' }],
            tool_calls: [{ call_id: 'c1', name: 'read', raw_arguments: '{"path":"Cargo.toml"}' }],
          },
        },
      },
      { seq: 4, timestamp_ms: 130, event_type: 'tool_call', text: null, payload: { type: 'tool_call', data: { turn: 1, step: 1, call_id: 'c1', name: 'read', raw_arguments: '{"path":"Cargo.toml"}' } } },
      { seq: 5, timestamp_ms: 140, event_type: 'tool_result', text: '[workspace]', payload: { type: 'tool_result', data: { call_id: 'c1', is_error: false, content: [{ kind: 'text', text: '[workspace]' }] } } },
      { seq: 6, timestamp_ms: 145, event_type: 'step_end', text: null, payload: { type: 'step_end', data: { turn: 1, step: 1 } } },
    ];

    const turns = assembleTimeline(midTurnEvents);
    expect(turns).toHaveLength(1);
    expect(turns[0].status).toBe('running');
  });

  it('extracts clean ask_user answers and absorbs chained HITL pauses within the same logical turn', () => {
    const events: SessionEventDto[] = [
      { seq: 1, timestamp_ms: 100, event_type: 'turn_start', text: null, payload: { type: 'turn_start', data: { turn: 1 } } },
      { seq: 2, timestamp_ms: 110, event_type: 'user_message', text: 'Deploy service', payload: { type: 'user_message', data: { source: { kind: 'user' }, content: [{ kind: 'text', text: 'Deploy service' }] } } },
      { seq: 3, timestamp_ms: 120, event_type: 'tool_call', text: null, payload: { type: 'tool_call', data: { turn: 1, step: 1, call_id: 'c-ask', name: 'ask_user', raw_arguments: '{"question":"Staging or prod?"}' } } },
      { seq: 4, timestamp_ms: 130, event_type: 'tool_result', text: 'Awaiting answer', payload: { type: 'tool_result', data: { call_id: 'c-ask', is_error: true, error: { code: 'AWAITING_HUMAN' }, content: [{ kind: 'text', text: 'Awaiting answer' }] } } },
      { seq: 5, timestamp_ms: 140, event_type: 'turn_end', text: null, payload: { type: 'turn_end', data: { turn: 1, reason: 'awaiting_human' } } },
      // Continuation 1: ask_user answered -> triggers bash approval
      { seq: 6, timestamp_ms: 200, event_type: 'turn_start', text: null, payload: { type: 'turn_start', data: { turn: 2 } } },
      {
        seq: 7,
        timestamp_ms: 210,
        event_type: 'user_message',
        text: "[Human Answer to 'Staging or prod?'] Staging please",
        payload: {
          type: 'user_message',
          data: {
            source: { kind: 'injected', producer: 'hitl_resolution|answer|c-ask|ask_user' },
            content: [{ kind: 'text', text: "[Human Answer to 'Staging or prod?'] Staging please" }],
          },
        },
      },
      { seq: 8, timestamp_ms: 220, event_type: 'tool_call', text: null, payload: { type: 'tool_call', data: { turn: 2, step: 1, call_id: 'c-deploy', name: 'bash', raw_arguments: '{"command":"./deploy.sh staging"}' } } },
      { seq: 9, timestamp_ms: 230, event_type: 'tool_result', text: 'Approval required', payload: { type: 'tool_result', data: { call_id: 'c-deploy', is_error: true, error: { code: 'APPROVAL_REQUIRED' }, content: [{ kind: 'text', text: 'Approval required' }] } } },
      { seq: 10, timestamp_ms: 240, event_type: 'turn_end', text: null, payload: { type: 'turn_end', data: { turn: 2, reason: 'awaiting_human' } } },
      // Continuation 2: bash denied -> assistant acknowledges gracefully
      { seq: 11, timestamp_ms: 300, event_type: 'turn_start', text: null, payload: { type: 'turn_start', data: { turn: 3 } } },
      {
        seq: 12,
        timestamp_ms: 310,
        event_type: 'user_message',
        text: "[HITL Denied] User denied tool 'bash' (call_id=c-deploy): Dry run only. Do not execute it; choose an alternative or ask the user.",
        payload: {
          type: 'user_message',
          data: {
            source: { kind: 'injected', producer: 'hitl_resolution|deny|c-deploy|bash' },
            content: [{ kind: 'text', text: "[HITL Denied] User denied tool 'bash' (call_id=c-deploy): Dry run only. Do not execute it; choose an alternative or ask the user." }],
          },
        },
      },
      { seq: 13, timestamp_ms: 350, event_type: 'assistant_message', text: 'Skipped deploy as requested.', payload: { type: 'assistant_message', data: { turn: 3, step: 1, content: [{ kind: 'text', text: 'Skipped deploy as requested.' }], tool_calls: [] } } },
      { seq: 14, timestamp_ms: 360, event_type: 'turn_end', text: null, payload: { type: 'turn_end', data: { turn: 3, reason: 'completed' } } },
    ];

    const turns = assembleTimeline(events);
    expect(turns).toHaveLength(1);
    expect(turns[0].status).toBe('completed');
    expect(turns[0].userMessages).toHaveLength(1);
    const hitlItems = turns[0].items.filter(
      (i): i is Extract<typeof i, { kind: 'hitl_resolution' }> => i.kind === 'hitl_resolution',
    );
    expect(hitlItems).toHaveLength(2);
    expect(hitlItems[0]).toMatchObject({ decision: 'answer', detail: 'Staging please' });
    expect(hitlItems[1]).toMatchObject({ decision: 'deny', toolName: 'bash', detail: 'Dry run only' });
    const allTools = turns[0].items
      .filter((i): i is Extract<typeof i, { kind: 'process_group' }> => i.kind === 'process_group')
      .flatMap((g) => g.tools);
    expect(allTools.find((t) => t.callId === 'c-ask')?.status).toBe('succeeded');
    expect(allTools.find((t) => t.callId === 'c-deploy')?.status).toBe('stopped');
    expect(allTools.find((t) => t.callId === 'c-deploy')?.hitlDecision).toBe('deny');
  });
});
