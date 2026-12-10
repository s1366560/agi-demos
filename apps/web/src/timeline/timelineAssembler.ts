import type { SessionEventDto } from '@/generated/SessionEventDto';
import type { SessionSnapshotDto } from '@/generated/SessionSnapshotDto';
import type { ToolCardDto } from '@/generated/ToolCardDto';
import type { ActiveStreamState, PendingUserInput } from '@/stores/sessionStore';

import {
  classifyToolCategory,
  extractAssistantText,
  extractQueuedInputText,
  extractTextFromBlocks,
  extractThinkingFromEvent,
  extractUserContent,
  mergeUsage,
  parseTokenUsage,
  stripMarkdownPreview,
  summarizeCategories,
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

/**
 * Pure chronological event-sourced Timeline assembler aligned 1:1 with
 * `deepseek-harness` (`ui-chat/process-groups.ts` + `ui-conversation/message.ts`).
 *
 * Strictly preserves chronological interleaving between process groups,
 * intermediate/final assistant replies, mid-turn steering inputs, and
 * terminal status nodes without dropping persisted reasoning or leaving
 * zombie streaming state.
 */
export function assembleTimeline(
  events: readonly SessionEventDto[],
  streaming?: ActiveStreamState,
  snapshot?: SessionSnapshotDto,
  pendingInputs?: readonly PendingUserInput[],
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
      const data = ((ev.payload?.data as Record<string, unknown> | undefined) ??
        ev.payload ??
        {}) as Record<string, unknown>;
      if (typeof data.message_id === 'string' && data.message_id) {
        committedMessageIds.add(data.message_id);
      }
      const sourceKind =
        typeof (data.source as Record<string, unknown> | undefined)?.kind === 'string'
          ? String((data.source as Record<string, unknown>).kind)
          : 'user';
      if (sourceKind === 'user') {
        userMessageTextsBySeq.set(i, extractUserContent(data, ev.text).text);
      }
    }
  }

  const ensureTurn = (
    turnNum: number,
    seq: number,
    ts: number,
    explicitLifecycle = false,
  ): TimelineTurn => {
    if (cursor.activeTurn && (turnNum === 0 || cursor.activeTurn.turn === turnNum)) {
      if (explicitLifecycle) turnHasExplicitLifecycle.add(cursor.activeTurn);
      return cursor.activeTurn;
    }
    const effectiveNum = turnNum > 0 ? turnNum : ++inferredTurnNum;
    inferredTurnNum = Math.max(inferredTurnNum, effectiveNum);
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
    const data = ((ev.payload?.data as Record<string, unknown> | undefined) ??
      ev.payload ??
      {}) as Record<string, unknown>;
    const evTurn = typeof data.turn === 'number' ? data.turn : 0;
    const evStep = typeof data.step === 'number' ? data.step : 0;

    switch (ev.event_type) {
      case 'turn_start': {
        ensureTurn(evTurn || inferredTurnNum + 1, ev.seq, ev.timestamp_ms, true);
        break;
      }
      case 'turn_end': {
        const turn = ensureTurn(evTurn, ev.seq, ev.timestamp_ms);
        turn.endedAtMs = ev.timestamp_ms;
        if (turn.startedAtMs > 0 && ev.timestamp_ms >= turn.startedAtMs) {
          turn.durationMs = ev.timestamp_ms - turn.startedAtMs;
        }
        const reason = String(data.reason ?? 'completed').toLowerCase();
        turn.endReason = reason;
        if (reason === 'aborted' || reason === 'cancelled') {
          turn.status = 'stopped';
          for (const item of turn.items) {
            if (item.kind !== 'process_group') continue;
            item.tools = item.tools.filter((t) => t.status !== 'preparing');
            item.entries = item.entries.filter(
              (e) => !(e.kind === 'tool' && e.item.status === 'preparing'),
            );
            for (const t of item.tools) {
              if (t.status === 'running') {
                t.status = 'stopped';
                t.isAborted = true;
              }
            }
          }
        } else if (reason === 'error' || reason === 'refusal') {
          turn.status = 'failed';
          for (const item of turn.items) {
            if (item.kind !== 'process_group') continue;
            item.tools = item.tools.filter((t) => t.status !== 'preparing');
            item.entries = item.entries.filter(
              (e) => !(e.kind === 'tool' && e.item.status === 'preparing'),
            );
            for (const t of item.tools) {
              if (t.status === 'running') {
                t.status = 'failed';
                t.isError = true;
              }
            }
          }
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
          turn.status = 'running';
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
        if (reason !== 'awaiting_human') {
          cursor.activeTurn = null;
        }
        break;
      }
      case 'user_message': {
        const source = data.source as Record<string, unknown> | undefined;
        const sourceKind = typeof source?.kind === 'string' ? source.kind : 'user';
        const { text, images } = extractUserContent(data, ev.text);

        if (sourceKind === 'compaction_checkpoint') {
          // Never render compaction checkpoints as human bubbles.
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
          if (currentTurn.items.length === 0) {
            // Opening user message for an open turn (e.g. immediately after turn_start)
            currentTurn.userMessages.push({
              seq: ev.seq,
              text,
              images,
              timestampMs: ev.timestamp_ms,
            });
          } else if (turnHasExplicitLifecycle.has(currentTurn)) {
            // Mid-turn steer spliced into an active turn: stay in the SAME turn at chronological position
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
            // Legacy/minimal test logs without explicit turn_start/turn_end: close previous implicit turn & start new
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

        // Avoid duplicating inputs that Rust LoopDriver commits as a durable `user_message`.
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
          startedAtMs: ev.timestamp_ms,
          subCalls: [],
        };
        toolByCallId.set(callId, toolItem);
        group.tools.push(toolItem);
        group.entries.push({ kind: 'tool', item: toolItem });
        break;
      }
      case 'tool_result': {
        const callId = String(data.call_id ?? '');
        const isError = Boolean(data.is_error);
        const outputPreview = extractTextFromBlocks(data.content) || (ev.text ?? '');
        const existing = toolByCallId.get(callId);
        if (existing) {
          existing.status = isError ? 'failed' : 'succeeded';
          existing.isError = isError;
          existing.endedAtMs = ev.timestamp_ms;
          if (existing.startedAtMs && ev.timestamp_ms >= existing.startedAtMs) {
            existing.durationMs = ev.timestamp_ms - existing.startedAtMs;
          }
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
          const reasoningItem: TimelineReasoningItem = {
            id: `think-${ev.seq}`,
            text: thinking,
            streaming: false,
            seq: ev.seq,
          };
          group.reasoning.push(reasoningItem);
          group.entries.push({ kind: 'reasoning', item: reasoningItem });
        }

        const usage = parseTokenUsage(data.usage);
        turn.usage = mergeUsage(turn.usage, usage);

        const toolCalls = Array.isArray(data.tool_calls) ? data.tool_calls : [];
        const stopReason = typeof data.stop_reason === 'string' ? data.stop_reason.toLowerCase() : '';
        const text = extractAssistantText(data, ev.text);

        if (text.trim()) {
          // Appending an assistant_reply closes any preceding process_group, preserving strict chronological interleaving.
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
      let targetTurn = turns.find((t) => t.turn === card.turn) ?? turns[turns.length - 1];
      if (!targetTurn) {
        targetTurn = ensureTurn(card.turn || 1, 0, 0);
      }
      const group = ensureProcessGroup(targetTurn, card.step);
      const toolItem: TimelineToolItem = {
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
      };
      group.tools.push(toolItem);
      group.entries.push({ kind: 'tool', item: toolItem });
    }
  }

  // Merge active streaming state into the latest turn without ever resurrecting finished turns
  if (streaming && streaming.active) {
    const turn =
      turns.find((t) => t.turn === streaming.turn && t.status === 'running') ??
      (turns.length > 0 && turns[turns.length - 1].status === 'running'
        ? turns[turns.length - 1]
        : ensureTurn(streaming.turn || inferredTurnNum + 1, 0, streaming.startedAtMs ?? Date.now()));
    turn.status = 'running';

    if (streaming.thinking.trim()) {
      const group = ensureProcessGroup(turn, 999_999);
      group.running = true;
      const reasoningItem: TimelineReasoningItem = {
        id: `think-stream-${streaming.turn}-${streaming.step}`,
        text: streaming.thinking,
        streaming: true,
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
        turn: streaming.turn,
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
    // Brief window after an aborted stream before durable assistant_message arrives
    const turn = turns.find((t) => t.turn === streaming.turn) ?? turns[turns.length - 1];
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

  // Merge optimistic pending user inputs (placed cleanly before/after RunningStatus by ChatWorkbench,
  // or folded into the pending turn if placement === 'turn' and no running turn exists yet)
  if (pendingInputs && pendingInputs.length > 0) {
    for (const pending of pendingInputs) {
      if (pending.placement === 'turn') {
        const lastTurn = turns[turns.length - 1];
        if (lastTurn && lastTurn.status === 'running' && lastTurn.userMessages.length === 0) {
          lastTurn.userMessages.push({
            seq: Number.MAX_SAFE_INTEGER - 1,
            text: pending.text,
            images: pending.attachmentIds,
            timestampMs: pending.createdAtMs,
            pending: true,
            pendingId: pending.id,
          });
        } else {
          const pendingTurn: TimelineTurn = {
            turn: (turns[turns.length - 1]?.turn ?? 0) + 1,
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

  // Finalize process group summaries, final-answer flags, turn status, previews, and modified file rollups
  for (let i = 0; i < turns.length; i += 1) {
    const turn = turns[i];
    const isLastTurn = i === turns.length - 1;
    const isPendingOnly =
      turn.items.length === 0 && turn.userMessages.some((u) => Boolean(u.pending));

    if (turn.status === 'running' && !isPendingOnly && (!isLastTurn || !streaming?.active)) {
      const hasAnyReply = turn.items.some((it) => it.kind === 'assistant_reply' && !it.streaming);
      const hasRunningTools = turn.items.some(
        (it) => it.kind === 'process_group' && it.tools.some((t) => t.status === 'running'),
      );
      if (hasAnyReply && !hasRunningTools && !snapshot?.pending_hitl_calls.length) {
        turn.status = 'completed';
      }
    }

    // Mark the final answer (last settled reply with no tool calls, or last reply if all had tool calls on a closed turn)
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
    const chosenFinalIdx = finalReplyIdx >= 0 ? finalReplyIdx : turn.status !== 'running' ? lastReplyIdx : -1;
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

    // Previews for TurnNavigator hover tooltip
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
