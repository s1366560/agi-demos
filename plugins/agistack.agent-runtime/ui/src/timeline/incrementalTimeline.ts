import type { SessionEventDto } from '@agistack/plugin-contracts/generated/SessionEventDto';
import type { SessionSnapshotDto } from '@agistack/plugin-contracts/generated/SessionSnapshotDto';
import type { ToolCardDto } from '@agistack/plugin-contracts/generated/ToolCardDto';
import type {
  ActiveStreamState,
  PendingUserInput,
  ResolvingApproval,
} from '../sessionStreamHelpers';

import {
  buildCardMap,
  buildPendingHitlSet,
  captureTurnFingerprint,
  collectAllCommittedIds,
  computeTurnSnapshotSignature,
  createSealedEntry,
  eventsMatchRef,
  hasEphemeralItems,
  hasOpenInboxLookahead,
  hasUndecidedClosingLookahead,
  isTerminalStatus,
  previousEventsPreserved,
  runTrackedEventLoop,
  type SealedTurnEntry,
} from './incrementalTimelineHelpers';
import {
  extractUserContent,
  normalizeHitlDecision,
  parseHitlResolution,
  type TimelineTurn,
} from './timelineExtractors';
import {
  appendSnapshotFallbackCards,
  createTimelineBuilderState,
  finalizeTimelineTurns,
  mergeActiveStreamState,
  mergePendingInputs,
  mergeResolvingApprovals,
  unwrapPayloadData,
} from './timelineTurnBuilder';

export type { SealedTurnEntry };

interface SessionTimelineCache {
  sealed: SealedTurnEntry[];
  lastEvents: readonly SessionEventDto[] | null;
  lastStreaming: ActiveStreamState | undefined;
  lastSnapshot: SessionSnapshotDto | undefined;
  lastPendingInputs: readonly PendingUserInput[] | undefined;
  lastResolvingApprovals: Readonly<Record<string, ResolvingApproval>> | undefined;
  lastResult: TimelineTurn[] | null;
}

const NO_SESSION_KEY = '__no_session__';
const DEFAULT_MAX_SESSIONS = 24;

function normalizeSessionKey(sessionId: string | null | undefined): string {
  return sessionId && sessionId.trim() ? sessionId : NO_SESSION_KEY;
}

/**
 * Per-component incremental timeline assembler with LRU session cache.
 * Seals completed, overlay-free turns so unchanged historical turns preserve
 * strict `Object.is` referential identity across streaming deltas while
 * maintaining 100% deep-equality parity with stateless `assembleTimeline`.
 */
export class IncrementalTimelineAssembler {
  private readonly maxSessions: number;
  private readonly cache = new Map<string, SessionTimelineCache>();

  constructor(maxSessions = DEFAULT_MAX_SESSIONS) {
    this.maxSessions = Math.max(1, maxSessions);
  }

  invalidateSession(sessionId: string | null | undefined): void {
    this.cache.delete(normalizeSessionKey(sessionId));
  }

  clear(): void {
    this.cache.clear();
  }

  getCacheSize(): number {
    return this.cache.size;
  }

  getSealedCount(sessionId: string | null | undefined): number {
    return this.cache.get(normalizeSessionKey(sessionId))?.sealed.length ?? 0;
  }

