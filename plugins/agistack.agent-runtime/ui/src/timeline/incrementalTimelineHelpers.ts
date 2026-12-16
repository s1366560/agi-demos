import type { SessionEventDto } from '@agistack/plugin-contracts/generated/SessionEventDto';
import type { SessionSnapshotDto } from '@agistack/plugin-contracts/generated/SessionSnapshotDto';
import type { ToolCardDto } from '@agistack/plugin-contracts/generated/ToolCardDto';
import type { ResolvingApproval } from '../sessionStreamHelpers';

import { applyTimelineEvent } from './timelineAssembler';
import {
  extractUserContent,
  parseHitlResolution,
  type TimelineTurn,
} from './timelineExtractors';
import {
  unwrapPayloadData,
  type TimelineBuilderState,
} from './timelineTurnBuilder';

export interface SealedTurnEntry {
  readonly turn: TimelineTurn;
  readonly startIdx: number;
  readonly endIdx: number;
  readonly eventRefs: readonly SessionEventDto[];
  readonly eventSeqs: readonly number[];
  readonly turnNums: ReadonlySet<number>;
  readonly absorbedTurnNums: ReadonlySet<number>;
  readonly hasExplicitTurnNum: boolean;
  readonly explicitlyClosedByTurnEnd: boolean;
  readonly closingEventRef: SessionEventDto | null;
  readonly toolCallIds: ReadonlySet<string>;
  readonly attachedCardIds: ReadonlySet<string>;
  readonly resolvedCallIds: ReadonlySet<string>;
  readonly committedMessageIds: ReadonlySet<string>;
  readonly uncommittedInboxMessageIds: ReadonlySet<string>;
  readonly stepStartEntries: ReadonlyArray<readonly [string, number]>;
  readonly snapshotCardSignature: string;
  readonly inferredTurnNumAfter: number;
}

export interface TurnRangeRecord {
  turn: TimelineTurn;
  startIdx: number;
  endIdx: number;
  explicitlyClosed: boolean;
  closingEventRef: SessionEventDto | null;
  inferredAfter: number;
  absorbedNums: Set<number>;
  hasExplicitTurnNum: boolean;
}

export function isTerminalStatus(status: TimelineTurn['status']): boolean {
  return status === 'completed' || status === 'stopped' || status === 'failed';
}

export function buildCardMap(snapshot?: SessionSnapshotDto): Map<string, ToolCardDto> {
  const map = new Map<string, ToolCardDto>();
  if (snapshot) {
    for (const card of snapshot.tool_cards) {
      map.set(card.call_id, card);
    }
  }
  return map;
}

export function buildPendingHitlSet(snapshot?: SessionSnapshotDto): Set<string> {
  return new Set(snapshot?.pending_hitl_calls ?? []);
}

function encodeCardPart(card: ToolCardDto, isPendingHitl: boolean): string {
  return `${card.call_id}:${card.turn}:${card.step}:${card.status}:${card.is_error ? 1 : 0}:${isPendingHitl ? 1 : 0}:${JSON.stringify(card.view)}`;
}

export function computeTurnSnapshotSignature(
  toolCallIds: ReadonlySet<string>,
  turnNums: ReadonlySet<number>,
  cardByCallId: ReadonlyMap<string, ToolCardDto>,
  pendingHitlSet: ReadonlySet<string>,
  snapshot?: SessionSnapshotDto,
): string {
  if (!snapshot) return '';
  const parts: string[] = [];
  for (const cid of toolCallIds) {
    const card = cardByCallId.get(cid);
    const pending = pendingHitlSet.has(cid);
    if (card) {
      parts.push(`c:${encodeCardPart(card, pending)}`);
    } else if (pending) {
      parts.push(`h:${cid}`);
    }
  }
  for (const card of snapshot.tool_cards) {
    if (!toolCallIds.has(card.call_id) && turnNums.has(card.turn)) {
      parts.push(`x:${encodeCardPart(card, pendingHitlSet.has(card.call_id))}`);
    }
  }
  return parts.join('|');
}

