import type { BotBudgetBlock } from '@agistack/bot-contracts/generated/BotBudgetBlock';
import type { BotDefinition } from '@agistack/bot-contracts/generated/BotDefinition';
import type { BotEnvelope } from '@agistack/bot-contracts/generated/BotEnvelope';

// Older hosts may still return these codes. Never suggest a setting which
// no longer exists, and never infer that a paused operation was executed.
export const checkpointHints = {
  TASK_BUDGET_INSUFFICIENT: ['原任务仍处于暂停状态，请刷新后从保存的进度继续。', 'Refresh and resume from the saved checkpoint.'],
  BILLED_DECISION_BUDGET_INSUFFICIENT: ['结果已保留，请刷新原任务后继续处理。', 'Refresh the original task to continue with its saved result.'],
  BUDGET_EXHAUSTED: ['上一轮执行已中断，请先查看已有结果。', 'The previous run stopped. Review the existing results.'],
  CONTEXT_WINDOW_INSUFFICIENT: ['请增大单次请求的上下文窗口，或缩小任务范围。','Increase the context window or narrow the request.'],
} as const;

// A context window is a per-call constraint. Previous cumulative checkpoints
// remain resumable regardless of recorded usage. The Host rechecks the model.
export function contextBlocked(block: BotBudgetBlock, bot?: BotDefinition, revision?: number, checkpoint?: number) {
  if (block.reason !== 'window') return false;
  if (revision != null && checkpoint != null && revision > checkpoint) return false;
  const size = bot?.context_tokens || 16000;
  return size <= block.limit || size < block.input_estimate + Math.max(1,block.reserve);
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
