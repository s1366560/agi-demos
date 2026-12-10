import type { SessionEventDto } from '@/generated/SessionEventDto';
import type { SessionSnapshotDto } from '@/generated/SessionSnapshotDto';
import type { ToolCardDto } from '@/generated/ToolCardDto';
import type { ActiveStreamState } from '@/stores/sessionStore';

export type ProcessCategory =
  | 'read'
  | 'search'
  | 'edit'
  | 'write'
  | 'commands'
  | 'code'
  | 'web'
  | 'subagents'
  | 'plan'
  | 'memory'
  | 'tools';

export interface TimelineToolItem {
  callId: string;
  name: string;
  category: ProcessCategory;
  turn: number;
  step: number;
  status: 'preparing' | 'running' | 'succeeded' | 'failed';
  isError: boolean;
  rawArguments?: string;
  outputPreview?: string;
  card?: ToolCardDto;
  subCalls: TimelineToolItem[];
}

export interface TimelineReasoningItem {
  id: string;
  text: string;
  streaming: boolean;
  durationMs?: number;
}

export interface TimelineProcessGroup {
  id: string;
  kind: 'process_group';
  running: boolean;
  categories: ProcessCategory[];
  reasoning: TimelineReasoningItem[];
  tools: TimelineToolItem[];
}

export type TimelineBodyItem =
  | TimelineProcessGroup
  | {
      id: string;
      kind: 'assistant_reply';
      seq: number;
      text: string;
      streaming: boolean;
    }
  | {
      id: string;
      kind: 'compaction';
      seq: number;
      shadowedTokens: number;
    }
  | {
      id: string;
      kind: 'steer';
      seq: number;
      text: string;
    }
  | {
      id: string;
      kind: 'system';
      seq: number;
      text: string;
    };

export interface TimelineModifiedFile {
  path: string;
  addedLines: number;
  removedLines: number;
}

export interface TimelineTurn {
  turn: number;
  anchorSeq: number;
  status: 'running' | 'completed' | 'stopped' | 'failed';
  hasHumanInterruption: boolean;
  startedAtMs: number;
  endedAtMs: number | null;
  durationMs: number | null;
  userMessages: Array<{ seq: number; text: string }>;
  items: TimelineBodyItem[];
  modifiedFiles: TimelineModifiedFile[];
  summaryCategories: ProcessCategory[];
}

export function classifyToolCategory(toolName: string): ProcessCategory {
  const n = toolName.toLowerCase();
  if (n === 'read' || n === 'read_file' || n === 'read_image' || n === 'list_dir' || n === 'list') {
    return 'read';
  }
  if (n === 'grep' || n === 'glob' || n === 'find' || n === 'search' || n.includes('lsp')) {
    return 'search';
  }
  if (n === 'edit' || n === 'apply_patch' || n === 'patch' || n === 'replace') {
    return 'edit';
  }
  if (n === 'write' || n === 'write_file' || n === 'create_file') {
    return 'write';
  }
  if (n === 'bash' || n === 'shell' || n === 'exec' || n.includes('terminal')) {
    return 'commands';
  }
  if (n === 'run_code' || n.includes('ptc')) {
    return 'code';
  }
  if (n.includes('web') || n.includes('browser') || n.includes('fetch')) {
    return 'web';
  }
  if (n.includes('subagent') || n.includes('team')) {
    return 'subagents';
  }
  if (n.includes('plan') || n.includes('todo')) {
    return 'plan';
  }
  if (n.includes('memory') || n.includes('graph')) {
    return 'memory';
  }
  return 'tools';
}

function extractThinkingBlocks(payload: Record<string, unknown>): string {
  const data = (payload.data as Record<string, unknown> | undefined) ?? payload;
  const content = data.content;
  if (!Array.isArray(content)) return '';
  const parts: string[] = [];
  for (const block of content) {
    if (block && typeof block === 'object') {
      const b = block as Record<string, unknown>;
      if ((b.type === 'thinking' || b.type === 'reasoning') && typeof b.text === 'string') {
        if (b.text.trim()) parts.push(b.text.trim());
      }
    }
  }
  return parts.join('\n\n');
}

function extractTextFromBlocks(content: unknown): string {
  if (!Array.isArray(content)) return '';
  const parts: string[] = [];
  for (const block of content) {
    if (block && typeof block === 'object') {
      const b = block as Record<string, unknown>;
      if (typeof b.text === 'string' && b.text.trim()) {
        parts.push(b.text);
      } else if (typeof b.preview === 'string' && b.preview.trim()) {
        parts.push(b.preview);
      }
    }
  }
  return parts.join('\n').trim();
}

