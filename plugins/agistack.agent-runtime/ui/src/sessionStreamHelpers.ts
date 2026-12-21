import type { RemoteDelivery } from './remoteDelivery';
import type { SessionEventDto } from '@agistack/plugin-contracts/generated/SessionEventDto';
import type { StreamFrameDto } from '@agistack/plugin-contracts/generated/StreamFrameDto';

export interface ActiveStreamToolCall {
  callId: string;
  name?: string;
  rawArguments: string;
}

export interface ActiveStreamState {
  turn: number;
  step: number;
  text: string;
  thinking: string;
  toolCallDeltas: Record<string, string>;
  toolCalls?: Record<string, ActiveStreamToolCall>;
  active: boolean;
  interrupted?: boolean;
  startedAtMs?: number;
  thinkingStartedAtMs?: number;
  thinkingEndedAtMs?: number;
}

export interface PendingUserInput {
  remoteTask?: string;
  remote?: RemoteDelivery;
  operationId?: string;
  deferred?: boolean;
  id: string;
  text: string;
  placement: 'turn' | 'steering';
  attachmentIds: string[];
  createdAtMs: number;
}

export interface ResolvingApproval {
  callId: string;
  toolName: string;
  decision: string;
  text?: string;
  startedAtMs: number;
}

export function applyStreamFrame(
  prev: ActiveStreamState | undefined,
  frame: StreamFrameDto,
): ActiveStreamState {
  const now = Date.now();
  const sameTurn = Boolean(prev && prev.turn === frame.turn);
  const sameStep = Boolean(sameTurn && prev && prev.step === frame.step && prev.active);
  const preservedStart = sameTurn && prev?.startedAtMs ? prev.startedAtMs : now;

  switch (frame.frame) {
    case 'start':
      return {
        turn: frame.turn,
        step: frame.step,
        text: '',
        thinking: '',
        toolCallDeltas: {},
        toolCalls: {},
        active: true,
        interrupted: false,
        startedAtMs: preservedStart,
      };
    case 'text_delta': {
      const base = sameStep ? prev : undefined;
      return {
        turn: frame.turn,
        step: frame.step,
        text: (base?.text ?? '') + frame.text,
        thinking: base?.thinking ?? '',
        toolCallDeltas: base?.toolCallDeltas ?? {},
        toolCalls: base?.toolCalls ?? {},
        active: true,
        interrupted: false,
        startedAtMs: preservedStart,
        thinkingStartedAtMs: base?.thinkingStartedAtMs,
        thinkingEndedAtMs:
          base?.thinkingStartedAtMs && !base.thinkingEndedAtMs ? now : base?.thinkingEndedAtMs,
      };
    }
    case 'thinking_delta': {
      const base = sameStep ? prev : undefined;
      return {
        turn: frame.turn,
        step: frame.step,
        text: base?.text ?? '',
        thinking: (base?.thinking ?? '') + frame.text,
        toolCallDeltas: base?.toolCallDeltas ?? {},
        toolCalls: base?.toolCalls ?? {},
        active: true,
        interrupted: false,
        startedAtMs: preservedStart,
        thinkingStartedAtMs: base?.thinkingStartedAtMs ?? now,
        thinkingEndedAtMs: undefined,
      };
    }
    case 'tool_call_delta': {
      const base = sameStep ? prev : undefined;
      const nextDeltas = { ...(base?.toolCallDeltas ?? {}) };
      nextDeltas[frame.call_id] = (nextDeltas[frame.call_id] ?? '') + frame.delta;
      const nextCalls = { ...(base?.toolCalls ?? {}) };
      const existingCall = nextCalls[frame.call_id];
      const nextName =
        typeof frame.name === 'string' && frame.name.trim()
          ? frame.name.trim()
          : existingCall?.name;
      nextCalls[frame.call_id] = {
        callId: frame.call_id,
        name: nextName,
        rawArguments: (existingCall?.rawArguments ?? '') + frame.delta,
      };
      return {
        turn: frame.turn,
        step: frame.step,
        text: base?.text ?? '',
        thinking: base?.thinking ?? '',
        toolCallDeltas: nextDeltas,
        toolCalls: nextCalls,
        active: true,
        interrupted: false,
        startedAtMs: preservedStart,
        thinkingStartedAtMs: base?.thinkingStartedAtMs,
        thinkingEndedAtMs:
          base?.thinkingStartedAtMs && !base.thinkingEndedAtMs ? now : base?.thinkingEndedAtMs,
      };
    }
    case 'end': {
      const matchEnd = Boolean(sameTurn && prev && prev.step === frame.step);
      const base = matchEnd ? prev : undefined;
      return {
        turn: frame.turn,
        step: frame.step,
        text: base?.text ?? '',
        thinking: base?.thinking ?? '',
        toolCallDeltas: base?.toolCallDeltas ?? {},
        toolCalls: base?.toolCalls ?? {},
        active: false,
        interrupted: Boolean(frame.interrupted),
        startedAtMs: preservedStart,
        thinkingStartedAtMs: base?.thinkingStartedAtMs,
        thinkingEndedAtMs:
          base?.thinkingStartedAtMs && !base.thinkingEndedAtMs ? now : base?.thinkingEndedAtMs,
      };
    }
  }
}

