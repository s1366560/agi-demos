import { describe, expect, it } from 'vitest';

import type { SessionEventDto } from '@agistack/plugin-contracts/generated/SessionEventDto';
import { IncrementalTimelineAssembler } from './incrementalTimeline';
import { previousEventsPreserved } from './incrementalTimelineHelpers';
import { assembleTimeline } from './timelineAssembler';

function ev(seq: number, type: string, data: Record<string, unknown>): SessionEventDto {
  return {
    seq,
    timestamp_ms: 1000 + seq * 10,
    event_type: type,
    text: null,
    payload: { type, data } as unknown as SessionEventDto['payload'],
  };
}

it('removes discarded guidance from sealed turns, replay and older pages without hiding other inputs', () => {
  const before = [
    ev(1, 'turn_start', { turn: 1 }),
    ev(2, 'user_message', { turn: 1, content: [{ kind: 'text', text: 'keep prompt' }] }),
    ev(3, 'inbox_spliced', { turn: 1, target: 'next_step', inserted: [
      { message_id: 'op-old', content: [{ kind: 'text', text: 'abandoned guidance' }] },
      { message_id: 'op-other', content: [{ kind: 'text', text: 'keep guidance' }] },
    ] }),
    ev(4, 'turn_end', { turn: 1, reason: 'awaiting_human' }),
    ...completedTurn(2, 5, 'c2'),
  ];
  const events = [...before, ev(11, 'plugin_custom', {
    plugin_id: 'agistack.agent-runtime', event_type: 'supervisor.steering_discarded.v1',
    payload: { message: 'op-old' },
  })];
  const assembler = new IncrementalTimelineAssembler();
  expect(JSON.stringify(assembler.assemble('s1', before))).toContain('abandoned guidance');
  const replayed = assembleTimeline(events);
  expect(JSON.stringify(replayed)).not.toContain('abandoned guidance');
  expect(JSON.stringify(replayed)).toContain('keep guidance');
  expect(JSON.stringify(replayed)).toContain('keep prompt');
  expect(assembler.assemble('s1', events)).toEqual(replayed);
  assembler.assemble('s2', events.slice(4));
  expect(assembler.assemble('s2', events)).toEqual(replayed);
});

function completedTurn(turn: number, s: number, callId: string): SessionEventDto[] {
  return [
    ev(s, 'turn_start', { turn }),
    ev(s + 1, 'user_message', { turn, content: [{ kind: 'text', text: `p${turn}` }] }),
    ev(s + 2, 'tool_call', { turn, step: 1, call_id: callId, name: 'read', arguments: '{}' }),
    ev(s + 3, 'tool_result', {
      turn,
      step: 1,
      call_id: callId,
      tool_name: 'read',
      is_error: false,
      content: [{ kind: 'text', text: 'ok' }],
    }),
    ev(s + 4, 'assistant_message', { turn, step: 2, content: [{ kind: 'text', text: `a${turn}` }] }),
    ev(s + 5, 'turn_end', { turn, reason: 'completed' }),
  ];
}

function lateFailure(seq: number): SessionEventDto {
  return ev(seq, 'tool_result', {
    turn: 1,
    step: 1,
    call_id: 'c1',
    tool_name: 'read',
    is_error: true,
    content: [{ kind: 'text', text: 'late failure' }],
  });
}

function firstToolStatus(turns: ReturnType<typeof assembleTimeline>): string | undefined {
  const item = turns[0]?.items[0] as { tools?: { status: string }[] } | undefined;
  return item?.tools?.[0]?.status;
}

