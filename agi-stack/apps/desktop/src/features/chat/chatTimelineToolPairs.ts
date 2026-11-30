import { timelineToolResultFailed, timelineToolResultStatus } from './toolResultStatus';
import { exactToolResults } from './timelineExecutionIdentity';
import type { AgentTimelineItem } from '../../types';
import type {
  PayloadCode,
  TimelineDayLabel,
  ToolCallDiffStat,
  ToolCallPair,
  ToolCallPairStatus,
  ToolCallPresentationKind,
  ToolActivityRow,
} from './chatTimelineTypes';
import {
  isRecord,
  isTransientToolTimelineItem,
  isUserTimelineItem,
  nonNegativeInteger,
  optionalFiniteNumber,
  startOfDay,
} from './chatTimelinePredicates';

export function pairToolCallItems(items: AgentTimelineItem[]): ToolCallPair[] {
  const unique = [...new Map(items.map((item) => [item.id, item])).values()];
  const visible = unique.filter((item) => !(
    isTransientToolTimelineItem(item) &&
    item.metadata?.streaming !== true &&
    !transientToolItemHasCanonicalExecution(item)
  ));
  const results = exactToolResults(visible);
  const claimed = new Set([...results.values()].map((item) => item.id));
  return visible.filter((item) => !claimed.has(item.id)).map((call) => ({
    call, result: results.get(call.id) ?? null,
  }));
}

function transientToolItemHasCanonicalExecution(item: AgentTimelineItem): boolean {
  const payload = isRecord(item.payload) ? item.payload : null;
  return [item.tool_execution_id, payload?.tool_execution_id, payload?.execution_id].some(
    (identifier) => typeof identifier === 'string' && identifier.length > 0,
  );
}

/** Share one exact-identity pairing pass across all presentation groups. */
export function toolActivityPairIndex(
  timelineItems: readonly AgentTimelineItem[],
): ReadonlyMap<string, ToolCallPair> {
  const pairs = new Map<string, ToolCallPair>();
  let segment: AgentTimelineItem[] = [];
  const flush = () => {
    for (const pair of pairToolCallItems(segment)) pairs.set(pair.call.id, pair);
    segment = [];
  };
  for (const item of timelineItems) {
    // Preserve protocol turn/run boundaries before selecting tool rows. Call ids
    // may be reused by producers that do not include a run scope in old history.
    if (item.role === 'user' || [
      'user_message', 'complete', 'run_status', 'environment_selected',
      'agent_conversation_finished', 'conversation_finished',
    ].includes(item.type)) {
      flush();
    } else if (item.type === 'act' || item.type === 'observe') {
      segment.push(item);
    }
  }
  flush();
  return pairs;
}

/** Resolve explicit result identities before splitting presentation groups. */
export function toolActivityRows(
  items: readonly AgentTimelineItem[],
  pairIndex: ReadonlyMap<string, ToolCallPair> = toolActivityPairIndex(items),
): ToolActivityRow[] {
  const rows: ToolActivityRow[] = [];
  const renderedIds = new Set<string>();
  for (const item of items) {
    if (renderedIds.has(item.id)) continue;
    renderedIds.add(item.id);
    if (item.type === 'thought') {
      rows.push({ kind: 'thought', item });
    } else {
      const pair = pairIndex.get(item.id);
      if (pair) rows.push({ kind: 'tool_call', pair });
    }
  }
  return rows;
}

export function toolCallPairStatus(pair: ToolCallPair): ToolCallPairStatus {
  if (pair.result) {
    return timelineToolResultStatus(pair.result);
  }
  if (timelineToolResultFailed(pair.call)) return 'failed';
  if (pair.call.type === 'observe') return timelineToolResultStatus(pair.call);
  // Web conversation parity (audit 1.7): a call whose arguments are still
  // streaming (only act_delta chunks so far) is "preparing", not yet running.
  if (toolCallArgumentsStreaming(pair.call)) return 'preparing';
  return 'running';
}

/**
 * Whether the call's arguments are still streaming in. The live path sets
 * `metadata.argsStreaming` in mergeToolStreamItem; the transient-skeleton
 * fallback covers delta rows that arrived through other merge paths (a
 * promoted skeleton carries the canonical execution id and is running).
 */
