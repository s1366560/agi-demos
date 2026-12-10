import type { SessionEventDto } from '@/generated/SessionEventDto';
import type { SessionSnapshotDto } from '@/generated/SessionSnapshotDto';
import type { ToolCardDto } from '@/generated/ToolCardDto';
import type {
  ActiveStreamState,
  PendingUserInput,
  ResolvingApproval,
} from '@/stores/sessionStore';

import {
  classifyToolCategory,
  extractAssistantText,
  extractQueuedInputText,
  extractTextFromBlocks,
  extractThinkingFromEvent,
  extractToolCardViewFromMeta,
  extractToolErrorInfo,
  extractUserContent,
  mergeUsage,
  normalizeHitlDecision,
  parseHitlResolution,
  parseTokenUsage,
  stripMarkdownPreview,
  summarizeCategories,
  type HitlDecisionKind,
  type ParsedHitlResolution,
  type ProcessCategory,
  type TimelineBodyItem,
  type TimelineContextItem,
  type TimelineModifiedFile,
  type TimelineProcessEntry,
  type TimelineProcessGroup,
  type TimelineReasoningItem,
  type TimelineToolItem,
  type TimelineToolStatus,
  type TimelineTurn,
  type TimelineTurnTrigger,
  type TimelineUserMessage,
} from '@/timeline/timelineExtractors';

export {
  classifyToolCategory,
  type HitlDecisionKind,
  type ProcessCategory,
  type TimelineBodyItem,
  type TimelineContextItem,
  type TimelineModifiedFile,
  type TimelineProcessEntry,
  type TimelineProcessGroup,
  type TimelineReasoningItem,
  type TimelineToolItem,
  type TimelineToolStatus,
  type TimelineTurn,
  type TimelineTurnTrigger,
  type TimelineUserMessage,
};

function unwrapPayloadData(ev: SessionEventDto): Record<string, unknown> {
  return ((ev.payload?.data as Record<string, unknown> | undefined) ??
    ev.payload ??
    {}) as Record<string, unknown>;
}

function peekTurnOpensWithHitlResolution(
  events: readonly SessionEventDto[],
  turnStartIdx: number,
  hasPendingResolving: boolean,
): boolean {
  for (let j = turnStartIdx + 1; j < events.length; j += 1) {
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
      const parsed = parseHitlResolution(source, text);
      if (parsed) return true;
      const sourceKind = typeof source?.kind === 'string' ? source.kind : 'user';
      if (sourceKind === 'user') return false;
    }
  }
  return hasPendingResolving;
}

function settleToolsInTurn(
  turn: TimelineTurn,
  fromStatuses: readonly TimelineToolStatus[],
  toStatus: TimelineToolStatus,
  opts?: { markAborted?: boolean; markError?: boolean },
): void {
  for (const item of turn.items) {
    if (item.kind !== 'process_group') continue;
    item.tools = item.tools.filter((t) => t.status !== 'preparing');
    item.entries = item.entries.filter(
      (e) => !(e.kind === 'tool' && e.item.status === 'preparing'),
    );
    for (const tool of item.tools) {
      if (fromStatuses.includes(tool.status)) {
        tool.status = toStatus;
        if (opts?.markAborted) tool.isAborted = true;
        if (opts?.markError) tool.isError = true;
      }
    }
  }
}

function applyHitlResolutionToTools(
  turn: TimelineTurn,
  toolByCallId: ReadonlyMap<string, TimelineToolItem>,
  resolution: ParsedHitlResolution,
): void {
  let target: TimelineToolItem | undefined = resolution.callId
    ? toolByCallId.get(resolution.callId)
    : undefined;
  if (!target) {
    for (let i = turn.items.length - 1; i >= 0; i -= 1) {
      const item = turn.items[i];
      if (item.kind !== 'process_group') continue;
      for (let j = item.tools.length - 1; j >= 0; j -= 1) {
        if (item.tools[j].status === 'awaiting_human') {
          target = item.tools[j];
          break;
        }
      }
      if (target) break;
    }
  }
  if (!target) return;
  target.hitlDecision = resolution.decision;
  target.isError = false;
  target.status = resolution.decision === 'deny' ? 'stopped' : 'succeeded';
  if (resolution.decision === 'deny') {
    target.isAborted = true;
  }
}