function summarizeCategories(tools: TimelineToolItem[]): ProcessCategory[] {
  const counts = new Map<ProcessCategory, { count: number; firstIdx: number }>();
  let idx = 0;
  const record = (t: TimelineToolItem): void => {
    const prev = counts.get(t.category);
    if (prev) {
      prev.count += 1;
    } else {
      counts.set(t.category, { count: 1, firstIdx: idx++ });
    }
    for (const sub of t.subCalls) {
      record(sub);
    }
  };
  for (const t of tools) record(t);
  return Array.from(counts.entries())
    .sort((a, b) => b[1].count - a[1].count || a[1].firstIdx - b[1].firstIdx)
    .map(([cat]) => cat)
    .slice(0, 3);
}

/**
 * Pure chronological event-sourced Timeline assembler.
 *
 * Consumes existing 3-frame wire state (`events`, `streaming`, `snapshot`) with
 * zero wire-protocol changes and outputs turn-grouped trajectories with merged
 * process groups, nested PTC sub-calls, reasoning disclosures, and diff summaries.
 */
export function assembleTimeline(
  events: readonly SessionEventDto[],
  streaming?: ActiveStreamState,
  snapshot?: SessionSnapshotDto,
): TimelineTurn[] {
  const cardByCallId = new Map<string, ToolCardDto>();
  if (snapshot) {
    for (const card of snapshot.tool_cards) {
      cardByCallId.set(card.call_id, card);
    }
  }

  const turns: TimelineTurn[] = [];
  const toolByCallId = new Map<string, TimelineToolItem>();
  const attachedCardIds = new Set<string>();
  const cursor: { activeTurn: TimelineTurn | null } = { activeTurn: null };
  let inferredTurnNum = 0;

  const ensureTurn = (turnNum: number, seq: number, ts: number): TimelineTurn => {
    if (cursor.activeTurn && (turnNum === 0 || cursor.activeTurn.turn === turnNum)) {
      return cursor.activeTurn;
    }
    const effectiveNum = turnNum > 0 ? turnNum : ++inferredTurnNum;
    inferredTurnNum = Math.max(inferredTurnNum, effectiveNum);
    const created: TimelineTurn = {
      turn: effectiveNum,
      anchorSeq: seq,
      status: 'running',
      hasHumanInterruption: false,
      startedAtMs: ts,
      endedAtMs: null,
      durationMs: null,
      userMessages: [],
      items: [],
      modifiedFiles: [],
      summaryCategories: [],
    };
    turns.push(created);
    cursor.activeTurn = created;
    return created;
  };

  const ensureProcessGroup = (turn: TimelineTurn, seq: number): TimelineProcessGroup => {
    const last = turn.items[turn.items.length - 1];
    if (last && last.kind === 'process_group') {
      return last;
    }
    const group: TimelineProcessGroup = {
      id: `pg-${turn.turn}-${seq}`,
      kind: 'process_group',
      running: false,
      categories: [],
      reasoning: [],
      tools: [],
    };
    turn.items.push(group);
    return group;
  };

  for (const ev of events) {
    const data = ((ev.payload?.data as Record<string, unknown> | undefined) ?? ev.payload ?? {}) as Record<
      string,
      unknown
    >;
    const evTurn = typeof data.turn === 'number' ? data.turn : 0;
    const evStep = typeof data.step === 'number' ? data.step : 0;

    switch (ev.event_type) {
      case 'turn_start': {
        ensureTurn(evTurn || inferredTurnNum + 1, ev.seq, ev.timestamp_ms);
        break;
      }
      case 'turn_end': {
        const turn = ensureTurn(evTurn, ev.seq, ev.timestamp_ms);
        turn.endedAtMs = ev.timestamp_ms;
        if (turn.startedAtMs > 0 && ev.timestamp_ms >= turn.startedAtMs) {
          turn.durationMs = ev.timestamp_ms - turn.startedAtMs;
        }
        const reason = String(data.reason ?? 'completed').toLowerCase();
        if (reason === 'aborted' || reason === 'cancelled') {
          turn.status = 'stopped';
        } else if (reason === 'error' || reason === 'refusal') {
          turn.status = 'failed';
        } else if (reason === 'awaiting_human') {
          turn.status = 'running';
        } else {
          turn.status = 'completed';
        }
        cursor.activeTurn = null;
        break;
      }
      case 'user_message': {
        // Start a fresh turn when previous turn already has assistant output or closed.
        const currentTurn = cursor.activeTurn;
        const shouldStartNew =
          !currentTurn ||
          currentTurn.status !== 'running' ||
          currentTurn.items.length > 0;
        const turn =
          shouldStartNew || !currentTurn
            ? ensureTurn(inferredTurnNum + 1, ev.seq, ev.timestamp_ms)
            : currentTurn;
        if (turn.items.length > 0) {
          turn.hasHumanInterruption = true;
        }
        turn.userMessages.push({ seq: ev.seq, text: ev.text ?? '' });
        break;
      }
      case 'system_message': {
        // Skip internal seq 0 static prompt boilerplate in chat timeline unless user-visible
        if (ev.seq === 0) break;
        const turn = ensureTurn(evTurn, ev.seq, ev.timestamp_ms);
        if (ev.text && ev.text.trim()) {
          turn.items.push({ id: `sys-${ev.seq}`, kind: 'system', seq: ev.seq, text: ev.text });
        }
        break;
      }
      case 'inbox_spliced': {
        const turn = ensureTurn(evTurn, ev.seq, ev.timestamp_ms);
        turn.hasHumanInterruption = true;
        const inserted = Array.isArray(data.inserted) ? data.inserted : [];
        const txt = inserted
          .map((item) =>
            item && typeof item === 'object' ? String((item as Record<string, unknown>).text ?? '') : '',
          )
          .filter(Boolean)
          .join('\n');
        if (txt) {
          turn.items.push({ id: `steer-${ev.seq}`, kind: 'steer', seq: ev.seq, text: txt });
        }
        break;
      }
      case 'compaction_summary': {
        const turn = ensureTurn(evTurn, ev.seq, ev.timestamp_ms);
        const shadowed = typeof data.shadowed_tokens === 'number' ? data.shadowed_tokens : 0;
        turn.items.push({
          id: `compact-${ev.seq}`,
          kind: 'compaction',
          seq: ev.seq,
          shadowedTokens: shadowed,
        });
        break;
      }
      case 'tool_call': {
        const turn = ensureTurn(evTurn, ev.seq, ev.timestamp_ms);
        const callId = String(data.call_id ?? `call-${ev.seq}`);
        const name = String(data.name ?? 'tool');
        const rawArguments = typeof data.raw_arguments === 'string' ? data.raw_arguments : undefined;
        const card = cardByCallId.get(callId);
        if (card) attachedCardIds.add(callId);

        const group = ensureProcessGroup(turn, ev.seq);
        const toolItem: TimelineToolItem = {
          callId,
          name,
          category: classifyToolCategory(name),
          turn: turn.turn,
          step: evStep,
          status:
            card?.status === 'succeeded'
              ? 'succeeded'
              : card?.status === 'failed' || card?.is_error
                ? 'failed'
                : 'running',
          isError: Boolean(card?.is_error),
          rawArguments,
          card,
          subCalls: [],
        };
        toolByCallId.set(callId, toolItem);
        group.tools.push(toolItem);
        break;
      }
      case 'tool_result': {
        const callId = String(data.call_id ?? '');
        const isError = Boolean(data.is_error);
        const outputPreview = extractTextFromBlocks(data.content);
        const existing = toolByCallId.get(callId);
        if (existing) {
          existing.status = isError ? 'failed' : 'succeeded';
          existing.isError = isError;
          if (outputPreview) existing.outputPreview = outputPreview;
          const card = cardByCallId.get(callId);
          if (card) {
            existing.card = card;
            attachedCardIds.add(callId);
          }
        }
        break;
      }
      case 'tool_ptc_dispatch': {
        const parentCallId = String(data.parent_call_id ?? '');
        const subCallId = String(data.sub_call_id ?? `sub-${ev.seq}`);
        const name = String(data.name ?? 'tool');
        const isError = Boolean(data.is_error);
        const subItem: TimelineToolItem = {
          callId: subCallId,
          name,
          category: classifyToolCategory(name),
          turn: evTurn,
          step: evStep,
          status: isError ? 'failed' : 'succeeded',
          isError,
          outputPreview: extractTextFromBlocks(data.content),
          subCalls: [],
        };
        const parent = toolByCallId.get(parentCallId);
        if (parent) {
          parent.subCalls.push(subItem);
        }
        break;
      }
      case 'assistant_message': {
        const turn = ensureTurn(evTurn, ev.seq, ev.timestamp_ms);
        const thinking = extractThinkingBlocks(ev.payload);
        if (thinking) {
          const group = ensureProcessGroup(turn, ev.seq);
          group.reasoning.push({ id: `think-${ev.seq}`, text: thinking, streaming: false });
        }
        const text = (ev.text ?? '').trim();
        if (text) {
          turn.items.push({
            id: `asst-${ev.seq}`,
            kind: 'assistant_reply',
            seq: ev.seq,
            text: ev.text ?? '',
            streaming: false,
          });
        }
        break;
      }
      default:
        break;
    }
  }

  // Attach any projection tool_cards whose raw tool_call events were compacted or absent
  if (snapshot) {
    for (const card of snapshot.tool_cards) {
      if (attachedCardIds.has(card.call_id)) continue;
      let targetTurn = turns.find((t) => t.turn === card.turn) ?? turns[turns.length - 1];
      if (!targetTurn) {
        targetTurn = ensureTurn(card.turn || 1, 0, 0);
      }
      const group = ensureProcessGroup(targetTurn, card.step);
      group.tools.push({
        callId: card.call_id,
        name: card.name,
        category: classifyToolCategory(card.name),
        turn: card.turn,
        step: card.step,
        status:
          card.status === 'succeeded'
            ? 'succeeded'
            : card.status === 'failed' || card.is_error
              ? 'failed'
              : 'running',
        isError: card.is_error,
        card,
        subCalls: [],
      });
    }
  }

  // Merge active streaming state into the latest turn without flickering
  if (streaming && (streaming.active || streaming.text || streaming.thinking)) {
    const turn =
      turns.find((t) => t.turn === streaming.turn) ??
      turns[turns.length - 1] ??
      ensureTurn(streaming.turn || 1, 0, Date.now());
    turn.status = 'running';

    if (streaming.thinking.trim()) {
      const group = ensureProcessGroup(turn, 999_999);
      group.running = streaming.active;
      group.reasoning.push({
        id: `think-stream-${streaming.turn}-${streaming.step}`,
        text: streaming.thinking,
        streaming: streaming.active,
      });
    }

    for (const [callId, delta] of Object.entries(streaming.toolCallDeltas)) {
      if (!toolByCallId.has(callId)) {
        const group = ensureProcessGroup(turn, 999_998);
        group.running = streaming.active;
        group.tools.push({
          callId,
          name: 'tool',
          category: 'tools',
          turn: streaming.turn,
          step: streaming.step,
          status: 'preparing',
          isError: false,
          rawArguments: delta,
          subCalls: [],
        });
      }
    }

    if (streaming.text || streaming.active) {
      turn.items.push({
        id: `stream-${streaming.turn}-${streaming.step}`,
        kind: 'assistant_reply',
        seq: Number.MAX_SAFE_INTEGER,
        text: streaming.text || '...',
        streaming: streaming.active,
      });
    }
  }

  // Finalize process group summaries, turn status, and modified file rollups
  for (let i = 0; i < turns.length; i += 1) {
    const turn = turns[i];
    const isLastTurn = i === turns.length - 1;
    if (turn.status === 'running' && (!isLastTurn || !streaming?.active)) {
      const hasAnyReply = turn.items.some((it) => it.kind === 'assistant_reply' && !it.streaming);
      if (hasAnyReply && !snapshot?.pending_hitl_calls.length) {
        turn.status = 'completed';
      }
    }

    const allTools: TimelineToolItem[] = [];
    const diffMap = new Map<string, TimelineModifiedFile>();

    for (const item of turn.items) {
      if (item.kind !== 'process_group') continue;
      item.categories = summarizeCategories(item.tools);
      item.running =
        turn.status === 'running' &&
        (item.tools.some((t) => t.status === 'running' || t.status === 'preparing') ||
          item.reasoning.some((r) => r.streaming));
      for (const tool of item.tools) {
        allTools.push(tool);
        if (tool.card?.view?.card === 'diff') {
          const prev = diffMap.get(tool.card.view.path);
          diffMap.set(tool.card.view.path, {
            path: tool.card.view.path,
            addedLines: (prev?.addedLines ?? 0) + tool.card.view.added_lines,
            removedLines: (prev?.removedLines ?? 0) + tool.card.view.removed_lines,
          });
        }
      }
    }

    turn.summaryCategories = summarizeCategories(allTools);
    turn.modifiedFiles = Array.from(diffMap.values());
  }

  return turns;
}