export function toolCallArgumentsStreaming(call: AgentTimelineItem): boolean {
  if (call.type !== 'act') return false;
  const metadata = isRecord(call.metadata) ? call.metadata : null;
  if (metadata?.argsStreaming === true) return true;
  if (metadata?.argsStreaming === false) return false;
  return (
    isTransientToolTimelineItem(call) &&
    metadata?.streaming === true &&
    !transientToolItemHasCanonicalExecution(call)
  );
}

/**
 * The live partial argument text for a preparing call: streamed deltas carry
 * the accumulated JSON fragment as a string; already-parsed objects render
 * pretty-printed. Returns '' when nothing has streamed yet.
 */
export function toolCallStreamingArguments(call: AgentTimelineItem): string {
  const input = call.toolInput;
  if (typeof input === 'string') return input;
  if (isRecord(input) && Object.keys(input).length > 0) {
    try {
      return JSON.stringify(input, null, 2);
    } catch {
      return '';
    }
  }
  const payload = isRecord(call.payload) ? call.payload : null;
  const accumulated = payload?.accumulated_arguments ?? payload?.accumulatedArguments;
  return typeof accumulated === 'string' ? accumulated : '';
}

export function toolCallPairDurationMs(pair: ToolCallPair): number | null {
  if (!pair.result) return null;
  const deltaUs = pair.result.eventTimeUs - pair.call.eventTimeUs;
  return deltaUs > 0 ? deltaUs / 1000 : null;
}

export function formatToolCallDuration(durationMs: number): string {
  if (!Number.isFinite(durationMs) || durationMs < 0) return '';
  if (durationMs < 1000) return `${Math.round(durationMs)}ms`;
  if (durationMs < 10_000) return `${(durationMs / 1000).toFixed(1)}s`;
  if (durationMs < 60_000) return `${Math.round(durationMs / 1000)}s`;
  const minutes = Math.floor(durationMs / 60_000);
  const seconds = Math.round((durationMs % 60_000) / 1000);
  return `${minutes}m ${seconds}s`;
}

/* Web conversation parity 2026-12 (ThinkingBlock): the thought card carries a
   duration badge instead of a wall-clock time — while the thought streams the
   badge reads `now − start`; once the final chunk lands it reads
   `completion − start` (mergeThoughtStreamChunk records the completion
   timestamp on the item). Returns null when no timing data exists (persisted
   history without a completion marker), in which case the badge is omitted
   entirely rather than falling back to a wall-clock. */

export function thoughtTimelineDurationMs(
  item: AgentTimelineItem,
  nowMs: number,
): number | null {
  if (item.type !== 'thought') return null;
  const startUs = item.eventTimeUs;
  if (typeof startUs !== 'number' || !Number.isFinite(startUs) || startUs <= 0) {
    return null;
  }
  const metadata = isRecord(item.metadata) ? item.metadata : null;
  if (metadata?.streaming === true) {
    if (!Number.isFinite(nowMs)) return null;
    const elapsedMs = nowMs - startUs / 1000;
    return elapsedMs > 0 ? elapsedMs : null;
  }
  const completionUs = optionalFiniteNumber(
    metadata?.thoughtCompletionEventTimeUs,
  );
  if (completionUs === null) return null;
  const deltaMs = (completionUs - startUs) / 1000;
  return deltaMs > 0 ? deltaMs : null;
}

/* Web conversation parity 2026-12 (execution rows show duration only): the
   generic lifecycle/runtime row meta renders a duration when the event
   reports one (duration_ms / durationMs on the item or its payload) and
   nothing otherwise — never a wall-clock time. */

export function timelineRowDurationMs(item: AgentTimelineItem): number | null {
  const direct =
    optionalFiniteNumber(item.duration_ms) ??
    optionalFiniteNumber(item.durationMs);
  if (direct !== null) return direct;
  const payload = isRecord(item.payload) ? item.payload : null;
  if (!payload) return null;
  return (
    optionalFiniteNumber(payload.duration_ms) ??
    optionalFiniteNumber(payload.durationMs)
  );
}

export function toolCallPresentationKind(pair: ToolCallPair): ToolCallPresentationKind {
  for (const item of [pair.result, pair.call]) {
    const kind = item && isRecord(item.display) ? item.display.kind : null;
    if (
      kind === 'search' ||
      kind === 'read' ||
      kind === 'command' ||
      kind === 'edit' ||
      kind === 'check' ||
      kind === 'computer_use' ||
      kind === 'repl_output'
    ) {
      return kind;
    }
  }
  return 'tool';
}