  assemble(
    sessionId: string | null | undefined,
    events: readonly SessionEventDto[],
    streaming?: ActiveStreamState,
    snapshot?: SessionSnapshotDto,
    pendingInputs?: readonly PendingUserInput[],
    resolvingApprovals?: Readonly<Record<string, ResolvingApproval>>,
  ): TimelineTurn[] {
    const key = normalizeSessionKey(sessionId);
    const entry = this.getOrCreateSessionCache(key);

    if (
      entry.lastResult !== null &&
      entry.lastEvents === events &&
      entry.lastStreaming === streaming &&
      entry.lastSnapshot === snapshot &&
      entry.lastPendingInputs === pendingInputs &&
      entry.lastResolvingApprovals === resolvingApprovals
    ) {
      return entry.lastResult;
    }

    const cardByCallId = buildCardMap(snapshot);
    const pendingHitlSet = buildPendingHitlSet(snapshot);

    let workingSealed = entry.sealed;
    if (events.length === 0) {
      workingSealed = [];
    } else if (workingSealed.length > 0 && !previousEventsPreserved(entry.lastEvents, events)) {
      // Tail shrink / seq replacement: sealed turns may hold effects of late
      // events that no longer exist, so rebuild from scratch (rare path).
      workingSealed = [];
    } else if (workingSealed.length > 0 && events[0].seq < workingSealed[0].eventSeqs[0]) {
      workingSealed = this.tryReuseSuffixOnPrepend(
        workingSealed,
        events,
        cardByCallId,
        pendingHitlSet,
        snapshot,
      );
    }

    let validCount = this.countValidPrefix(
      workingSealed,
      events,
      cardByCallId,
      pendingHitlSet,
      snapshot,
    );
    validCount = this.shrinkForTailAndOverlays(
      workingSealed,
      validCount,
      events,
      streaming,
      snapshot,
      resolvingApprovals,
    );

    const { turns, nextSealed } = this.assembleWithValidPrefix(
      workingSealed,
      validCount,
      events,
      streaming,
      snapshot,
      pendingInputs,
      resolvingApprovals,
      cardByCallId,
      pendingHitlSet,
    );

    entry.sealed = nextSealed;
    entry.lastEvents = events;
    entry.lastStreaming = streaming;
    entry.lastSnapshot = snapshot;
    entry.lastPendingInputs = pendingInputs;
    entry.lastResolvingApprovals = resolvingApprovals;
    entry.lastResult = turns;
    return turns;
  }

  private getOrCreateSessionCache(key: string): SessionTimelineCache {
    const existing = this.cache.get(key);
    if (existing) {
      this.cache.delete(key);
      this.cache.set(key, existing);
      return existing;
    }
    const created: SessionTimelineCache = {
      sealed: [],
      lastEvents: null,
      lastStreaming: undefined,
      lastSnapshot: undefined,
      lastPendingInputs: undefined,
      lastResolvingApprovals: undefined,
      lastResult: null,
    };
    this.cache.set(key, created);
    while (this.cache.size > this.maxSessions) {
      const oldest = this.cache.keys().next().value;
      if (oldest === undefined) break;
      this.cache.delete(oldest);
    }
    return created;
  }

