import type { BotBudgetBlock } from '@agistack/bot-contracts/generated/BotBudgetBlock';
import type { BotDefinition } from '@agistack/bot-contracts/generated/BotDefinition';
import type { BotEnvelope } from '@agistack/bot-contracts/generated/BotEnvelope';
import type { BotMessageKey } from './i18n';

// Older hosts may still return these codes. Never suggest a setting which
// no longer exists, and never infer that a paused operation was executed.
export const checkpointHintKeys = {
  TASK_BUDGET_INSUFFICIENT: 'bot.failure.TASK_BUDGET_INSUFFICIENT',
  BILLED_DECISION_BUDGET_INSUFFICIENT: 'bot.failure.BILLED_DECISION_BUDGET_INSUFFICIENT',
  BUDGET_EXHAUSTED: 'bot.failure.BUDGET_EXHAUSTED',
  CONTEXT_WINDOW_INSUFFICIENT: 'bot.failure.CONTEXT_WINDOW_INSUFFICIENT',
} as const satisfies Record<string, BotMessageKey>;

// A context window is a per-call constraint. Previous cumulative checkpoints
// remain resumable regardless of recorded usage. The Host rechecks the model.
export function contextBlocked(block: BotBudgetBlock, bot?: BotDefinition, revision?: number, checkpoint?: number) {
  if (block.reason !== 'window') return false;
  if (revision != null && checkpoint != null && revision > checkpoint) return false;
  const size = bot?.context_tokens || 16000;
  return size <= block.limit || size < block.input_estimate + Math.max(1, block.reserve);
}

// Older journals keep the original Input event after the checkpoint clears.
// Match only the two exact Host notices. User messages and model answers
// remain untouched even if they quote either notice.
export function legacyCheckpointNotice(event: BotEnvelope) {
  return event.type === 'task.input_required' && event.from !== 'user' && (
    event.payload.text === 'Remaining task budget is insufficient. The checkpoint is saved. Adjust the task budget and confirm to continue.' ||
    event.payload.text === 'Reported usage reached the task budget. The model decision was saved without acting on it. Increase the budget and confirm to use it without repeating that call.'
  );
}
