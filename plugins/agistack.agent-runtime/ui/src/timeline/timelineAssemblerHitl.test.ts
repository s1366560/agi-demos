import '@testing-library/jest-dom/vitest';
import { describe, expect, it } from 'vitest';

import { assembleTimeline } from './timelineAssembler';

import type { SessionEventDto } from '@agistack/plugin-contracts/generated/SessionEventDto';

describe('assembleTimeline (HITL & multi-step)', () => {
  it('absorbs HITL approval pause, optimistic click, bare turn_start, and continuation into one clean turn without red error or raw prompt bubbles', () => {
    const pausedEvents: SessionEventDto[] = [
      { seq: 1, timestamp_ms: 1000, event_type: 'turn_start', text: null, payload: { type: 'turn_start', data: { turn: 1 } } },
      { seq: 2, timestamp_ms: 1005, event_type: 'step_start', text: null, payload: { type: 'step_start', data: { turn: 1, step: 1 } } },
      {
        seq: 3,
        timestamp_ms: 1010,
        event_type: 'user_message',
        text: 'Run cargo check',
        payload: { type: 'user_message', data: { message_id: 'm-cc', source: { kind: 'user' }, content: [{ kind: 'text', text: 'Run cargo check' }] } },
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
            interrupted: false,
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
            turn: 1,
            step: 1,
            call_id: 'c-bash-1',
            is_error: true,
            error: { name: 'ApprovalRequired', code: 'APPROVAL_REQUIRED', reason: 'Approve bash execution' },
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
            message_id: 'm-hitl-1',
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
            turn: 2,
            step: 1,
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
        payload: { type: 'assistant_message', data: { turn: 2, step: 2, content: [{ kind: 'text', text: 'cargo check succeeded.' }], tool_calls: [], stream: [], interrupted: false } },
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
      { seq: 2, timestamp_ms: 110, event_type: 'user_message', text: 'First task', payload: { type: 'user_message', data: { message_id: 'm-t1', source: { kind: 'user' }, content: [{ kind: 'text', text: 'First task' }] } } },
      { seq: 3, timestamp_ms: 120, event_type: 'tool_call', text: null, payload: { type: 'tool_call', data: { turn: 1, step: 1, call_id: 'c-ask', name: 'ask_user', raw_arguments: '{"question":"Which env?"}' } } },
      {
        seq: 4,
        timestamp_ms: 130,
        event_type: 'tool_result',
        text: 'Awaiting answer',
        payload: { type: 'tool_result', data: { turn: 1, step: 1, call_id: 'c-ask', is_error: true, error: { name: 'AwaitingHuman', code: 'AWAITING_HUMAN' }, content: [{ kind: 'text', text: 'Awaiting answer' }] } },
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
      { seq: 2, timestamp_ms: 110, event_type: 'user_message', text: 'Inspect files', payload: { type: 'user_message', data: { message_id: 'm-ins', source: { kind: 'user' }, content: [{ kind: 'text', text: 'Inspect files' }] } } },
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
            stream: [],
            interrupted: false,
          },
        },
      },
      { seq: 4, timestamp_ms: 130, event_type: 'tool_call', text: null, payload: { type: 'tool_call', data: { turn: 1, step: 1, call_id: 'c1', name: 'read', raw_arguments: '{"path":"Cargo.toml"}' } } },
      { seq: 5, timestamp_ms: 140, event_type: 'tool_result', text: '[workspace]', payload: { type: 'tool_result', data: { turn: 1, step: 1, call_id: 'c1', is_error: false, content: [{ kind: 'text', text: '[workspace]' }] } } },
      { seq: 6, timestamp_ms: 145, event_type: 'step_end', text: null, payload: { type: 'step_end', data: { turn: 1, step: 1 } } },
    ];

    const turns = assembleTimeline(midTurnEvents);
    expect(turns).toHaveLength(1);
    expect(turns[0].status).toBe('running');
  });

  it('extracts clean ask_user answers and absorbs chained HITL pauses within the same logical turn', () => {
    const events: SessionEventDto[] = [
      { seq: 1, timestamp_ms: 100, event_type: 'turn_start', text: null, payload: { type: 'turn_start', data: { turn: 1 } } },
      { seq: 2, timestamp_ms: 110, event_type: 'user_message', text: 'Deploy service', payload: { type: 'user_message', data: { message_id: 'm-dep', source: { kind: 'user' }, content: [{ kind: 'text', text: 'Deploy service' }] } } },
      { seq: 3, timestamp_ms: 120, event_type: 'tool_call', text: null, payload: { type: 'tool_call', data: { turn: 1, step: 1, call_id: 'c-ask', name: 'ask_user', raw_arguments: '{"question":"Staging or prod?"}' } } },
      { seq: 4, timestamp_ms: 130, event_type: 'tool_result', text: 'Awaiting answer', payload: { type: 'tool_result', data: { turn: 1, step: 1, call_id: 'c-ask', is_error: true, error: { name: 'AwaitingHuman', code: 'AWAITING_HUMAN' }, content: [{ kind: 'text', text: 'Awaiting answer' }] } } },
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
            message_id: 'm-ans',
            source: { kind: 'injected', producer: 'hitl_resolution|answer|c-ask|ask_user' },
            content: [{ kind: 'text', text: "[Human Answer to 'Staging or prod?'] Staging please" }],
          },
        },
      },
      { seq: 8, timestamp_ms: 220, event_type: 'tool_call', text: null, payload: { type: 'tool_call', data: { turn: 2, step: 1, call_id: 'c-deploy', name: 'bash', raw_arguments: '{"command":"./deploy.sh staging"}' } } },
      { seq: 9, timestamp_ms: 230, event_type: 'tool_result', text: 'Approval required', payload: { type: 'tool_result', data: { turn: 2, step: 1, call_id: 'c-deploy', is_error: true, error: { name: 'ApprovalRequired', code: 'APPROVAL_REQUIRED' }, content: [{ kind: 'text', text: 'Approval required' }] } } },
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
            message_id: 'm-deny',
            source: { kind: 'injected', producer: 'hitl_resolution|deny|c-deploy|bash' },
            content: [{ kind: 'text', text: "[HITL Denied] User denied tool 'bash' (call_id=c-deploy): Dry run only. Do not execute it; choose an alternative or ask the user." }],
          },
        },
      },
      { seq: 13, timestamp_ms: 350, event_type: 'assistant_message', text: 'Skipped deploy as requested.', payload: { type: 'assistant_message', data: { turn: 3, step: 1, content: [{ kind: 'text', text: 'Skipped deploy as requested.' }], tool_calls: [], stream: [], interrupted: false } } },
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