  private tryReuseSuffixOnPrepend(
    prevSealed: SealedTurnEntry[],
    events: readonly SessionEventDto[],
    cardByCallId: ReadonlyMap<string, ToolCardDto>,
    pendingHitlSet: ReadonlySet<string>,
    snapshot?: SessionSnapshotDto,
  ): SealedTurnEntry[] {
    const firstRef = prevSealed[0]?.eventRefs[0];
    if (!firstRef) return [];

    let offset = -1;
    for (let i = 1; i < events.length; i += 1) {
      if (events[i].seq === firstRef.seq) {
        if (eventsMatchRef(events[i], firstRef)) {
          offset = i;
        }
        break;
      }
      if (events[i].seq > firstRef.seq) break;
    }
    if (offset <= 0) return [];

    const matchedSuffix: SealedTurnEntry[] = [];
    for (const s of prevSealed) {
      if (!s.hasExplicitTurnNum) break;
      const shiftedStart = s.startIdx + offset;
      const shiftedEnd = s.endIdx + offset;
      if (shiftedEnd > events.length) break;
      let allMatch = true;
      for (let k = 0; k < s.eventRefs.length; k += 1) {
        if (!eventsMatchRef(events[shiftedStart + k], s.eventRefs[k])) {
          allMatch = false;
          break;
        }
      }
      if (!allMatch) break;
      if (
        !s.explicitlyClosedByTurnEnd &&
        !(shiftedEnd < events.length && s.closingEventRef && eventsMatchRef(events[shiftedEnd], s.closingEventRef))
      ) {
        break;
      }
      const sig = computeTurnSnapshotSignature(
        s.toolCallIds,
        s.turnNums,
        cardByCallId,
        pendingHitlSet,
        snapshot,
      );
      if (sig !== s.snapshotCardSignature) break;
      matchedSuffix.push(s);
    }
    if (matchedSuffix.length === 0) return [];

    // Check if prefix events [0, offset) end on a clean turn boundary.
    if (hasOpenInboxLookahead(events, 0, offset)) return [];

    const allCommittedIds = collectAllCommittedIds(events);
    const prefixState = createTimelineBuilderState(events, snapshot, {
      startIdx: 0,
      endIdx: offset,
      seedCommittedMessageIds: allCommittedIds,
      cardByCallId: new Map(cardByCallId),
    });
    const prefixRanges = runTrackedEventLoop(prefixState, events, 0, offset);

    if (prefixState.cursor.activeTurn !== null) return [];
    const lastPrefixTurn = prefixState.turns[prefixState.turns.length - 1];
    if (lastPrefixTurn && !isTerminalStatus(lastPrefixTurn.status)) return [];

    // Ensure zero turn-number, tool-call, or uncommitted-inbox collisions with reused suffix.
    const suffixTurnNums = new Set<number>();
    const suffixToolIds = new Set<string>();
    const suffixUncommittedInbox = new Set<string>();
    for (const s of matchedSuffix) {
      for (const n of s.turnNums) suffixTurnNums.add(n);
      for (const cid of s.toolCallIds) suffixToolIds.add(cid);
      for (const mid of s.uncommittedInboxMessageIds) suffixUncommittedInbox.add(mid);
    }

    for (const t of prefixState.turns) {
      if (suffixTurnNums.has(t.turn)) return [];
    }
    for (const n of prefixState.absorbedTurnMap.keys()) {
      if (suffixTurnNums.has(n)) return [];
    }
    for (const cid of prefixState.toolByCallId.keys()) {
      if (suffixToolIds.has(cid)) return [];
    }
    for (let i = 0; i < offset; i += 1) {
      if (events[i].event_type === 'compaction_applied' || events[i].event_type === 'surface_op') {
        return [];
      }
      if (events[i].event_type === 'user_message') {
        const data = unwrapPayloadData(events[i]);
        if (typeof data.message_id === 'string' && suffixUncommittedInbox.has(data.message_id)) {
          return [];
        }
      }
    }
    // The prefix is assembled from [0, offset) only, so any later event that
    // still targets a prefix turn or tool call (late tool_result, PTC dispatch,
    // HITL resolution) would be lost: rebuild from scratch instead.
    const prefixTurnNums = new Set<number>(prefixState.absorbedTurnMap.keys());
    for (const t of prefixState.turns) prefixTurnNums.add(t.turn);
    for (let i = offset; i < events.length; i += 1) {
      const ev = events[i];
      const data = unwrapPayloadData(ev);
      if (typeof data.turn === 'number' && data.turn > 0 && prefixTurnNums.has(data.turn)) {
        return [];
      }
      if (ev.event_type === 'tool_result') {
        if (prefixState.toolByCallId.has(String(data.call_id ?? ''))) return [];
      } else if (ev.event_type === 'tool_ptc_dispatch') {
        if (prefixState.toolByCallId.has(String(data.parent_call_id ?? ''))) return [];
      } else if (ev.event_type === 'user_message') {
        const source = data.source as Record<string, unknown> | undefined;
        const { text } = extractUserContent(data, ev.text);
        const parsed = parseHitlResolution(source, text);
        if (parsed?.callId && prefixState.toolByCallId.has(parsed.callId)) return [];
      }
    }

    finalizeTimelineTurns(prefixState, undefined, snapshot, false, 0);

    const prefixSealed: SealedTurnEntry[] = [];
    for (let i = 0; i < prefixRanges.length; i += 1) {
      const range = prefixRanges[i];
      if (!isTerminalStatus(range.turn.status) || hasEphemeralItems(range.turn)) {
        return [];
      }
      if (!range.explicitlyClosed && i === prefixRanges.length - 1) {
        return [];
      }
      if (hasOpenInboxLookahead(events, range.startIdx, range.endIdx)) {
        return [];
      }
      if (hasUndecidedClosingLookahead(events, range)) {
        return [];
      }
      prefixSealed.push(
        createSealedEntry(range, events, prefixState, cardByCallId, pendingHitlSet, snapshot),
      );
    }

    // Ensure prefix produced at least one sealed turn covering [0, offset) contiguously.
    if (
      prefixSealed.length === 0 ||
      prefixSealed[prefixSealed.length - 1].endIdx !== offset
    ) {
      return [];
    }

    let runningInferred = prefixState.inferredTurnNum;
    const shiftedSuffix: SealedTurnEntry[] = matchedSuffix.map((s) => {
      runningInferred = Math.max(runningInferred, s.inferredTurnNumAfter);
      return {
        ...s,
        startIdx: s.startIdx + offset,
        endIdx: s.endIdx + offset,
        inferredTurnNumAfter: runningInferred,
      };
    });

    return [...prefixSealed, ...shiftedSuffix];
  }

