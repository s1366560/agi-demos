import { failedAttempt } from '../networkFailure';

import type { SessionEventDto } from '@agistack/plugin-contracts/generated/SessionEventDto';
import type { SessionSnapshotDto } from '@agistack/plugin-contracts/generated/SessionSnapshotDto';
import type {
  ActiveStreamState,
  PendingUserInput,
  ResolvingApproval,
} from '../sessionStreamHelpers';

import {
  classifyToolCategory,
  extractAssistantText,
  extractQueuedInputText,
  extractTextFromBlocks,
  extractThinkingFromEvent,
  extractToolCardViewFromMeta,
  extractToolErrorInfo,
  extractUserContent,
  isUnknownToolOutcome,
  mergeUsage,
  parseHitlResolution,
  parseTokenUsage,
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
} from './timelineExtractors';
import {
  appendSnapshotFallbackCards,
  applyHitlResolutionToTools,
  createTimelineBuilderState,
  ensureProcessGroup,
  ensureTurn,
  finalizeTimelineTurns,
  mergeActiveStreamState,
  mergePendingInputs,
  mergeResolvingApprovals,
  peekTurnOpensWithHitlResolution,
  settleToolsInTurn,
  unwrapPayloadData,
  type TimelineBuilderState,
} from './timelineTurnBuilder';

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
export function applyTimelineEvent(
  state: TimelineBuilderState,
  events: readonly SessionEventDto[],
  evIdx: number,
  resolvingApprovals?: Readonly<Record<string, ResolvingApproval>>,
): void {
  const {
    cardByCallId,
    turns,
    toolByCallId,
    toolOwnerTurnByCallId,
    attachedCardIds,
    absorbedTurnMap,
    stepStartTsByKey,
    resolvedCallIds,
    turnHasExplicitLifecycle,
    userMessageTextsBySeq,
    settledMessageIds,
    cursor,
  } = state;

  const ev = events[evIdx];
  const data = unwrapPayloadData(ev);
  const evTurn = typeof data.turn === 'number' ? data.turn : 0;
  const evStep = typeof data.step === 'number' ? data.step : 0;

  switch (ev.event_type) {
      // A resume binding can precede turn_start and supersede the original prompt.
      case 'plugin_custom': {
        if (data.plugin_id !== 'agistack.agent-runtime' || data.event_type !== 'operation.bound.v1') break;
        const p = data.payload;
        if (p && typeof p === 'object' && 'turn' in p && typeof p.turn === 'number' && 'message' in p) {
          const id = typeof p.message === 'string' && p.message.startsWith('op-') ? p.message.slice(3) : null;
          const previous = state.operationByTurn.get(p.turn);
          state.operationByTurn.set(p.turn, previous === undefined || previous === id ? id : null);
        }
        break;
      }
      case 'turn_start': {
        state.legacyOwnerTurn = state.operationByTurn.has(evTurn) ? undefined : evTurn;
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
              state.inferredTurnNum = Math.max(state.inferredTurnNum, evTurn);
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
        ensureTurn(state, evTurn || state.inferredTurnNum + 1, ev.seq, ev.timestamp_ms, true);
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
        state.legacyOwnerTurn = undefined;
        const turn =
          (evTurn > 0 ? absorbedTurnMap.get(evTurn) : undefined) ??
          ensureTurn(state, evTurn, ev.seq, ev.timestamp_ms);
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
          const attempt = failedAttempt(events, evIdx);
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
            networkError: attempt?.network_error,
            failure: attempt?.failure,
            partial: attempt?.stream.filter(f => f.kind === 'text_delta').map(f => f.text).join(''),
            reason: reason === 'refusal' ? 'refusal' : 'error',
          });
        } else if (reason === 'awaiting_human') {
          turn.status = 'awaiting_human';
        } else if (reason === 'max_steps') {
          turn.status = 'stopped';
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

        if (sourceKind === 'user' && state.legacyOwnerTurn !== undefined) {
          if (!state.operationByTurn.has(state.legacyOwnerTurn)) {
            const id = typeof data.message_id === 'string' && data.message_id.startsWith('op-')
              ? data.message_id.slice(3) : null;
            state.operationByTurn.set(state.legacyOwnerTurn, id);
          }
          state.legacyOwnerTurn = undefined;
        }

        const hitlResolution = parseHitlResolution(source, text);
        if (hitlResolution) {
          const lastTurn = turns[turns.length - 1];
          const targetTurn =
            cursor.activeTurn ??
            (lastTurn && lastTurn.status === 'awaiting_human'
              ? lastTurn
              : ensureTurn(state, evTurn, ev.seq, ev.timestamp_ms));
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
          const turn = ensureTurn(state, evTurn, ev.seq, ev.timestamp_ms);
          const producer = typeof source?.producer === 'string' ? source.producer : 'system';
          const form = typeof source?.form === 'string' ? source.form : undefined;
          const metadata =
            source?.metadata && typeof source.metadata === 'object' && !Array.isArray(source.metadata)
              ? (source.metadata as Record<string, unknown>)
              : null;
          if (producer === 'skill-invocation' && typeof metadata?.name === 'string' && metadata.name) {
            const latestUser = turn.userMessages[turn.userMessages.length - 1];
            if (latestUser) {
              if (!latestUser.invokedSkills) latestUser.invokedSkills = [];
              if (!latestUser.invokedSkills.includes(metadata.name)) {
                latestUser.invokedSkills.push(metadata.name);
              }
            }
          }
          if (text) {
            const group = ensureProcessGroup(turn, ev.seq);
            const ctxItem: TimelineContextItem = {
              id: `ctx-${ev.seq}`,
              seq: ev.seq,
              producer,
              form,
              metadata,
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
                : ensureTurn(state, evTurn || state.inferredTurnNum + 1, ev.seq, ev.timestamp_ms);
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

        // Standard human input. Preserve the stable operation, including identical prompts.
        const operationId = typeof data.message_id === 'string' && data.message_id.startsWith('op-')
          ? data.message_id.slice(3) : undefined;
        const currentTurn = cursor.activeTurn;
        if (currentTurn && currentTurn.status === 'running') {
          if (currentTurn.items.length === 0 && !currentTurn.trigger) {
            currentTurn.userMessages.push({
              operationId,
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
            const nextTurn = ensureTurn(
              state,
              state.inferredTurnNum + 1,
              ev.seq,
              ev.timestamp_ms,
            );
            nextTurn.userMessages.push({
              operationId,
              seq: ev.seq,
              text,
              images,
              timestampMs: ev.timestamp_ms,
            });
          }
        } else {
          const nextTurn = ensureTurn(
            state,
            state.inferredTurnNum + 1,
            ev.seq,
            ev.timestamp_ms,
          );
          nextTurn.userMessages.push({
            operationId,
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
        const turn = ensureTurn(state, evTurn, ev.seq, ev.timestamp_ms);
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
          return !(typeof mid === 'string' && settledMessageIds.has(mid));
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
          const turn = ensureTurn(state, evTurn, ev.seq, ev.timestamp_ms);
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
        const turn = ensureTurn(state, evTurn, ev.seq, ev.timestamp_ms);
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
        const turn = ensureTurn(state, evTurn, ev.seq, ev.timestamp_ms);
        const callId = String(data.call_id ?? `call-${ev.seq}`);
        const name = String(data.name ?? 'tool');
        const rawArguments =
          typeof data.raw_arguments === 'string' ? data.raw_arguments : undefined;
        const candidate = cardByCallId.get(callId);
        const card = candidate?.step === evStep && candidate.turn === evTurn ? candidate : undefined;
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
        const unknown = ev.payload.type === 'tool_result' && isUnknownToolOutcome(ev.payload.data.error);
        const isHitlPause =
          errInfo.code === 'APPROVAL_REQUIRED' || errInfo.code === 'AWAITING_HUMAN';
        const outputPreview = extractTextFromBlocks(data.content) || (ev.text ?? '');
        let existing = toolByCallId.get(callId);
        if (unknown) {
          const owner = absorbedTurnMap.get(evTurn) ?? turns.find(t => t.turn === evTurn) ??
            (!evTurn ? toolOwnerTurnByCallId.get(callId) : undefined) ??
            ensureTurn(state, evTurn, ev.seq, ev.timestamp_ms);
          owner.uncertainTool = true;
          if (!existing || existing.turn !== owner.turn || existing.step !== evStep || existing.unknownOutcome) {
            // A paged session may begin with the result. Keep it inspectable, and
            // never attach an uncertain result to a different use of its call id.
            const name = ev.payload.type === 'tool_result' ? ev.payload.data.error?.name ?? 'tool' : 'tool';
            existing = {callId, name, category: classifyToolCategory(name), turn:owner.turn, step:evStep,
              status:'failed', isError:true, subCalls:[]};
            const group = ensureProcessGroup(owner, ev.seq);
            group.tools.push(existing);
            group.entries.push({kind:'tool',item:existing});
          }
          // A prevented retry is a reference to the original attempt, never a new task.
          existing.replayPrevented = errInfo.code === 'TOOL_OUTCOME_UNKNOWN';
          const id = !existing.replayPrevented && callId.trim() && state.operationByTurn.get(evTurn);
          existing.unknownOutcome = true;
          existing.resultSeq = ev.seq;
          existing.resultTurn = evTurn;
          if (id) {
            existing.reviewOperationId = id;
            owner.reviewOperationIds ??= [];
            if (!owner.reviewOperationIds.includes(id)) owner.reviewOperationIds.push(id);
          }
        }
        if (existing) {
          if (errInfo.code === 'TOOL_BATCH_SKIPPED') {
            existing.status = 'skipped';
            existing.isError = false;
          } else if (isHitlPause) {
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
          if (card && card.turn === evTurn && card.step === evStep) {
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
        const turn = ensureTurn(state, evTurn, ev.seq, ev.timestamp_ms);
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

export function assembleTimeline(
  events: readonly SessionEventDto[],
  streaming?: ActiveStreamState,
  snapshot?: SessionSnapshotDto,
  pendingInputs?: readonly PendingUserInput[],
  resolvingApprovals?: Readonly<Record<string, ResolvingApproval>>,
): TimelineTurn[] {
  const state = createTimelineBuilderState(events, snapshot);
  for (let evIdx = 0; evIdx < events.length; evIdx += 1) {
    applyTimelineEvent(state, events, evIdx, resolvingApprovals);
  }

  appendSnapshotFallbackCards(state, snapshot);
  const resolvingList = mergeResolvingApprovals(state, resolvingApprovals);
  mergePendingInputs(state, pendingInputs);
  mergeActiveStreamState(state, streaming, resolvingList);
  finalizeTimelineTurns(state, streaming, snapshot, resolvingList.length > 0);

  return state.turns;
}