export function unwrapEventData(event: SessionEventDto): Record<string, unknown> {
  const payload = event.payload as unknown as Record<string, unknown> | undefined;
  return ((payload?.data as Record<string, unknown> | undefined) ?? payload ?? {}) as Record<
    string,
    unknown
  >;
}

export function extractUserEventTexts(event: SessionEventDto): {
  fullText: string;
  firstText: string;
  hasImages: boolean;
} {
  const data = unwrapEventData(event);
  if (Array.isArray(data.content)) {
    const parts: string[] = [];
    let hasImages = false;
    for (const block of data.content) {
      if (block && typeof block === 'object') {
        const b = block as Record<string, unknown>;
        const kind = b.kind ?? b.type;
        if (kind === 'image_ref') {
          hasImages = true;
        } else if ((kind === 'text' || !kind) && typeof b.text === 'string') {
          parts.push(b.text);
        }
      }
    }
    const firstText = (parts[0] ?? '').trim();
    const fullText = parts.join('\n').trim();
    return { fullText, firstText, hasImages };
  }
  const fallback = (event.text ?? '').trim();
  return { fullText: fallback, firstText: fallback, hasImages: false };
}

const INTERNAL_HITL_PREFIXES = [
  '[HITL Approved Once]',
  '[HITL Approved Session]',
  '[HITL Denied]',
  "[Human Answer to '",
];

export function isHumanUserMessage(event: SessionEventDto): boolean {
  if (event.event_type !== 'user_message') return false;
  const data = unwrapEventData(event);
  const source = data.source as Record<string, unknown> | undefined;
  const kind = typeof source?.kind === 'string' ? source.kind : 'user';
  if (kind !== 'user') return false;
  const { firstText } = extractUserEventTexts(event);
  if (INTERNAL_HITL_PREFIXES.some((prefix) => firstText.startsWith(prefix))) {
    return false;
  }
  return true;
}

export function discardedSteerMessageId({payload}: SessionEventDto): string | undefined {
  if (payload?.type !== 'plugin_custom' || payload.data?.plugin_id !== 'agistack.agent-runtime' ||
      payload.data.event_type !== 'supervisor.steering_discarded.v1') return;
  const data = payload.data.payload;
  if (data && typeof data === 'object' && 'message' in data && typeof data.message === 'string') {
    return data.message;
  }
}

export function discardedSteerId(event: SessionEventDto): string | undefined {
  const mid = discardedSteerMessageId(event);
  if (mid?.startsWith('op-') && mid.length > 3) return mid.slice(3);
}

export interface SessionEventsPaginationMeta {
  readonly hasMore: boolean;
  readonly oldestSeq: number | null;
}

/**
 * Prepends an older page of events ahead of existing session events:
 * - Deduplicates by `seq`, preserving existing event object references on collision
 *   so incremental timeline suffix reuse keeps strict `Object.is` identity.
 * - Sorts strictly ascending by `seq`.
 * - Never drops existing events, guaranteeing `merged[merged.length - 1].seq`
 *   never regresses (protecting WS `Subscribe { after_seq }` delta replay).
 */
export function mergeOlderEvents(
  existing: readonly SessionEventDto[] | undefined,
  older: readonly SessionEventDto[],
): SessionEventDto[] {
  const bySeq = new Map<number, SessionEventDto>();
  for (const ev of older) {
    if (!bySeq.has(ev.seq)) {
      bySeq.set(ev.seq, ev);
    }
  }
  if (existing) {
    for (const ev of existing) {
      bySeq.set(ev.seq, ev);
    }
  }
  return Array.from(bySeq.values()).sort((a, b) => a.seq - b.seq);
}

/**
 * Resolves updated backward pagination bounds after prepending an older page.
 * Fails closed (`hasMore: false`) when the returned page is empty, when the
 * 0-based `seq` floor (`<= 0`) is reached, or when no backward progress occurred.
 */
export function resolvePrependedPagination(
  prevOldest: number | null,
  merged: readonly SessionEventDto[],
  olderCount: number,
  meta: SessionEventsPaginationMeta,
): SessionEventsPaginationMeta {
  const mergedMin = merged.length > 0 ? merged[0].seq : null;
  let nextOldest: number | null = prevOldest;
  for (const candidate of [mergedMin, meta.oldestSeq]) {
    if (candidate !== null && Number.isSafeInteger(candidate) && candidate >= 0) {
      nextOldest = nextOldest === null ? candidate : Math.min(nextOldest, candidate);
    }
  }

  if (olderCount === 0 || !meta.hasMore || nextOldest === null || nextOldest <= 0) {
    return { hasMore: false, oldestSeq: nextOldest };
  }
  if (prevOldest !== null && nextOldest >= prevOldest) {
    return { hasMore: false, oldestSeq: nextOldest };
  }
  return { hasMore: true, oldestSeq: nextOldest };
}
