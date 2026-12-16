import React from 'react';
import { act, render } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';

import type { SessionEventDto } from '@agistack/plugin-contracts/generated/SessionEventDto';
import type { SessionSnapshotDto } from '@agistack/plugin-contracts/generated/SessionSnapshotDto';
import type { ToolCardDto } from '@agistack/plugin-contracts/generated/ToolCardDto';
import type {
  ActiveStreamState,
  ResolvingApproval,
} from '../sessionStreamHelpers';
import { IncrementalTimelineAssembler } from './incrementalTimeline';
import { assembleTimeline, type TimelineTurn } from './timelineAssembler';
import { TimelineTurnView } from './TimelineTurnView';

function makeEvent(
  seq: number,
  event_type: string,
  data: Record<string, unknown>,
  timestamp_ms = 1000 + seq * 10,
  text: string | null = null,
): SessionEventDto {
  return {
    seq,
    timestamp_ms,
    event_type,
    text,
    payload: { type: event_type, data } as unknown as SessionEventDto['payload'],
  };
}

function makeCompletedTurnEvents(turn: number, startSeq: number, toolCallId?: string): SessionEventDto[] {
  const out: SessionEventDto[] = [];
  let seq = startSeq;
  out.push(makeEvent(seq++, 'turn_start', { turn }));
  out.push(
    makeEvent(seq++, 'user_message', {
      turn,
      content: [{ kind: 'text', text: `User prompt ${turn}` }],
    }),
  );
  if (toolCallId) {
    out.push(makeEvent(seq++, 'step_start', { turn, step: 1 }));
    out.push(
      makeEvent(seq++, 'assistant_message', {
        turn,
        step: 1,
        content: [{ kind: 'thinking', text: `Thinking for turn ${turn}` }],
        tool_calls: [{ id: toolCallId, name: 'read', arguments: JSON.stringify({ path: `src/f${turn}.ts` }) }],
      }),
    );
    out.push(
      makeEvent(seq++, 'tool_call', {
        turn,
        step: 1,
        call_id: toolCallId,
        name: 'read',
        arguments: JSON.stringify({ path: `src/f${turn}.ts` }),
      }),
    );
    out.push(
      makeEvent(seq++, 'tool_result', {
        turn,
        step: 1,
        call_id: toolCallId,
        tool_name: 'read',
        output: `contents of f${turn}.ts`,
        is_error: false,
      }),
    );
  }
  out.push(
    makeEvent(seq++, 'assistant_message', {
      turn,
      step: toolCallId ? 2 : 1,
      content: [{ kind: 'text', text: `Assistant answer ${turn}` }],
    }),
  );
  out.push(makeEvent(seq++, 'turn_end', { turn, reason: 'completed' }));
  return out;
}

function makeSnapshot(overrides: Partial<SessionSnapshotDto> = {}): SessionSnapshotDto {
  return {
    session_id: 'sess-inc',
    event_count: 0,
    active_surface_count: 0,
    current_turn: 1,
    total_usage: {
      prompt_tokens: 0,
      completion_tokens: 0,
      cached_tokens: 0,
      cache_write_tokens: 0,
    },
    tool_cards: [],
    team_tasks: [],
    pending_inbox_next_turn: 0,
    pending_inbox_next_step: 0,
    pending_hitl_calls: [],
    last_turn_end_reason: null,
    plugin_projections: {},
    ...overrides,
  };
}

function makeCard(callId: string, turn: number, status = 'completed'): ToolCardDto {
  return {
    call_id: callId,
    name: 'read',
    turn,
    step: 1,
    status,
    is_error: false,
    view: { card: 'generic', title: `Read ${callId}`, summary: 'ok' },
  };
}