  private countValidPrefix(
    sealed: readonly SealedTurnEntry[],
    events: readonly SessionEventDto[],
    cardByCallId: ReadonlyMap<string, ToolCardDto>,
    pendingHitlSet: ReadonlySet<string>,
    snapshot?: SessionSnapshotDto,
  ): number {
    let valid = 0;
    for (let i = 0; i < sealed.length; i += 1) {
      const entry = sealed[i];
      if (entry.endIdx > events.length) break;
      let match = true;
      for (let k = 0; k < entry.eventRefs.length; k += 1) {
        if (!eventsMatchRef(events[entry.startIdx + k], entry.eventRefs[k])) {
          match = false;
          break;
        }
      }
      if (!match) break;
      if (!entry.explicitlyClosedByTurnEnd) {
        if (
          entry.endIdx >= events.length ||
          !entry.closingEventRef ||
          !eventsMatchRef(events[entry.endIdx], entry.closingEventRef)
        ) {
          break;
        }
      }
      const sig = computeTurnSnapshotSignature(
        entry.toolCallIds,
        entry.turnNums,
        cardByCallId,
        pendingHitlSet,
        snapshot,
      );
      if (sig !== entry.snapshotCardSignature) break;
      valid = i + 1;
    }
    return valid;
  }

  private shrinkForTailAndOverlays(
    sealed: readonly SealedTurnEntry[],
    initialValidCount: number,
    events: readonly SessionEventDto[],
    streaming?: ActiveStreamState,
    snapshot?: SessionSnapshotDto,
    resolvingApprovals?: Readonly<Record<string, ResolvingApproval>>,
  ): number {
    let validCount = initialValidCount;

    while (validCount > 0) {
      const toolCallToIdx = new Map<string, number>();
      const absorbedTurnToIdx = new Map<number, number>();
      const turnNumToIdx = new Map<number, number>();
      const uncommittedMsgToIdx = new Map<string, number>();
      const resolvedIds = new Set<string>();
      const attachedCards = new Set<string>();

      for (let i = 0; i < validCount; i += 1) {
        const s = sealed[i];
        for (const cid of s.toolCallIds) toolCallToIdx.set(cid, i);
        for (const n of s.absorbedTurnNums) absorbedTurnToIdx.set(n, i);
        for (const n of s.turnNums) turnNumToIdx.set(n, i);
        for (const mid of s.uncommittedInboxMessageIds) {
          if (!uncommittedMsgToIdx.has(mid)) uncommittedMsgToIdx.set(mid, i);
        }
        for (const cid of s.resolvedCallIds) resolvedIds.add(cid);
        for (const cid of s.attachedCardIds) attachedCards.add(cid);
      }

      let shrinkTo = validCount;
      const tailStart = sealed[validCount - 1].endIdx;

      for (let evIdx = tailStart; evIdx < events.length; evIdx += 1) {
        const ev = events[evIdx];
        if (ev.event_type === 'compaction_applied' || ev.event_type === 'surface_op') {
          shrinkTo = 0;
          break;
        }
        const data = unwrapPayloadData(ev);
        const evTurn = typeof data.turn === 'number' ? data.turn : 0;
        if (evTurn > 0 && absorbedTurnToIdx.has(evTurn)) {
          shrinkTo = Math.min(shrinkTo, absorbedTurnToIdx.get(evTurn)!);
        }
        if (ev.event_type === 'tool_result') {
          const cid = String(data.call_id ?? '');
          const owner = toolCallToIdx.get(cid);
          if (owner !== undefined) shrinkTo = Math.min(shrinkTo, owner);
        } else if (ev.event_type === 'tool_ptc_dispatch') {
          const parentId = String(data.parent_call_id ?? '');
          const owner = toolCallToIdx.get(parentId);
          if (owner !== undefined) shrinkTo = Math.min(shrinkTo, owner);
        } else if (ev.event_type === 'user_message') {
          if (typeof data.message_id === 'string' && uncommittedMsgToIdx.has(data.message_id)) {
            shrinkTo = Math.min(shrinkTo, uncommittedMsgToIdx.get(data.message_id)!);
          }
          const source = data.source as Record<string, unknown> | undefined;
          const { text } = extractUserContent(data, ev.text);
          const parsed = parseHitlResolution(source, text);
          if (parsed?.callId && toolCallToIdx.has(parsed.callId)) {
            shrinkTo = Math.min(shrinkTo, toolCallToIdx.get(parsed.callId)!);
          }
        }
      }

      if (resolvingApprovals) {
        for (const rec of Object.values(resolvingApprovals)) {
          if (resolvedIds.has(rec.callId)) continue;
          if (!normalizeHitlDecision(rec.decision)) continue;
          const owner = toolCallToIdx.get(rec.callId);
          if (owner !== undefined) shrinkTo = Math.min(shrinkTo, owner);
        }
      }

      if (streaming?.active) {
        const streamCallIds = streaming.toolCalls
          ? Object.keys(streaming.toolCalls)
          : Object.keys(streaming.toolCallDeltas);
        for (const cid of streamCallIds) {
          const owner = toolCallToIdx.get(cid);
          if (owner !== undefined) shrinkTo = Math.min(shrinkTo, owner);
        }
      } else if (streaming && !streaming.active && streaming.interrupted && streaming.text.trim()) {
        if (streaming.turn > 0 && turnNumToIdx.has(streaming.turn)) {
          shrinkTo = Math.min(shrinkTo, turnNumToIdx.get(streaming.turn)!);
        }
      }

      if (snapshot) {
        for (const card of snapshot.tool_cards) {
          if (!attachedCards.has(card.call_id) && turnNumToIdx.has(card.turn)) {
            shrinkTo = Math.min(shrinkTo, turnNumToIdx.get(card.turn)!);
          }
        }
      }

      if (shrinkTo >= validCount) break;
      validCount = shrinkTo;
    }

    return validCount;
  }