describe('IncrementalTimelineAssembler shrink / seq replacement parity (C1-F1)', () => {
  const t1 = completedTurn(1, 1, 'c1');
  const t2 = completedTurn(2, 7, 'c2');
  const t3 = completedTurn(3, 14, 'c3');
  const full = [...t1, ...t2, lateFailure(13), ...t3];

  it('F1: tail shrink removing a late tool_result rebuilds the affected sealed turn', () => {
    const asm = new IncrementalTimelineAssembler();
    const a = asm.assemble('s', full);
    expect(a).toEqual(assembleTimeline(full));
    expect(firstToolStatus(a)).toBe('failed');

    const shrunk = full.slice(0, 12);
    const b = asm.assemble('s', shrunk);
    const want = assembleTimeline(shrunk);
    expect(b).toEqual(want);
    expect(firstToolStatus(b)).toBe('succeeded');
    expect(Object.is(a[0], b[0])).toBe(false);
  });

  it('F1b: same-length seq replacement of the late event rebuilds the affected sealed turn', () => {
    const asm = new IncrementalTimelineAssembler();
    expect(asm.assemble('s', full)).toEqual(assembleTimeline(full));
    const replaced = [...t1, ...t2, ev(13, 'system_message', { turn: 2 }), ...t3];
    const got = asm.assemble('s', replaced);
    expect(got).toEqual(assembleTimeline(replaced));
    expect(firstToolStatus(got)).toBe('succeeded');
  });

  it('control: fresh assembler on the shrunk events matches', () => {
    const shrunk = [...t1, ...t2];
    expect(new IncrementalTimelineAssembler().assemble('s', shrunk)).toEqual(
      assembleTimeline(shrunk),
    );
  });

  it('keeps Object.is reuse of sealed turns on plain append (fast path preserved)', () => {
    const asm = new IncrementalTimelineAssembler();
    const base = [...t1, ...t2];
    const first = asm.assemble('s', base);
    const appended = [...base, ...t3];
    const second = asm.assemble('s', appended);
    expect(second).toEqual(assembleTimeline(appended));
    expect(Object.is(first[0], second[0])).toBe(true);
    // Fresh object identities with identical payload references still reuse.
    const cloned = appended.map((e) => ({ ...e }));
    const third = asm.assemble('s', cloned);
    expect(third).toEqual(assembleTimeline(cloned));
    expect(Object.is(second[0], third[0])).toBe(true);
  });
});