describe('IncrementalTimelineAssembler', () => {
  it('preserves strict Object.is identity for sealed historical turns across 50 streaming deltas while matching assembleTimeline', () => {
    const assembler = new IncrementalTimelineAssembler();

    const events: SessionEventDto[] = [];
    for (let t = 1; t <= 5; t += 1) {
      events.push(...makeCompletedTurnEvents(t, events.length + 1, `call-t${t}`));
    }
    const baseSeq = events.length + 1;
    events.push(makeEvent(baseSeq, 'turn_start', { turn: 6 }));
    events.push(
      makeEvent(baseSeq + 1, 'user_message', {
        turn: 6,
        content: [{ kind: 'text', text: 'Streaming turn 6' }],
      }),
    );

    const initial = assembler.assemble('sess-stream', events, {
      turn: 6,
      step: 1,
      text: 'Hello',
      thinking: '',
      toolCallDeltas: {},
      active: true,
      startedAtMs: 5000,
    });
    expect(initial).toHaveLength(6);
    expect(assembler.getSealedCount('sess-stream')).toBe(5);
    expect(initial).toEqual(
      assembleTimeline(events, {
        turn: 6,
        step: 1,
        text: 'Hello',
        thinking: '',
        toolCallDeltas: {},
        active: true,
        startedAtMs: 5000,
      }),
    );

    const sealedRefs = initial.slice(0, 5);
    let streamText = 'Hello';
    for (let d = 1; d <= 50; d += 1) {
      streamText += ` tok${d}`;
      const stream: ActiveStreamState = {
        turn: 6,
        step: 1,
        text: streamText,
        thinking: '',
        toolCallDeltas: {},
        active: true,
        startedAtMs: 5000,
      };
      const next = assembler.assemble('sess-stream', events, stream);
      expect(next).toHaveLength(6);
      for (let i = 0; i < 5; i += 1) {
        expect(Object.is(next[i], sealedRefs[i])).toBe(true);
      }
      expect(Object.is(next[5], initial[5])).toBe(false);
      if (d === 1 || d === 25 || d === 50) {
        expect(next).toEqual(assembleTimeline(events, stream));
      }
    }
  });

  it('maintains deep equality across late tool_result, compaction_applied, HITL continuation, and snapshot card changes', () => {
    const assembler = new IncrementalTimelineAssembler();

    // 1. Late tool_result updating an earlier sealed turn
    const turn1 = [
      makeEvent(1, 'turn_start', { turn: 1 }),
      makeEvent(2, 'user_message', { turn: 1, content: [{ kind: 'text', text: 'Run read' }] }),
      makeEvent(3, 'tool_call', {
        turn: 1,
        step: 1,
        call_id: 'late-call',
        name: 'read',
        arguments: JSON.stringify({ path: 'a.ts' }),
      }),
      makeEvent(4, 'tool_result', {
        turn: 1,
        step: 1,
        call_id: 'late-call',
        tool_name: 'read',
        output: 'initial',
        is_error: false,
      }),
      makeEvent(5, 'turn_end', { turn: 1, reason: 'completed' }),
    ];
    const turn2 = makeCompletedTurnEvents(2, 6);
    const snap1 = makeSnapshot({ tool_cards: [makeCard('late-call', 1, 'completed')] });
    const res1 = assembler.assemble('sess-edge', [...turn1, ...turn2], undefined, snap1);
    expect(res1).toEqual(assembleTimeline([...turn1, ...turn2], undefined, snap1));
    expect(assembler.getSealedCount('sess-edge')).toBe(2);

    // Late tool_result appended for 'late-call' must invalidate turn 1 cleanly
    const withLateResult = [
      ...turn1,
      ...turn2,
      makeEvent(20, 'tool_result', {
        turn: 1,
        step: 1,
        call_id: 'late-call',
        tool_name: 'read',
        output: 'updated late result',
        is_error: true,
      }),
    ];
    const resLate = assembler.assemble('sess-edge', withLateResult, undefined, snap1);
    expect(resLate).toEqual(assembleTimeline(withLateResult, undefined, snap1));

    // Snapshot card change for turn 1 invalidates turn 1 and stays deep-equal
    const snapChanged = makeSnapshot({
      tool_cards: [{ ...makeCard('late-call', 1, 'failed'), is_error: true }],
    });
    const resSnap = assembler.assemble('sess-edge', [...turn1, ...turn2], undefined, snapChanged);
    expect(resSnap).toEqual(assembleTimeline([...turn1, ...turn2], undefined, snapChanged));

    // Compaction event triggers full rebuild matching stateless assembleTimeline
    const withCompaction = [
      ...turn1,
      ...turn2,
      makeEvent(25, 'compaction_applied', { turn: 2, shadowed_tokens: 4096 }),
    ];
    const resComp = assembler.assemble('sess-edge', withCompaction, undefined, snap1);
    expect(resComp).toEqual(assembleTimeline(withCompaction, undefined, snap1));

    // 2. HITL awaiting_human -> resolving -> hitl_continuation -> completed
    const hitlPaused = [
      makeEvent(1, 'turn_start', { turn: 1 }),
      makeEvent(2, 'user_message', { turn: 1, content: [{ kind: 'text', text: 'Deploy' }] }),
      makeEvent(3, 'tool_call', {
        turn: 1,
        step: 1,
        call_id: 'hitl-1',
        name: 'bash',
        arguments: JSON.stringify({ command: 'deploy' }),
      }),
      makeEvent(4, 'turn_end', { turn: 1, reason: 'awaiting_human' }),
    ];
    const hitlSnap = makeSnapshot({
      last_turn_end_reason: 'awaiting_human',
      pending_hitl_calls: ['hitl-1'],
    });
    const resolving: Record<string, ResolvingApproval> = {
      'hitl-1': {
        callId: 'hitl-1',
        toolName: 'bash',
        decision: 'approve_once',
        startedAtMs: 2000,
      },
    };
    const pausedOut = assembler.assemble('sess-hitl', hitlPaused, undefined, hitlSnap, undefined, resolving);
    expect(pausedOut).toEqual(assembleTimeline(hitlPaused, undefined, hitlSnap, undefined, resolving));
    expect(assembler.getSealedCount('sess-hitl')).toBe(0);

    const hitlResumed = [
      ...hitlPaused,
      makeEvent(5, 'turn_start', { turn: 2, hitl_continuation: true }),
      makeEvent(6, 'user_message', {
        turn: 2,
        source: { kind: 'hitl', call_id: 'hitl-1', tool_name: 'bash', decision: 'approve_once' },
        content: [{ kind: 'text', text: '[HITL Approved Once]' }],
      }),
      makeEvent(7, 'tool_result', {
        turn: 2,
        step: 1,
        call_id: 'hitl-1',
        tool_name: 'bash',
        output: 'deployed ok',
        is_error: false,
      }),
      makeEvent(8, 'assistant_message', {
        turn: 2,
        step: 2,
        content: [{ kind: 'text', text: 'Deployment finished.' }],
      }),
      makeEvent(9, 'turn_end', { turn: 2, reason: 'completed' }),
    ];
    const resumedOut = assembler.assemble('sess-hitl', hitlResumed);
    expect(resumedOut).toEqual(assembleTimeline(hitlResumed));
    expect(resumedOut).toHaveLength(1);
    expect(assembler.getSealedCount('sess-hitl')).toBe(1);
  });

  it('reuses sealed suffix turn references on backward pagination prepend and respects LRU eviction', () => {
    const assembler = new IncrementalTimelineAssembler(2);

    const olderTurn1 = makeCompletedTurnEvents(1, 1, 'c1');
    const olderTurn2 = makeCompletedTurnEvents(2, 20, 'c2');
    const recentTurn3 = makeCompletedTurnEvents(3, 40, 'c3');
    const recentTurn4 = makeCompletedTurnEvents(4, 60, 'c4');

    const initialEvents = [...recentTurn3, ...recentTurn4];
    const initialTurns = assembler.assemble('sess-page', initialEvents);
    expect(initialTurns).toHaveLength(2);
    expect(assembler.getSealedCount('sess-page')).toBe(2);

    const prependedEvents = [...olderTurn1, ...olderTurn2, ...initialEvents];
    const mergedTurns = assembler.assemble('sess-page', prependedEvents);
    expect(mergedTurns).toHaveLength(4);
    expect(mergedTurns).toEqual(assembleTimeline(prependedEvents));
    // Existing sealed suffix turns (turns 3 and 4) keep strict Object.is identity!
    expect(Object.is(mergedTurns[2], initialTurns[0])).toBe(true);
    expect(Object.is(mergedTurns[3], initialTurns[1])).toBe(true);

    // LRU cap of 2 evicts least-recently-used session
    assembler.assemble('sess-b', makeCompletedTurnEvents(1, 1));
    assembler.assemble('sess-c', makeCompletedTurnEvents(1, 1));
    expect(assembler.getCacheSize()).toBe(2);
    expect(assembler.getSealedCount('sess-page')).toBe(0);
    assembler.invalidateSession('sess-b');
    expect(assembler.getCacheSize()).toBe(1);
    assembler.clear();
    expect(assembler.getCacheSize()).toBe(0);
  });

  it('prevents re-rendering completed TimelineTurnView instances during streaming deltas on a newer turn', () => {
    const assembler = new IncrementalTimelineAssembler();
    const turn1Events = makeCompletedTurnEvents(1, 1);
    const events: SessionEventDto[] = [
      ...turn1Events,
      makeEvent(20, 'turn_start', { turn: 2 }),
      makeEvent(21, 'user_message', {
        turn: 2,
        content: [{ kind: 'text', text: 'Stream me' }],
      }),
    ];

    const renderCounts = new Map<number, number>();
    const onOpenFile = vi.fn();
    const onOpenChanges = vi.fn();
    const onFork = vi.fn();
    const onRetry = vi.fn();
    const onEditPrompt = vi.fn();
    const emptyAttachments = new Map();

    const TrackedTurn = React.memo(function TrackedTurn({
      turn,
      isLatestTurn,
    }: {
      turn: TimelineTurn;
      isLatestTurn: boolean;
    }) {
      renderCounts.set(turn.turn, (renderCounts.get(turn.turn) ?? 0) + 1);
      return (
        <TimelineTurnView
          turn={turn}
          isLatestTurn={isLatestTurn}
          attachmentMetaById={emptyAttachments}
          onOpenFile={onOpenFile}
          onOpenChanges={onOpenChanges}
          onFork={onFork}
          onRetry={onRetry}
          onEditPrompt={onEditPrompt}
        />
      );
    });

    function Harness({ streamText }: { streamText: string }) {
      const turns = assembler.assemble('sess-memo', events, {
        turn: 2,
        step: 1,
        text: streamText,
        thinking: '',
        toolCallDeltas: {},
        active: true,
        startedAtMs: 3000,
      });
      return (
        <div>
          {turns.map((turn, idx) => (
            <TrackedTurn key={turn.turn} turn={turn} isLatestTurn={idx === turns.length - 1} />
          ))}
        </div>
      );
    }

    const { rerender } = render(<Harness streamText="chunk-0" />);
    expect(renderCounts.get(1)).toBe(1);
    expect(renderCounts.get(2)).toBe(1);

    for (let i = 1; i <= 10; i += 1) {
      act(() => {
        rerender(<Harness streamText={`chunk-${i}`} />);
      });
    }

    // Historical completed turn 1 never re-rendered across 10 streaming updates!
    expect(renderCounts.get(1)).toBe(1);
    expect(renderCounts.get(2)).toBe(11);
  });
});