export function toolCallDiffStat(pair: ToolCallPair): ToolCallDiffStat | null {
  for (const item of [pair.result, pair.call]) {
    if (!item) continue;
    const metadata = isRecord(item.fileMetadata)
      ? item.fileMetadata
      : isRecord(item.toolOutput) && isRecord(item.toolOutput.fileMetadata)
        ? item.toolOutput.fileMetadata
        : null;
    const diffStat = metadata && isRecord(metadata.diffStat) ? metadata.diffStat : null;
    if (!diffStat) continue;
    const filesChanged = nonNegativeInteger(diffStat.filesChanged);
    const additions = nonNegativeInteger(diffStat.additions);
    const deletions = nonNegativeInteger(diffStat.deletions);
    if (filesChanged === null && additions === null && deletions === null) continue;
    return {
      filesChanged: filesChanged ?? 0,
      additions: additions ?? 0,
      deletions: deletions ?? 0,
    };
  }
  return null;
}

export function timelineWorkingStartedAtUs(items: AgentTimelineItem[]): number | null {
  for (let index = items.length - 1; index >= 0; index -= 1) {
    const item = items[index];
    if (
      item.type === 'run_status' &&
      isRecord(item.payload) &&
      item.payload.status === 'running'
    ) {
      return item.eventTimeUs;
    }
  }
  for (let index = items.length - 1; index >= 0; index -= 1) {
    const item = items[index];
    if (isUserTimelineItem(item)) return item.eventTimeUs;
  }
  return null;
}

/** Calendar-day bucket key (local timezone) used to place day dividers. */
export function timelineDayKey(eventTimeUs: number | undefined): string {
  if (!eventTimeUs) return '';
  const date = new Date(Math.floor(eventTimeUs / 1000));
  return `${date.getFullYear()}-${date.getMonth()}-${date.getDate()}`;
}

export function timelineDayLabel(eventTimeUs: number, nowMs = Date.now()): TimelineDayLabel {
  const itemMs = Math.floor(eventTimeUs / 1000);
  const diffDays = Math.round((startOfDay(nowMs) - startOfDay(itemMs)) / 86_400_000);
  if (diffDays <= 0) return { kind: 'today' };
  if (diffDays === 1) return { kind: 'yesterday' };
  const date = new Date(itemMs);
  const sameYear = date.getFullYear() === new Date(nowMs).getFullYear();
  const formatter = new Intl.DateTimeFormat(
    undefined,
    sameYear
      ? { month: 'short', day: 'numeric' }
      : { year: 'numeric', month: 'short', day: 'numeric' },
  );
  return { kind: 'date', date: formatter.format(date) };
}

/**
 * Whether the timeline tail should show the pulsing "agent is working"
 * indicator: the run is live, no HITL card is blocking, and the last event
 * is not already an in-flight assistant stream or a finished answer.
 */
export function shouldShowAgentWorkingIndicator(args: {
  items: AgentTimelineItem[];
  presence: 'live' | 'recorded';
  awaitingHitl: boolean;
}): boolean {
  const { items, presence, awaitingHitl } = args;
  if (presence !== 'live' || awaitingHitl || items.length === 0) return false;
  const last = items[items.length - 1];
  if (last.metadata?.streaming) return false;
  if (last.role === 'assistant' || last.type === 'assistant_message') return false;
  if (['agent_conversation_finished', 'complete', 'error'].includes(last.type)) return false;
  if (last.type === 'run_status') {
    const payload = isRecord(last.payload) ? last.payload : {};
    const status = payload.status ?? last.status;
    if (['completed', 'failed', 'stopped', 'cancelled', 'canceled'].includes(String(status))) return false;
  }
  return true;
}

/**
 * Render a tool payload/input/output value for display: objects and
 * JSON-looking strings become pretty-printed `json` blocks, everything else
 * stays plain text (terminal output, prose, logs).
 */
export function detectPayloadLanguage(value: unknown): PayloadCode {
  if (typeof value === 'string') {
    const trimmed = value.trim();
    if (trimmed.length > 1 && (trimmed.startsWith('{') || trimmed.startsWith('['))) {
      try {
        return { code: JSON.stringify(JSON.parse(trimmed), null, 2), language: 'json' };
      } catch {
        // Not actually JSON — fall through to plain text.
      }
    }
    return { code: value, language: 'text' };
  }
  try {
    return { code: JSON.stringify(value, null, 2), language: 'json' };
  } catch {
    return { code: String(value), language: 'text' };
  }
}