export function hasEphemeralItems(turn: TimelineTurn): boolean {
  if (turn.userMessages.some((u) => Boolean(u.pending))) return true;
  for (const item of turn.items) {
    if (item.kind === 'assistant_reply' && item.streaming) return true;
    if (item.kind === 'hitl_resolution' && item.pending) return true;
    if (item.kind === 'steering' && item.pending) return true;
    if (item.kind === 'process_group') {
      if (item.running) return true;
      if (item.reasoning.some((r) => r.streaming)) return true;
      if (
        item.tools.some(
          (t) =>
            t.status === 'running' || t.status === 'preparing' || t.status === 'awaiting_human',
        )
      ) {
        return true;
      }
    }
  }
  return false;
}

export function hasOpenInboxLookahead(
  events: readonly SessionEventDto[],
  startIdx: number,
  endIdx: number,
): boolean {
  for (let idx = startIdx; idx < endIdx; idx += 1) {
    if (events[idx].event_type !== 'inbox_spliced') continue;
    const data = unwrapPayloadData(events[idx]);
    if (data.target === 'next_turn') continue;
    if (idx + 8 <= endIdx) continue;
    let sawTurnEnd = false;
    for (let j = idx + 1; j < endIdx; j += 1) {
      if (events[j].event_type === 'turn_end') {
        sawTurnEnd = true;
        break;
      }
    }
    if (!sawTurnEnd) return true;
  }
  return false;
}

/**
 * A turn closed (non-explicitly) by the event that opened the next turn is only
 * final once that closing event's own lookahead is decided by later events:
 * - `turn_start`: HITL-continuation peek (mirrors
 *   `peekTurnOpensWithHitlResolution`); a following HITL resolution could
 *   still re-open (absorb into) the closed turn.
 * - `inbox_spliced`: the 8-event upcoming-`user_message` match window; a
 *   matching user message would suppress the steering turn entirely.
 * While undecided the closed turn must not be sealed.
 */
export function hasUndecidedClosingLookahead(
  events: readonly SessionEventDto[],
  range: Pick<TurnRangeRecord, 'explicitlyClosed' | 'closingEventRef' | 'endIdx'>,
): boolean {
  if (range.explicitlyClosed || !range.closingEventRef) return false;
  const closingType = range.closingEventRef.event_type;
  if (closingType === 'inbox_spliced') {
    if (range.endIdx + 8 <= events.length) return false;
    for (let j = range.endIdx + 1; j < events.length; j += 1) {
      if (events[j].event_type === 'turn_end') return false;
    }
    return true;
  }
  if (closingType !== 'turn_start') return false;
  for (let j = range.endIdx + 1; j < events.length; j += 1) {
    const next = events[j];
    if (
      next.event_type === 'turn_start' ||
      next.event_type === 'turn_end' ||
      next.event_type === 'turn_ended' ||
      next.event_type === 'assistant_message'
    ) {
      return false;
    }
    if (next.event_type === 'user_message') {
      const data = unwrapPayloadData(next);
      const source = data.source as Record<string, unknown> | undefined;
      const { text } = extractUserContent(data, next.text);
      if (parseHitlResolution(source, text)) return false;
      const sourceKind = typeof source?.kind === 'string' ? source.kind : 'user';
      if (sourceKind === 'user') return false;
    }
  }
  return true;
}

function collectTurnToolCallIds(turn: TimelineTurn): Set<string> {
  const ids = new Set<string>();
  for (const item of turn.items) {
    if (item.kind !== 'process_group') continue;
    for (const tool of item.tools) {
      ids.add(tool.callId);
    }
  }
  return ids;
}

function collectTurnResolvedCallIds(turn: TimelineTurn): Set<string> {
  const ids = new Set<string>();
  for (const item of turn.items) {
    if (item.kind === 'hitl_resolution' && item.callId) {
      ids.add(item.callId);
    }
  }
  return ids;
}

