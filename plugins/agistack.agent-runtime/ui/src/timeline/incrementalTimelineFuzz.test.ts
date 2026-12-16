import { describe, expect, it } from 'vitest';

import type { SessionEventDto } from '@agistack/plugin-contracts/generated/SessionEventDto';
import type { SessionSnapshotDto } from '@agistack/plugin-contracts/generated/SessionSnapshotDto';
import type { ToolCardDto } from '@agistack/plugin-contracts/generated/ToolCardDto';
import type {
  ActiveStreamState,
  PendingUserInput,
  ResolvingApproval,
} from '../sessionStreamHelpers';
import { IncrementalTimelineAssembler } from './incrementalTimeline';
import { assembleTimeline, type TimelineTurn } from './timelineAssembler';

// Seeded differential fuzz: IncrementalTimelineAssembler vs stateless
// assembleTimeline over pagination, live append with overlays, session churn,
// and destructive steps (tail shrink, seq replacement, mid removal, empty,
// regrow). Generator adapted from the Gate 2 Challenger 1 probe.

function rng(seed: number): () => number {
  let a = seed >>> 0;
  return () => {
    a = (a + 0x6d2b79f5) >>> 0;
    let t = a;
    t = Math.imul(t ^ (t >>> 15), t | 1);
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

function ev(seq: number, type: string, data: Record<string, unknown>, text: string | null = null): SessionEventDto {
  return {
    seq,
    timestamp_ms: 1000 + seq * 10,
    event_type: type,
    text,
    payload: { type, data } as unknown as SessionEventDto['payload'],
  };
}

interface CallRef {
  id: string;
  turn: number;
}

interface Generated {
  events: SessionEventDto[];
  callIds: CallRef[];
}

function generate(r: () => number, target: number, compaction: boolean): Generated {
  const pick = <T,>(xs: readonly T[]): T => xs[Math.floor(r() * xs.length)];
  const events: SessionEventDto[] = [];
  const callIds: CallRef[] = [];
  let seq = 1;
  let turn = 0;
  let msg = 0;
  const push = (type: string, data: Record<string, unknown>, text: string | null = null) => {
    events.push(ev(seq++, type, data, text));
  };
  const text = (t: string) => [{ kind: 'text', text: t }];
  while (events.length < target) {
    const kind = r();
    if (kind < 0.55) {
      turn += 1;
      push('turn_start', { turn });
      push('user_message', { turn, message_id: `u-${++msg}`, source: { kind: 'user' }, content: text(`prompt ${turn}`) });
      const steps = Math.floor(r() * 3);
      for (let s = 1; s <= steps; s += 1) {
        const cid = `c-${turn}-${s}`;
        callIds.push({ id: cid, turn });
        push('step_start', { turn, step: s });
        push('assistant_message', {
          turn,
          step: s,
          content: [{ kind: 'thinking', text: `think ${turn}.${s}` }],
          tool_calls: [{ id: cid, name: pick(['read', 'bash', 'grep']), arguments: '{}' }],
        });
        push('tool_call', { turn, step: s, call_id: cid, name: pick(['read', 'bash']), arguments: '{}' });
        if (r() < 0.2) push('tool_ptc_dispatch', { turn, step: s, parent_call_id: cid, sub_call_id: `sub-${cid}`, name: 'read' });
        if (r() < 0.9) push('tool_result', { turn, step: s, call_id: cid, tool_name: 'read', is_error: r() < 0.1, content: text(`out ${cid}`) });
        if (r() < 0.15) {
          push('inbox_spliced', { turn, target: 'next_step', inserted: [{ message_id: `q-${msg + 1}`, content: text(`steer ${turn}`) }] });
          if (r() < 0.6) push('user_message', { turn, message_id: `q-${++msg}`, source: { kind: 'user' }, content: text(`steer ${turn}`) });
        }
      }
      if (r() < 0.2) push('custom_node', { turn, node_kind: pick(['chart', 'custom']), payload: { v: seq } });
      if (r() < 0.1) push('system_message', { turn }, `sys ${turn}`);
      push('assistant_message', { turn, step: steps + 1, content: text(`answer ${turn}`) });
      push('turn_end', { turn, reason: pick(['completed', 'completed', 'error', 'aborted']) });
    } else if (kind < 0.65) {
      turn += 1;
      const hid = `h-${turn}`;
      callIds.push({ id: hid, turn });
      push('turn_start', { turn });
      push('user_message', { turn, message_id: `u-${++msg}`, source: { kind: 'user' }, content: text(`deploy ${turn}`) });
      push('tool_call', { turn, step: 1, call_id: hid, name: 'bash', arguments: '{}' });
      push('turn_end', { turn, reason: 'awaiting_human' });
      if (r() < 0.8) {
        turn += 1;
        push('turn_start', { turn, hitl_continuation: true });
        push('user_message', { turn, source: { kind: 'injected', producer: `hitl_resolution|approve_once|${hid}|bash` }, content: text('ok') });
        push('tool_result', { turn, step: 1, call_id: hid, tool_name: 'bash', is_error: false, content: text('done') });
        push('assistant_message', { turn, step: 2, content: text(`deployed ${turn}`) });
        push('turn_end', { turn, reason: 'completed' });
      }
    } else if (kind < 0.72) {
      push('user_message', { message_id: `u-${++msg}`, source: { kind: 'user' }, content: text(`bare ${seq}`) });
      push('assistant_message', { content: text(`bare answer ${seq}`) });
    } else if (kind < 0.82 && callIds.length > 0) {
      // Late tool_result for an older call: the cross-range effect at stake in C1-F1.
      const c = pick(callIds);
      push('tool_result', { turn: c.turn, step: 1, call_id: c.id, tool_name: 'read', is_error: r() < 0.5, content: text(`late ${seq}`) });
    } else if (kind < 0.86 && compaction) {
      push('compaction_applied', { turn, shadowed_tokens: 4096 });
    } else if (kind < 0.93) {
      push('custom_node', { turn, node_kind: 'loose', text: 'loose node' });
    } else {
      push('user_message', { turn, source: { kind: 'injected', producer: 'memory' }, content: text(`ctx ${seq}`) });
    }
  }
  return { events, callIds };
}

function snapshotFor(r: () => number, callIds: readonly CallRef[], upto: number): SessionSnapshotDto {
  const cards: ToolCardDto[] = [];
  for (const c of callIds) {
    if (r() < 0.3) {
      cards.push({
        call_id: c.id,
        name: 'read',
        turn: c.turn,
        step: 1,
        status: r() < 0.8 ? 'succeeded' : 'failed',
        is_error: false,
        view: { card: 'generic', title: `T ${c.id}`, summary: 'ok' },
      } as ToolCardDto);
    }
  }
  return {
    session_id: 's',
    event_count: upto,
    active_surface_count: 0,
    current_turn: 1,
    total_usage: { prompt_tokens: 0, completion_tokens: 0, cached_tokens: 0, cache_write_tokens: 0 },
    tool_cards: cards,
    team_tasks: [],
    pending_inbox_next_turn: 0,
    pending_inbox_next_step: 0,
    pending_hitl_calls: [],
    last_turn_end_reason: 'completed',
    plugin_projections: {},
  };
}

// Deep diff with toEqual semantics (undefined property == missing property).
function firstDiff(a: unknown, b: unknown, path: string): string {
  if (Object.is(a, b)) return '';
  if (typeof a !== typeof b || a === null || b === null || typeof a !== 'object') {
    return `${path}: got=${JSON.stringify(a)?.slice(0, 160)} want=${JSON.stringify(b)?.slice(0, 160)}`;
  }
  if (Array.isArray(a) !== Array.isArray(b)) return `${path}: array mismatch`;
  if (Array.isArray(a) && Array.isArray(b) && a.length !== b.length) {
    return `${path}.length got=${a.length} want=${b.length}`;
  }
  const keys = new Set([...Object.keys(a as object), ...Object.keys(b as object)]);
  for (const k of keys) {
    const d = firstDiff((a as Record<string, unknown>)[k], (b as Record<string, unknown>)[k], `${path}.${k}`);
    if (d) return d;
  }
  return '';
}

interface Failure {
  seed: number;
  step: string;
  detail: string;
}

function runSeed(seed: number, compaction: boolean): { failure: Failure | null; destructive: number } {
  const r = rng(seed * 7919 + 13);
  const gen = generate(r, 260, compaction);
  const all = gen.events;
  const asm = new IncrementalTimelineAssembler(3);
  let destructive = 0;

  const check = (
    step: string,
    sid: string,
    events: readonly SessionEventDto[],
    streaming?: ActiveStreamState,
    snapshot?: SessionSnapshotDto,
    pending?: PendingUserInput[],
    resolving?: Record<string, ResolvingApproval>,
  ): Failure | null => {
    const got: TimelineTurn[] = asm.assemble(sid, events, streaming, snapshot, pending, resolving);
    const want = assembleTimeline(events, streaming, snapshot, pending, resolving);
    const d = firstDiff(got, want, 'turns');
    return d ? { seed, step, detail: d } : null;
  };

  const historyLen = 200;
  const history = all.slice(0, historyLen);
  let start = Math.max(0, history.length - 80);
  let f = check('page-latest', 'A', history.slice(start));
  if (f) return { failure: f, destructive };
  while (start > 0) {
    start = Math.max(0, start - 80);
    f = check(`page-prepend-${start}`, 'A', history.slice(start));
    if (f) return { failure: f, destructive };
  }

  let cur = history.slice();
  let next = historyLen;
  for (let step = 0; step < 90; step += 1) {
    const roll = r();
    let label: string;
    if (roll < 0.1 && cur.length > 4) {
      // Tail shrink to a random shorter prefix.
      cur = cur.slice(0, 1 + Math.floor(r() * (cur.length - 1)));
      next = cur.length > 0 ? all.findIndex((e) => e.seq > cur[cur.length - 1].seq) : 0;
      if (next < 0) next = all.length;
      label = `shrink-${step}`;
      destructive += 1;
    } else if (roll < 0.17 && cur.length > 2) {
      // Same-length seq replacement at a random index.
      const idx = Math.floor(r() * cur.length);
      const old = cur[idx];
      cur = cur.map((e, i) => (i === idx ? ev(old.seq, 'system_message', { turn: 0 }, `repl ${old.seq}`) : e));
      label = `replace-${step}-seq${old.seq}`;
      destructive += 1;
    } else if (roll < 0.22 && cur.length > 3) {
      // Mid removal of one event.
      const idx = 1 + Math.floor(r() * (cur.length - 2));
      cur = [...cur.slice(0, idx), ...cur.slice(idx + 1)];
      label = `remove-${step}`;
      destructive += 1;
    } else if (next < all.length) {
      cur = [...cur, all[next]];
      next += 1;
      label = `append-${step}`;
    } else {
      label = `overlay-${step}`;
    }
    const lastTurn = gen.callIds.length > 0 ? gen.callIds[gen.callIds.length - 1].turn : 1;
    let streaming: ActiveStreamState | undefined;
    const sRoll = r();
    if (sRoll < 0.3) {
      streaming = { turn: lastTurn, step: 1, text: `x${step}`, thinking: '', toolCallDeltas: {}, active: true, startedAtMs: 4242 };
    } else if (sRoll < 0.38) {
      streaming = { turn: lastTurn, step: 1, text: 'partial', thinking: '', toolCallDeltas: {}, active: false, interrupted: true, startedAtMs: 4242 };
    }
    const snapshot = r() < 0.4 ? snapshotFor(r, gen.callIds, cur.length) : undefined;
    const pending: PendingUserInput[] | undefined =
      r() < 0.1 ? [{ id: `p-${step}`, text: 'queued', placement: 'turn', attachmentIds: [], createdAtMs: 5 }] : undefined;
    let resolving: Record<string, ResolvingApproval> | undefined;
    if (r() < 0.1 && gen.callIds.length > 0) {
      const c = gen.callIds[Math.floor(r() * gen.callIds.length)];
      resolving = { [c.id]: { callId: c.id, toolName: 'bash', decision: 'approve_once', startedAtMs: 1 } };
    }
    f = check(label, 'A', cur, streaming, snapshot, pending, resolving);
    if (f) return { failure: f, destructive };
    if (r() < 0.1) {
      f = check(`B-${step}`, 'B', all.slice(0, 30 + (step % 40)));
      if (f) return { failure: f, destructive };
    }
  }

  for (const [label, events] of [
    ['final-shrink', cur.slice(0, Math.floor(cur.length / 2))],
    ['final-empty', []],
    ['final-regrow', all],
  ] as const) {
    destructive += 1;
    f = check(label, 'A', events);
    if (f) return { failure: f, destructive };
  }
  return { failure: null, destructive };
}

describe('IncrementalTimelineAssembler seeded differential fuzz (incl. shrink)', () => {
  for (const [name, seeds, compaction] of [
    ['no compaction', [1, 2, 3, 4, 5, 6], false],
    ['with compaction', [101, 102, 103, 104, 105, 106], true],
  ] as const) {
    it(`matches assembleTimeline exactly: ${name}`, { timeout: 120000 }, () => {
      const failures: Failure[] = [];
      let destructiveSteps = 0;
      for (const seed of seeds) {
        const { failure, destructive } = runSeed(seed, compaction);
        destructiveSteps += destructive;
        if (failure) failures.push(failure);
      }
      expect(failures).toEqual([]);
      expect(destructiveSteps).toBeGreaterThan(seeds.length * 3);
    });
  }
});