/**
 * Pure chronological event-sourced Timeline assembler aligned 1:1 with
 * `deepseek-harness` (`ui-chat/process-groups.ts` + `ui-conversation/message.ts`)
 * and DeepSeek Web UI multi-turn + HITL interaction semantics.
 *
 * Strictly preserves chronological interleaving between process groups,
 * intermediate/final assistant replies, HITL approval pauses & continuations,
 * mid-turn steering inputs, and terminal status nodes without dropping
 * persisted reasoning or leaving zombie streaming/awaiting state.
 */
export function assembleTimeline(
  events: readonly SessionEventDto[],
  streaming?: ActiveStreamState,
  snapshot?: SessionSnapshotDto,
  pendingInputs?: readonly PendingUserInput[],
  resolvingApprovals?: Readonly<Record<string, ResolvingApproval>>,
): TimelineTurn[] {
  const cardByCallId = new Map<string, ToolCardDto>();
  if (snapshot) {
    for (const card of snapshot.tool_cards) {
      cardByCallId.set(card.call_id, card);
    }
  }

  const turns: TimelineTurn[] = [];
  const toolByCallId = new Map<string, TimelineToolItem>();
  const toolOwnerTurnByCallId = new Map<string, TimelineTurn>();
  const attachedCardIds = new Set<string>();
  const absorbedTurnMap = new Map<number, TimelineTurn>();
  const stepStartTsByKey = new Map<string, number>();
  const resolvedCallIds = new Set<string>();
  const turnHasExplicitLifecycle = new WeakSet<TimelineTurn>();
  const cursor: { activeTurn: TimelineTurn | null } = { activeTurn: null };
  let inferredTurnNum = 0;

  // Track committed user_message ids & texts so LoopDriver's audit `inbox_spliced`
  // events (both pre-turn `next_turn` and mid-turn `next_step`) never duplicate durable messages.
  const userMessageTextsBySeq = new Map<number, string>();
  const committedMessageIds = new Set<string>();
  for (let i = 0; i < events.length; i += 1) {
    const ev = events[i];
    if (ev.event_type === 'user_message') {
      const data = unwrapPayloadData(ev);
      if (typeof data.message_id === 'string' && data.message_id) {
        committedMessageIds.add(data.message_id);
      }
      const source = data.source as Record<string, unknown> | undefined;
      const sourceKind = typeof source?.kind === 'string' ? source.kind : 'user';
      if (sourceKind === 'user') {
        const extracted = extractUserContent(data, ev.text).text;
        if (!parseHitlResolution(source, extracted)) {
          userMessageTextsBySeq.set(i, extracted);
        }
      }
    }
  }

  const nextUniqueTurnNum = (requested: number): number => {
    let candidate = requested > 0 ? requested : inferredTurnNum + 1;
    while (turns.some((t) => t.turn === candidate)) {
      candidate += 1;
    }
    inferredTurnNum = Math.max(inferredTurnNum, candidate);
    return candidate;
  };

  const ensureTurn = (
    turnNum: number,
    seq: number,
    ts: number,
    explicitLifecycle = false,
  ): TimelineTurn => {
    if (turnNum > 0) {
      const absorbed = absorbedTurnMap.get(turnNum);
      if (absorbed) {
        if (explicitLifecycle) turnHasExplicitLifecycle.add(absorbed);
        cursor.activeTurn = absorbed;
        return absorbed;
      }
    }
    if (cursor.activeTurn && (turnNum === 0 || cursor.activeTurn.turn === turnNum)) {
      if (explicitLifecycle) turnHasExplicitLifecycle.add(cursor.activeTurn);
      return cursor.activeTurn;
    }
    if (cursor.activeTurn && cursor.activeTurn.status === 'running') {
      cursor.activeTurn.status = 'completed';
      settleToolsInTurn(cursor.activeTurn, ['running', 'preparing'], 'stopped');
    }
    const effectiveNum = nextUniqueTurnNum(turnNum);
    const created: TimelineTurn = {
      turn: effectiveNum,
      anchorSeq: seq,
      status: 'running',
      endReason: null,
      hasHumanInterruption: false,
      startedAtMs: ts,
      endedAtMs: null,
      durationMs: null,
      userMessages: [],
      items: [],
      modifiedFiles: [],
      summaryCategories: [],
      usage: null,
      previewPrompt: '',
      previewResponse: '',
    };
    if (explicitLifecycle) turnHasExplicitLifecycle.add(created);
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
      contexts: [],
      entries: [],
    };
    turn.items.push(group);
    return group;
  };

  for (let evIdx = 0; evIdx < events.length; evIdx += 1) {
    const ev = events[evIdx];
    const data = unwrapPayloadData(ev);
    const evTurn = typeof data.turn === 'number' ? data.turn : 0;
    const evStep = typeof data.step === 'number' ? data.step : 0;

    switch (ev.event_type) {
      case 'turn_start': {
        const lastTurn = turns[turns.length - 1];
        if (lastTurn && lastTurn.status === 'awaiting_human') {
          const hasPendingResolving = Boolean(
            resolvingApprovals && Object.keys(resolvingApprovals).length > 0,
          );
          const hitlContinuation = peekTurnOpensWithHitlResolution(
            events,
            evIdx,
            hasPendingResolving,
          );
          if (hitlContinuation) {
            if (evTurn > 0) {
              absorbedTurnMap.set(evTurn, lastTurn);
              inferredTurnNum = Math.max(inferredTurnNum, evTurn);
            }
            lastTurn.status = 'running';
            lastTurn.endedAtMs = null;
            lastTurn.endReason = null;
            turnHasExplicitLifecycle.add(lastTurn);
            cursor.activeTurn = lastTurn;
            break;
          }
          // User moved on to a fresh prompt without resolving the paused HITL card:
          // settle the paused turn cleanly so it never lingers as awaiting_human.
          lastTurn.status = 'stopped';
          settleToolsInTurn(lastTurn, ['awaiting_human', 'running', 'preparing'], 'stopped', {
            markAborted: true,
          });
        }
        ensureTurn(evTurn || inferredTurnNum + 1, ev.seq, ev.timestamp_ms, true);
        break;
      }
      case 'step_start': {
        if (evTurn > 0 && evStep > 0 && ev.timestamp_ms > 0) {
          stepStartTsByKey.set(`${evTurn}:${evStep}`, ev.timestamp_ms);
        }
        break;
      }
      case 'turn_end':
      case 'turn_ended': {
        const turn =
          (evTurn > 0 ? absorbedTurnMap.get(evTurn) : undefined) ??
          ensureTurn(evTurn, ev.seq, ev.timestamp_ms);
        turn.endedAtMs = ev.timestamp_ms;
        if (turn.startedAtMs > 0 && ev.timestamp_ms >= turn.startedAtMs) {
          turn.durationMs = ev.timestamp_ms - turn.startedAtMs;
        }
        const reason = String(data.reason ?? 'completed').toLowerCase();
        turn.endReason = reason;
        if (reason === 'aborted' || reason === 'cancelled') {
          turn.status = 'stopped';
          settleToolsInTurn(turn, ['running', 'preparing', 'awaiting_human'], 'stopped', {
            markAborted: true,
          });
        } else if (reason === 'error' || reason === 'refusal') {
          turn.status = 'failed';
          settleToolsInTurn(turn, ['running', 'preparing', 'awaiting_human'], 'failed', {
            markError: true,
          });
          const errMsg =
            typeof data.message === 'string' && data.message.trim()
              ? data.message.trim()
              : typeof data.error === 'string' && data.error.trim()
                ? data.error.trim()
                : '';
          turn.items.push({
            id: `turn-err-${ev.seq}`,
            kind: 'turn_error',
            seq: ev.seq,
            message: errMsg,
            reason: reason === 'refusal' ? 'refusal' : 'error',
          });
        } else if (reason === 'awaiting_human') {
          turn.status = 'awaiting_human';
        } else if (reason === 'max_steps') {
          turn.status = 'completed';
          turn.items.push({
            id: `turn-max-${ev.seq}`,
            kind: 'turn_max_tokens',
            seq: ev.seq,
            reason: 'max_steps',
          });
        } else {
          turn.status = 'completed';
        }
        // Always release activeTurn cursor on turn_end (including awaiting_human)
        // so unrelated future turns never accidentally splice into this turn.
        cursor.activeTurn = null;
        break;
      }
      case 'user_message': {
        const source = data.source as Record<string, unknown> | undefined;
        const sourceKind = typeof source?.kind === 'string' ? source.kind : 'user';
        const { text, images } = extractUserContent(data, ev.text);

        if (sourceKind === 'compaction_checkpoint') {
          break;
        }

        const hitlResolution = parseHitlResolution(source, text);
        if (hitlResolution) {
          const lastTurn = turns[turns.length - 1];
          const targetTurn =
            cursor.activeTurn ??
            (lastTurn && lastTurn.status === 'awaiting_human'
              ? lastTurn
              : ensureTurn(evTurn, ev.seq, ev.timestamp_ms));
          cursor.activeTurn = targetTurn;
          if (targetTurn.status === 'awaiting_human') {
            targetTurn.status = 'running';
            targetTurn.endedAtMs = null;
            targetTurn.endReason = null;
          }
          if (hitlResolution.callId) {
            resolvedCallIds.add(hitlResolution.callId);
          }
          applyHitlResolutionToTools(targetTurn, toolByCallId, hitlResolution);
          targetTurn.items.push({
            id: `hitl-res-${ev.seq}`,
            kind: 'hitl_resolution',
            seq: ev.seq,
            callId: hitlResolution.callId,
            toolName: hitlResolution.toolName,
            decision: hitlResolution.decision,
            detail: hitlResolution.detail,
            timestampMs: ev.timestamp_ms,
          });
          break;
        }

        if (sourceKind === 'injected') {
          const turn = ensureTurn(evTurn, ev.seq, ev.timestamp_ms);
          if (text) {
            const group = ensureProcessGroup(turn, ev.seq);
            const ctxItem: TimelineContextItem = {
              id: `ctx-${ev.seq}`,
              seq: ev.seq,
              producer: typeof source?.producer === 'string' ? source.producer : 'system',
              text,
            };
            group.contexts.push(ctxItem);
            group.entries.push({ kind: 'context', item: ctxItem });
          }
          break;
        }

        if (sourceKind === 'subagent_settled' || sourceKind === 'agent_message') {
          const current = cursor.activeTurn;
          const atTurnStart =
            !current ||
            current.status !== 'running' ||
            (current.userMessages.length === 0 && current.items.length === 0 && !current.trigger);
          if (atTurnStart) {
            const turn =
              current && current.status === 'running'
                ? current
                : ensureTurn(evTurn || inferredTurnNum + 1, ev.seq, ev.timestamp_ms);
            turn.trigger = {
              seq: ev.seq,
              kind: sourceKind,
              senderSessionId:
                typeof source?.sender_session_id === 'string' ? source.sender_session_id : '',
              summary:
                typeof source?.summary === 'string' && source.summary.trim()
                  ? source.summary.trim()
                  : text.slice(0, 140),
              stopReason: typeof source?.stop_reason === 'string' ? source.stop_reason : undefined,
              text,
              timestampMs: ev.timestamp_ms,
            };
          } else {
            const group = ensureProcessGroup(current, ev.seq);
            const ctxItem: TimelineContextItem = {
              id: `ctx-${ev.seq}`,
              seq: ev.seq,
              producer: sourceKind,
              text,
            };
            group.contexts.push(ctxItem);
            group.entries.push({ kind: 'context', item: ctxItem });
          }
          break;
        }

        // Standard human input (`sourceKind === 'user'`)
        const currentTurn = cursor.activeTurn;
        if (currentTurn && currentTurn.status === 'running') {
          if (currentTurn.items.length === 0 && !currentTurn.trigger) {
            currentTurn.userMessages.push({
              seq: ev.seq,
              text,
              images,
              timestampMs: ev.timestamp_ms,
            });
          } else if (turnHasExplicitLifecycle.has(currentTurn)) {
            currentTurn.hasHumanInterruption = true;
            currentTurn.items.push({
              id: `steer-${ev.seq}`,
              kind: 'steering',
              seq: ev.seq,
              text,
              images,
              timestampMs: ev.timestamp_ms,
            });
          } else {
            currentTurn.status = 'completed';
            cursor.activeTurn = null;
            const nextTurn = ensureTurn(inferredTurnNum + 1, ev.seq, ev.timestamp_ms);
            nextTurn.userMessages.push({
              seq: ev.seq,
              text,
              images,
              timestampMs: ev.timestamp_ms,
            });
          }
        } else {
          const nextTurn = ensureTurn(inferredTurnNum + 1, ev.seq, ev.timestamp_ms);
          nextTurn.userMessages.push({
            seq: ev.seq,
            text,
            images,
            timestampMs: ev.timestamp_ms,
          });
        }
        break;
      }
      case 'system_message': {
        if (ev.seq === 0) break;
        const turn = ensureTurn(evTurn, ev.seq, ev.timestamp_ms);
        if (ev.text && ev.text.trim()) {
          turn.items.push({ id: `sys-${ev.seq}`, kind: 'system', seq: ev.seq, text: ev.text });
        }
        break;
      }
      case 'inbox_spliced': {
        const target = typeof data.target === 'string' ? data.target : '';
        if (target === 'next_turn') break;
        const inserted = Array.isArray(data.inserted) ? data.inserted : [];
        if (inserted.length === 0) break;

        const uncommitted = inserted.filter((item) => {
          if (!item || typeof item !== 'object') return false;
          const mid = (item as Record<string, unknown>).message_id;
          return !(typeof mid === 'string' && committedMessageIds.has(mid));
        });
        const txt = uncommitted.map(extractQueuedInputText).filter(Boolean).join('\n');
        if (!txt) break;

        let matchedByUpcomingUserMessage = false;
        for (let look = evIdx + 1; look < Math.min(events.length, evIdx + 8); look += 1) {
          if (events[look].event_type === 'turn_end') break;
          const upcomingText = userMessageTextsBySeq.get(look);
          if (upcomingText !== undefined && upcomingText === txt) {
            matchedByUpcomingUserMessage = true;
            break;
          }
        }
        if (!matchedByUpcomingUserMessage) {
          const turn = ensureTurn(evTurn, ev.seq, ev.timestamp_ms);
          turn.hasHumanInterruption = true;
          turn.items.push({
            id: `steer-${ev.seq}`,
            kind: 'steering',
            seq: ev.seq,
            text: txt,
            images: [],
            timestampMs: ev.timestamp_ms,
          });
        }
        break;
      }
      case 'compaction_summary': {
        const turn = ensureTurn(evTurn, ev.seq, ev.timestamp_ms);
        const shadowed = typeof data.shadowed_tokens === 'number' ? data.shadowed_tokens : 0;
        const summary = typeof data.summary === 'string' ? data.summary : undefined;
        turn.items.push({
          id: `compact-${ev.seq}`,
          kind: 'compaction',
          seq: ev.seq,
          shadowedTokens: shadowed,
          summary,
        });
        break;
      }
      case 'tool_call': {
        const turn = ensureTurn(evTurn, ev.seq, ev.timestamp_ms);
        const callId = String(data.call_id ?? `call-${ev.seq}`);
        const name = String(data.name ?? 'tool');
        const rawArguments =
          typeof data.raw_arguments === 'string' ? data.raw_arguments : undefined;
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
          startedAtMs: ev.timestamp_ms,
          subCalls: [],
        };
        toolByCallId.set(callId, toolItem);
        toolOwnerTurnByCallId.set(callId, turn);
        group.tools.push(toolItem);
        group.entries.push({ kind: 'tool', item: toolItem });
        break;
      }
      case 'tool_result': {
        const callId = String(data.call_id ?? '');
        const isError = Boolean(data.is_error);
        const errInfo = extractToolErrorInfo(data);
        const isHitlPause =
          errInfo.code === 'APPROVAL_REQUIRED' || errInfo.code === 'AWAITING_HUMAN';
        const outputPreview = extractTextFromBlocks(data.content) || (ev.text ?? '');
        const existing = toolByCallId.get(callId);
        if (existing) {
          if (isHitlPause) {
            existing.status = 'awaiting_human';
            existing.isError = false;
            existing.hitlReason = errInfo.reason || outputPreview || undefined;
          } else {
            existing.status = isError ? 'failed' : 'succeeded';
            existing.isError = isError;
          }
          existing.endedAtMs = ev.timestamp_ms;
          if (existing.startedAtMs && ev.timestamp_ms >= existing.startedAtMs) {
            existing.durationMs = ev.timestamp_ms - existing.startedAtMs;
          }
          if (outputPreview) existing.outputPreview = outputPreview;
          const card = cardByCallId.get(callId);
          if (card) {
            existing.card = card;
            attachedCardIds.add(callId);
          } else {
            const liveView = extractToolCardViewFromMeta(data.meta);
            if (liveView) {
              existing.card = {
                call_id: callId,
                name: existing.name,
                turn: existing.turn,
                step: existing.step,
                status: isError && !isHitlPause ? 'failed' : 'succeeded',
                is_error: isError && !isHitlPause,
                view: liveView,
              };
            }
          }
        }
        break;
      }
      case 'tool_ptc_dispatch': {
        const parentCallId = String(data.parent_call_id ?? '');
        const subCallId = String(data.sub_call_id ?? `sub-${ev.seq}`);
        const name = String(data.name ?? 'tool');
        const isError = Boolean(data.is_error);
        const rawArguments =
          typeof data.raw_arguments === 'string'
            ? data.raw_arguments
            : typeof data.arguments === 'string'
              ? data.arguments
              : undefined;
        const subItem: TimelineToolItem = {
          callId: subCallId,
          name,
          category: classifyToolCategory(name),
          turn: evTurn,
          step: evStep,
          status: isError ? 'failed' : 'succeeded',
          isError,
          rawArguments,
          outputPreview: extractTextFromBlocks(data.content) || (ev.text ?? undefined),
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
        const thinking = extractThinkingFromEvent(ev.payload);
        if (thinking) {
          const group = ensureProcessGroup(turn, ev.seq);
          const stepStartMs =
            evTurn > 0 && evStep > 0 ? stepStartTsByKey.get(`${evTurn}:${evStep}`) : undefined;
          const durationMs =
            stepStartMs && ev.timestamp_ms > stepStartMs
              ? ev.timestamp_ms - stepStartMs
              : undefined;
          const reasoningItem: TimelineReasoningItem = {
            id: `think-${ev.seq}`,
            text: thinking,
            streaming: false,
            durationMs,
            seq: ev.seq,
          };
          group.reasoning.push(reasoningItem);
          group.entries.push({ kind: 'reasoning', item: reasoningItem });
        }

        const usage = parseTokenUsage(data.usage);
        turn.usage = mergeUsage(turn.usage, usage);

        const toolCalls = Array.isArray(data.tool_calls) ? data.tool_calls : [];
        const stopReason =
          typeof data.stop_reason === 'string' ? data.stop_reason.toLowerCase() : '';
        const text = extractAssistantText(data, ev.text);

        if (text.trim()) {
          turn.items.push({
            id: `asst-${ev.seq}`,
            kind: 'assistant_reply',
            seq: ev.seq,
            text,
            streaming: false,
            hasToolCalls: toolCalls.length > 0,
            isFinalAnswer: false,
            interrupted: Boolean(data.interrupted) || stopReason === 'aborted',
            timestampMs: ev.timestamp_ms,
            usage,
          });
        }

        if (stopReason === 'max_tokens') {
          turn.items.push({
            id: `maxtok-${ev.seq}`,
            kind: 'turn_max_tokens',
            seq: ev.seq,
            reason: 'max_tokens',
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
      let targetTurn =
        absorbedTurnMap.get(card.turn) ??
        turns.find((t) => t.turn === card.turn) ??
        turns[turns.length - 1];
      if (!targetTurn) {
        targetTurn = ensureTurn(card.turn || 1, 0, 0);
      }
      const isPendingHitl = snapshot.pending_hitl_calls.includes(card.call_id);
      const group = ensureProcessGroup(targetTurn, card.step);
      const toolItem: TimelineToolItem = {
        callId: card.call_id,
        name: card.name,
        category: classifyToolCategory(card.name),
        turn: targetTurn.turn,
        step: card.step,
        status: isPendingHitl
          ? 'awaiting_human'
          : card.status === 'succeeded'
            ? 'succeeded'
            : card.status === 'failed' || card.is_error
              ? 'failed'
              : 'running',
        isError: !isPendingHitl && card.is_error,
        card,
        subCalls: [],
      };
      toolByCallId.set(card.call_id, toolItem);
      toolOwnerTurnByCallId.set(card.call_id, targetTurn);
      group.tools.push(toolItem);
      group.entries.push({ kind: 'tool', item: toolItem });
    }
  }

  // Merge optimistic resolving HITL approvals BEFORE streaming so clicking Approve/Deny/Answer
  // immediately transitions the paused turn to running without flashing stale cards or jumping turns.
  const resolvingList = resolvingApprovals ? Object.values(resolvingApprovals) : [];
  for (const rec of resolvingList) {
    if (resolvedCallIds.has(rec.callId)) continue;
    const decision = normalizeHitlDecision(rec.decision);
    if (!decision) continue;
    const targetTurn =
      toolOwnerTurnByCallId.get(rec.callId) ??
      [...turns].reverse().find((t) => t.status === 'awaiting_human') ??
      turns[turns.length - 1];
    if (!targetTurn) continue;
    const parsed: ParsedHitlResolution = {
      decision,
      callId: rec.callId,
      toolName: rec.toolName,
      detail: rec.text?.trim() || undefined,
    };
    applyHitlResolutionToTools(targetTurn, toolByCallId, parsed);
    targetTurn.status = 'running';
    targetTurn.endedAtMs = null;
    targetTurn.endReason = null;
    targetTurn.items.push({
      id: `hitl-res-opt-${rec.callId}`,
      kind: 'hitl_resolution',
      seq: Number.MAX_SAFE_INTEGER - 2,
      callId: rec.callId,
      toolName: rec.toolName,
      decision,
      detail: decision === 'answer' ? rec.text?.trim() || undefined : undefined,
      timestampMs: rec.startedAtMs,
      pending: true,
    });
  }

  // Merge optimistic pending user inputs BEFORE streaming so a new turn's user bubble
  // is ALWAYS anchored before its incoming stream frames (never flipped below the reply).
  if (pendingInputs && pendingInputs.length > 0) {
    for (const pending of pendingInputs) {
      if (pending.placement === 'turn') {
        const lastTurn = turns[turns.length - 1];
        if (
          lastTurn &&
          lastTurn.status === 'running' &&
          lastTurn.userMessages.length === 0 &&
          !lastTurn.trigger
        ) {
          lastTurn.userMessages.push({
            seq: Number.MAX_SAFE_INTEGER - 1,
            text: pending.text,
            images: pending.attachmentIds,
            timestampMs: pending.createdAtMs,
            pending: true,
            pendingId: pending.id,
          });
        } else {
          if (lastTurn && lastTurn.status === 'awaiting_human') {
            lastTurn.status = 'stopped';
            settleToolsInTurn(lastTurn, ['awaiting_human', 'running', 'preparing'], 'stopped', {
              markAborted: true,
            });
          }
          const pendingTurnNum = nextUniqueTurnNum((turns[turns.length - 1]?.turn ?? 0) + 1);
          const pendingTurn: TimelineTurn = {
            turn: pendingTurnNum,
            anchorSeq: Number.MAX_SAFE_INTEGER - 1,
            status: 'running',
            endReason: null,
            hasHumanInterruption: false,
            startedAtMs: pending.createdAtMs,
            endedAtMs: null,
            durationMs: null,
            userMessages: [
              {
                seq: Number.MAX_SAFE_INTEGER - 1,
                text: pending.text,
                images: pending.attachmentIds,
                timestampMs: pending.createdAtMs,
                pending: true,
                pendingId: pending.id,
              },
            ],
            items: [],
            modifiedFiles: [],
            summaryCategories: [],
            usage: null,
            previewPrompt: stripMarkdownPreview(pending.text, 120),
            previewResponse: '',
          };
          turns.push(pendingTurn);
        }
      }
    }
  }

  // Merge active streaming state into its exact owning turn without ever resurrecting finished turns
  if (streaming && streaming.active) {
    const absorbed = streaming.turn > 0 ? absorbedTurnMap.get(streaming.turn) : undefined;
    const exactRunning =
      absorbed && (absorbed.status === 'running' || absorbed.status === 'awaiting_human')
        ? absorbed
        : turns.find((t) => t.turn === streaming.turn && t.status === 'running');
    const lastTurn = turns[turns.length - 1];
    const canAttachLastRunning =
      lastTurn &&
      lastTurn.status === 'running' &&
      (streaming.turn === 0 ||
        lastTurn.turn === streaming.turn ||
        lastTurn.userMessages.some((u) => Boolean(u.pending)) ||
        resolvingList.length > 0);

    const turn =
      exactRunning ??
      (canAttachLastRunning
        ? lastTurn
        : ensureTurn(streaming.turn || inferredTurnNum + 1, 0, streaming.startedAtMs ?? Date.now()));
    turn.status = 'running';

    if (streaming.thinking.trim()) {
      const group = ensureProcessGroup(turn, 999_999);
      const thinkingStillActive = !streaming.thinkingEndedAtMs && !streaming.text;
      if (thinkingStillActive) group.running = true;
      const thinkingDurationMs =
        streaming.thinkingStartedAtMs && streaming.thinkingEndedAtMs
          ? Math.max(0, streaming.thinkingEndedAtMs - streaming.thinkingStartedAtMs)
          : undefined;
      const reasoningItem: TimelineReasoningItem = {
        id: `think-stream-${streaming.turn}-${streaming.step}`,
        text: streaming.thinking,
        streaming: thinkingStillActive,
        startedAtMs: streaming.thinkingStartedAtMs,
        durationMs: thinkingDurationMs,
      };
      group.reasoning.push(reasoningItem);
      group.entries.push({ kind: 'reasoning', item: reasoningItem });
    }

    const activeCalls = streaming.toolCalls
      ? Object.values(streaming.toolCalls)
      : Object.entries(streaming.toolCallDeltas).map(([callId, rawArguments]) => ({
          callId,
          name: undefined,
          rawArguments,
        }));

    for (const tc of activeCalls) {
      if (toolByCallId.has(tc.callId)) continue;
      const group = ensureProcessGroup(turn, 999_998);
      group.running = true;
      const toolName = tc.name?.trim() || 'tool';
      const toolItem: TimelineToolItem = {
        callId: tc.callId,
        name: toolName,
        category: classifyToolCategory(toolName),
        turn: turn.turn,
        step: streaming.step,
        status: 'preparing',
        isError: false,
        rawArguments: tc.rawArguments,
        subCalls: [],
      };
      group.tools.push(toolItem);
      group.entries.push({ kind: 'tool', item: toolItem });
    }

    if (streaming.text) {
      turn.items.push({
        id: `stream-${streaming.turn}-${streaming.step}`,
        kind: 'assistant_reply',
        seq: Number.MAX_SAFE_INTEGER,
        text: streaming.text,
        streaming: true,
        hasToolCalls: activeCalls.length > 0,
        isFinalAnswer: false,
        interrupted: false,
      });
    }
  } else if (streaming && !streaming.active && streaming.interrupted && streaming.text.trim()) {
    const turn =
      (streaming.turn > 0 ? absorbedTurnMap.get(streaming.turn) : undefined) ??
      turns.find((t) => t.turn === streaming.turn) ??
      turns[turns.length - 1];
    if (turn) {
      const hasSettledText = turn.items.some(
        (it) => it.kind === 'assistant_reply' && it.text.trim() === streaming.text.trim(),
      );
      if (!hasSettledText) {
        turn.items.push({
          id: `stream-aborted-${streaming.turn}-${streaming.step}`,
          kind: 'assistant_reply',
          seq: Number.MAX_SAFE_INTEGER,
          text: streaming.text,
          streaming: false,
          hasToolCalls: false,
          isFinalAnswer: true,
          interrupted: true,
        });
      }
    }
  }

  // Finalize process group summaries, final-answer flags, turn statuses, previews, and modified file rollups
  const hasOptimisticResolving = resolvingList.length > 0;
  for (let i = 0; i < turns.length; i += 1) {
    const turn = turns[i];
    const isLastTurn = i === turns.length - 1;
    const isPendingOnly =
      turn.items.length === 0 && turn.userMessages.some((u) => Boolean(u.pending));

    // Strictly earlier turns can never remain `running` or `awaiting_human` once a newer turn exists.
    if (!isLastTurn) {
      if (turn.status === 'awaiting_human') {
        turn.status = 'stopped';
        settleToolsInTurn(turn, ['awaiting_human', 'running', 'preparing'], 'stopped', {
          markAborted: true,
        });
      } else if (turn.status === 'running') {
        turn.status = 'completed';
        settleToolsInTurn(turn, ['running', 'preparing', 'awaiting_human'], 'stopped');
      }
    } else if (
      turn.status === 'running' &&
      !turnHasExplicitLifecycle.has(turn) &&
      !isPendingOnly &&
      !hasOptimisticResolving &&
      !streaming?.active
    ) {
      const hasAnyReply = turn.items.some((it) => it.kind === 'assistant_reply' && !it.streaming);
      const hasActiveTools = turn.items.some(
        (it) =>
          it.kind === 'process_group' &&
          it.tools.some(
            (t) => t.status === 'running' || t.status === 'preparing' || t.status === 'awaiting_human',
          ),
      );
      if (hasAnyReply && !hasActiveTools && !snapshot?.pending_hitl_calls.length) {
        turn.status = 'completed';
      }
    }

    let finalReplyIdx = -1;
    let lastReplyIdx = -1;
    for (let idx = 0; idx < turn.items.length; idx += 1) {
      const item = turn.items[idx];
      if (item.kind === 'assistant_reply') {
        lastReplyIdx = idx;
        if (!item.hasToolCalls) {
          finalReplyIdx = idx;
        }
      }
    }
    const chosenFinalIdx =
      finalReplyIdx >= 0
        ? finalReplyIdx
        : turn.status !== 'running' && turn.status !== 'awaiting_human'
          ? lastReplyIdx
          : -1;
    if (chosenFinalIdx >= 0) {
      const chosen = turn.items[chosenFinalIdx];
      if (chosen.kind === 'assistant_reply') {
        chosen.isFinalAnswer = true;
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

    const firstPrompt = turn.userMessages[0]?.text || turn.trigger?.summary || '';
    turn.previewPrompt = stripMarkdownPreview(firstPrompt, 120);
    if (lastReplyIdx >= 0) {
      const lastReply = turn.items[lastReplyIdx];
      if (lastReply.kind === 'assistant_reply') {
        turn.previewResponse = stripMarkdownPreview(lastReply.text, 220);
      }
    }
  }

  return turns;
}