function extractRangeEventMetadata(
  events: readonly SessionEventDto[],
  startIdx: number,
  endIdx: number,
  committedMessageIds: ReadonlySet<string>,
): {
  committedIds: Set<string>;
  uncommittedInboxIds: Set<string>;
  stepStartEntries: Array<readonly [string, number]>;
} {
  const committedIds = new Set<string>();
  const uncommittedInboxIds = new Set<string>();
  const stepStartEntries: Array<readonly [string, number]> = [];
  for (let i = startIdx; i < endIdx; i += 1) {
    const ev = events[i];
    const data = unwrapPayloadData(ev);
    if (ev.event_type === 'user_message') {
      if (typeof data.message_id === 'string' && data.message_id) {
        committedIds.add(data.message_id);
      }
    } else if (ev.event_type === 'inbox_spliced') {
      if (data.target === 'next_turn') continue;
      const inserted = Array.isArray(data.inserted) ? data.inserted : [];
      for (const item of inserted) {
        if (!item || typeof item !== 'object') continue;
        const mid = (item as Record<string, unknown>).message_id;
        if (typeof mid === 'string' && mid && !committedMessageIds.has(mid)) {
          uncommittedInboxIds.add(mid);
        }
      }
    } else if (ev.event_type === 'step_start') {
      const evTurn = typeof data.turn === 'number' ? data.turn : 0;
      const evStep = typeof data.step === 'number' ? data.step : 0;
      if (evTurn > 0 && evStep > 0 && ev.timestamp_ms > 0) {
        stepStartEntries.push([`${evTurn}:${evStep}`, ev.timestamp_ms]);
      }
    }
  }
  return { committedIds, uncommittedInboxIds, stepStartEntries };
}

export function runTrackedEventLoop(
  state: TimelineBuilderState,
  events: readonly SessionEventDto[],
  startIdx: number,
  endIdx: number,
  resolvingApprovals?: Readonly<Record<string, ResolvingApproval>>,
): TurnRangeRecord[] {
  const ranges: TurnRangeRecord[] = [];
  const turnToRange = new Map<TimelineTurn, TurnRangeRecord>();
  const seenAbsorbed = new Set<number>(state.absorbedTurnMap.keys());

  for (let evIdx = startIdx; evIdx < endIdx; evIdx += 1) {
    const ev = events[evIdx];
    const data = unwrapPayloadData(ev);
    const evTurn = typeof data.turn === 'number' ? data.turn : 0;
    const prevTurnsLen = state.turns.length;
    const prevInferred = state.inferredTurnNum;

    applyTimelineEvent(state, events, evIdx, resolvingApprovals);

    if (state.absorbedTurnMap.size > seenAbsorbed.size) {
      for (const [num, absorbedTurn] of state.absorbedTurnMap) {
        if (!seenAbsorbed.has(num)) {
          seenAbsorbed.add(num);
          turnToRange.get(absorbedTurn)?.absorbedNums.add(num);
        }
      }
    }

    if (state.turns.length > prevTurnsLen) {
      const prevRange = ranges[ranges.length - 1];
      let nextStart = ranges.length === 0 ? startIdx : evIdx;
      if (prevRange) {
        if (prevRange.explicitlyClosed) {
          nextStart = prevRange.endIdx;
        } else {
          prevRange.endIdx = evIdx;
          prevRange.closingEventRef = ev;
          prevRange.inferredAfter = prevInferred;
          nextStart = evIdx;
        }
      }
      for (let tIdx = prevTurnsLen; tIdx < state.turns.length; tIdx += 1) {
        const created = state.turns[tIdx];
        const rec: TurnRangeRecord = {
          turn: created,
          startIdx: tIdx === prevTurnsLen ? nextStart : evIdx,
          endIdx: evIdx + 1,
          explicitlyClosed: false,
          closingEventRef: null,
          inferredAfter: state.inferredTurnNum,
          absorbedNums: new Set<number>(),
          hasExplicitTurnNum: ev.event_type !== 'user_message' && evTurn > 0 && created.turn === evTurn,
        };
        ranges.push(rec);
        turnToRange.set(created, rec);
      }
    }

    if (ranges.length > 0) {
      const lastRange = ranges[ranges.length - 1];
      const closedTarget =
        evTurn > 0 ? (state.absorbedTurnMap.get(evTurn) ?? lastRange.turn) : lastRange.turn;
      if (
        (ev.event_type === 'turn_end' || ev.event_type === 'turn_ended') &&
        closedTarget === lastRange.turn &&
        state.cursor.activeTurn === null &&
        isTerminalStatus(lastRange.turn.status)
      ) {
        lastRange.explicitlyClosed = true;
        lastRange.endIdx = evIdx + 1;
        lastRange.closingEventRef = null;
        lastRange.inferredAfter = state.inferredTurnNum;
      } else if (!lastRange.explicitlyClosed) {
        lastRange.endIdx = evIdx + 1;
        lastRange.inferredAfter = state.inferredTurnNum;
      }
    }
  }

  return ranges;
}