describe('IncrementalTimelineAssembler lookahead / prepend parity (found by seeded fuzz)', () => {
  function assertStepwiseParity(steps: readonly SessionEventDto[][]): void {
    const asm = new IncrementalTimelineAssembler();
    for (const events of steps) {
      expect(asm.assemble('s', events)).toEqual(assembleTimeline(events));
    }
  }

  it('does not seal a turn closed by a turn_start whose HITL-continuation peek is undecided', () => {
    const events = [
      { ...ev(1, 'system_message', { turn: 0 }), text: 'sys 1' },
      ev(2, 'user_message', { turn: 1, message_id: 'u-1', source: { kind: 'user' }, content: [{ kind: 'text', text: 'deploy' }] }),
      { ...ev(3, 'system_message', { turn: 0 }), text: 'sys 3' },
      ev(4, 'turn_end', { turn: 1, reason: 'awaiting_human' }),
      ev(5, 'turn_start', { turn: 2, hitl_continuation: true }),
      ev(6, 'user_message', {
        turn: 2,
        source: { kind: 'injected', producer: 'hitl_resolution|approve_once|h-1|bash' },
        content: [{ kind: 'text', text: 'ok' }],
      }),
    ];
    assertStepwiseParity([events.slice(0, 4), events.slice(0, 5), events]);
  });

  it('does not seal a turn closed by an inbox_spliced whose upcoming user_message window is open', () => {
    const events = [
      ev(1, 'user_message', { message_id: 'u-1', source: { kind: 'user' }, content: [{ kind: 'text', text: 'p1' }] }),
      ev(2, 'tool_call', { step: 1, call_id: 'c1', name: 'bash', arguments: '{}' }),
      ev(3, 'inbox_spliced', {
        turn: 5,
        target: 'next_step',
        inserted: [{ message_id: 'q-1', content: [{ kind: 'text', text: 'steer' }] }],
      }),
      ev(4, 'user_message', { turn: 5, message_id: 'q-1', source: { kind: 'user' }, content: [{ kind: 'text', text: 'steer' }] }),
    ];
    assertStepwiseParity([events.slice(0, 3), events]);
  });

  it('rebuilds on prepend when a suffix event still targets a prefix tool call', () => {
    const t1 = completedTurn(1, 1, 'c1');
    const t2 = completedTurn(2, 7, 'c2');
    const t3 = completedTurn(3, 14, 'c3');
    const all = [...t1, ...t2, lateFailure(13), ...t3];
    const asm = new IncrementalTimelineAssembler();
    const latest = all.slice(6);
    expect(asm.assemble('s', latest)).toEqual(assembleTimeline(latest));
    const merged = asm.assemble('s', all);
    expect(merged).toEqual(assembleTimeline(all));
    expect(firstToolStatus(merged)).toBe('failed');
  });

  it('G3-F1: does not falsely reuse a user_message-opened turn on prepend when data.turn matches inferredTurnNum + 1', () => {
    const newerPage: SessionEventDto[] = [
      ev(100, 'turn_start', { turn: 1 }),
      ev(101, 'user_message', {
        turn: 1,
        source: { kind: 'user' },
        content: [{ kind: 'text', text: 'first' }],
      }),
      ev(102, 'assistant_message', {
        turn: 1,
        step: 1,
        content: [{ kind: 'text', text: 'reply 1' }],
      }),
      ev(103, 'turn_end', { turn: 1, reason: 'completed' }),
      // Turn 2 opens directly with user_message (no turn_start) and data.turn === inferredTurnNum + 1 (2)
      ev(110, 'user_message', {
        turn: 2,
        source: { kind: 'user' },
        content: [{ kind: 'text', text: 'second' }],
      }),
      ev(111, 'assistant_message', {
        turn: 2,
        step: 1,
        content: [{ kind: 'text', text: 'reply 2' }],
      }),
      ev(112, 'turn_end', { turn: 2, reason: 'completed' }),
    ];

    const olderPage: SessionEventDto[] = [
      ev(50, 'turn_start', { turn: 5 }),
      ev(51, 'user_message', {
        turn: 5,
        source: { kind: 'user' },
        content: [{ kind: 'text', text: 'older' }],
      }),
      ev(52, 'assistant_message', {
        turn: 5,
        step: 1,
        content: [{ kind: 'text', text: 'older reply' }],
      }),
      ev(53, 'turn_end', { turn: 5, reason: 'completed' }),
    ];

    const asm = new IncrementalTimelineAssembler();
    expect(asm.assemble('s1', newerPage)).toEqual(assembleTimeline(newerPage));

    const combined = [...olderPage, ...newerPage];
    const incremental = asm.assemble('s1', combined);
    const stateless = assembleTimeline(combined);
    expect(incremental).toEqual(stateless);
    expect(incremental.map((t) => t.turn)).toEqual([5, 1, 6, 2]);
  });
});

describe('previousEventsPreserved', () => {
  const base = completedTurn(1, 10, 'c1');

  it('accepts null/empty/identical/append/prepend windows', () => {
    expect(previousEventsPreserved(null, base)).toBe(true);
    expect(previousEventsPreserved([], base)).toBe(true);
    expect(previousEventsPreserved(base, base)).toBe(true);
    expect(previousEventsPreserved(base, [...base, ev(16, 'system_message', {})])).toBe(true);
    expect(previousEventsPreserved(base, [ev(1, 'system_message', {}), ...base])).toBe(true);
  });

  it('rejects shrink, replacement, and mid removal', () => {
    expect(previousEventsPreserved(base, base.slice(0, 5))).toBe(false);
    const replaced = [...base.slice(0, 5), ev(15, 'system_message', {})];
    expect(previousEventsPreserved(base, replaced)).toBe(false);
    const midRemoved = [...base.slice(0, 2), ...base.slice(3), ev(16, 'system_message', {})];
    expect(previousEventsPreserved(base, midRemoved)).toBe(false);
    expect(previousEventsPreserved(base, completedTurn(1, 100, 'c1'))).toBe(false);
  });
});