  private assembleWithValidPrefix(
    workingSealed: readonly SealedTurnEntry[],
    initialValidCount: number,
    events: readonly SessionEventDto[],
    streaming: ActiveStreamState | undefined,
    snapshot: SessionSnapshotDto | undefined,
    pendingInputs: readonly PendingUserInput[] | undefined,
    resolvingApprovals: Readonly<Record<string, ResolvingApproval>> | undefined,
    cardByCallId: ReadonlyMap<string, ToolCardDto>,
    pendingHitlSet: ReadonlySet<string>,
  ): { turns: TimelineTurn[]; nextSealed: SealedTurnEntry[] } {
    let validCount = initialValidCount;

    while (true) {
      const sealedPrefix = workingSealed.slice(0, validCount);
      const tailStartIdx = validCount > 0 ? sealedPrefix[validCount - 1].endIdx : 0;

      const seedCommitted = new Set<string>();
      for (const s of sealedPrefix) {
        for (const mid of s.committedMessageIds) seedCommitted.add(mid);
      }

      const state = createTimelineBuilderState(events, snapshot, {
        startIdx: tailStartIdx,
        endIdx: events.length,
        seedCommittedMessageIds: seedCommitted,
        cardByCallId: new Map(cardByCallId),
      });

      for (const s of sealedPrefix) {
        state.turns.push(s.turn);
        for (const cid of s.attachedCardIds) state.attachedCardIds.add(cid);
        for (const cid of s.resolvedCallIds) state.resolvedCallIds.add(cid);
        for (const [k, ts] of s.stepStartEntries) state.stepStartTsByKey.set(k, ts);
      }
      state.inferredTurnNum =
        validCount > 0 ? sealedPrefix[validCount - 1].inferredTurnNumAfter : 0;
      state.cursor.activeTurn = null;

      const newRanges = runTrackedEventLoop(
        state,
        events,
        tailStartIdx,
        events.length,
        resolvingApprovals,
      );

      // Guard against fallback overlays targeting the last sealed turn when tail created 0 turns.
      if (state.turns.length === validCount && validCount > 0) {
        const hasUnattachedSnapshotCard = Boolean(
          snapshot?.tool_cards.some((card) => !state.attachedCardIds.has(card.call_id)),
        );
        const hasFallbackResolving = Boolean(
          resolvingApprovals &&
            Object.values(resolvingApprovals).some(
              (rec) =>
                !state.resolvedCallIds.has(rec.callId) &&
                Boolean(normalizeHitlDecision(rec.decision)),
            ),
        );
        const hasInterruptedFallback = Boolean(
          streaming && !streaming.active && streaming.interrupted && streaming.text.trim(),
        );
        if (hasUnattachedSnapshotCard || hasFallbackResolving || hasInterruptedFallback) {
          validCount -= 1;
          continue;
        }
      }

      const cursorActiveAfterEvents = state.cursor.activeTurn;
      const preOverlayFingerprints = new Map<TimelineTurn, string>();
      for (const r of newRanges) {
        preOverlayFingerprints.set(r.turn, captureTurnFingerprint(r.turn));
      }

      appendSnapshotFallbackCards(state, snapshot);
      const resolvingList = mergeResolvingApprovals(state, resolvingApprovals);
      mergePendingInputs(state, pendingInputs);
      mergeActiveStreamState(state, streaming, resolvingList);
      finalizeTimelineTurns(state, streaming, snapshot, resolvingList.length > 0, validCount);

      const nextSealed: SealedTurnEntry[] = [...sealedPrefix];
      for (let i = 0; i < newRanges.length; i += 1) {
        const range = newRanges[i];
        const turnIdx = validCount + i;
        const turn = range.turn;
        if (!isTerminalStatus(turn.status)) break;
        if (hasEphemeralItems(turn)) break;
        if (captureTurnFingerprint(turn) !== preOverlayFingerprints.get(turn)) break;
        if (cursorActiveAfterEvents === turn && !range.explicitlyClosed) break;
        const hasSafeClosure =
          range.explicitlyClosed ||
          (turnIdx < state.turns.length - 1 && range.closingEventRef !== null);
        if (!hasSafeClosure) break;
        if (hasOpenInboxLookahead(events, range.startIdx, range.endIdx)) break;
        if (hasUndecidedClosingLookahead(events, range)) break;

        nextSealed.push(
          createSealedEntry(range, events, state, cardByCallId, pendingHitlSet, snapshot),
        );
      }

      return { turns: state.turns, nextSealed };
    }
  }
}