export function createSealedEntry(
  range: TurnRangeRecord,
  events: readonly SessionEventDto[],
  state: TimelineBuilderState,
  cardByCallId: ReadonlyMap<string, ToolCardDto>,
  pendingHitlSet: ReadonlySet<string>,
  snapshot?: SessionSnapshotDto,
): SealedTurnEntry {
  const eventRefs = events.slice(range.startIdx, range.endIdx);
  const eventSeqs = eventRefs.map((e) => e.seq);
  const turnNums = new Set<number>([range.turn.turn, ...range.absorbedNums]);
  const toolCallIds = collectTurnToolCallIds(range.turn);
  const attachedCardIds = new Set<string>();
  for (const cid of toolCallIds) {
    if (state.attachedCardIds.has(cid)) {
      attachedCardIds.add(cid);
    }
  }
  const resolvedCallIds = collectTurnResolvedCallIds(range.turn);
  const { committedIds, uncommittedInboxIds, stepStartEntries } = extractRangeEventMetadata(
    events,
    range.startIdx,
    range.endIdx,
    state.committedMessageIds,
  );
  const snapshotCardSignature = computeTurnSnapshotSignature(
    toolCallIds,
    turnNums,
    cardByCallId,
    pendingHitlSet,
    snapshot,
  );

  return {
    turn: range.turn,
    startIdx: range.startIdx,
    endIdx: range.endIdx,
    eventRefs,
    eventSeqs,
    turnNums,
    absorbedTurnNums: new Set(range.absorbedNums),
    hasExplicitTurnNum: range.hasExplicitTurnNum,
    explicitlyClosedByTurnEnd: range.explicitlyClosed,
    closingEventRef: range.closingEventRef,
    toolCallIds,
    attachedCardIds,
    resolvedCallIds,
    committedMessageIds: committedIds,
    uncommittedInboxMessageIds: uncommittedInboxIds,
    stepStartEntries,
    snapshotCardSignature,
    inferredTurnNumAfter: range.inferredAfter,
  };
}

export function captureTurnFingerprint(turn: TimelineTurn): string {
  let toolCount = 0;
  for (const item of turn.items) {
    if (item.kind === 'process_group') {
      toolCount += item.tools.length + item.reasoning.length + item.contexts.length;
    }
  }
  return `${turn.status}|${turn.items.length}|${turn.userMessages.length}|${toolCount}|${turn.endReason ?? ''}`;
}

export function eventsMatchRef(a: SessionEventDto, b: SessionEventDto): boolean {
  return (
    a === b ||
    (a.seq === b.seq &&
      a.event_type === b.event_type &&
      a.timestamp_ms === b.timestamp_ms &&
      a.text === b.text &&
      a.payload === b.payload)
  );
}

/**
 * Structural check: does `next` contain every event of `prev`, contiguously and
 * in order (i.e. `next` only appends and/or prepends relative to `prev`)?
 *
 * Sealed turns may carry effects of events located after their own range
 * (late `tool_result`, PTC dispatch, HITL resolution). Those effects are only
 * guaranteed to still hold while every previously seen event is preserved, so
 * a tail shrink, mid insertion/removal, or seq replacement must invalidate the
 * sealed cache. Cost is O(prev.length) and short-circuits on identity.
 */
export function previousEventsPreserved(
  prev: readonly SessionEventDto[] | null,
  next: readonly SessionEventDto[],
): boolean {
  if (prev === null || prev.length === 0 || prev === next) return true;
  if (next.length < prev.length) return false;
  const firstSeq = prev[0].seq;
  const maxOffset = next.length - prev.length;
  let offset = -1;
  for (let i = 0; i <= maxOffset; i += 1) {
    if (next[i].seq === firstSeq) {
      offset = i;
      break;
    }
  }
  if (offset < 0) return false;
  for (let j = 0; j < prev.length; j += 1) {
    if (!eventsMatchRef(next[offset + j], prev[j])) return false;
  }
  return true;
}

export function collectAllCommittedIds(events: readonly SessionEventDto[]): Set<string> {
  const ids = new Set<string>();
  for (let i = 0; i < events.length; i += 1) {
    if (events[i].event_type !== 'user_message') continue;
    const data = unwrapPayloadData(events[i]);
    if (typeof data.message_id === 'string' && data.message_id) {
      ids.add(data.message_id);
    }
  }
  return ids;
}
