import type { BotEnvelope } from '@agistack/bot-contracts/generated/BotEnvelope';
import type { BotTask } from '@agistack/bot-contracts/generated/BotTask';

export function task(fields: Partial<BotTask> = {}): BotTask {
  return {
    task_id: 'task', request_id: 'req', root_task_id: 'task', parent_task_id: null,
    conversation_id: 'bot:host', bot_id: 'host', target: 'bot:host', objective: 'Review',
    state: 'accepted', result: '', progress: '', approval_id: null, approval_text: '',
    tokens: 0, created_at: Date.now(), updated_at: Date.now(), ...fields,
  };
}

export const message: BotEnvelope = {
  version: '1.0', message_id: 'msg', type: 'task.result', from: 'bot:host', to: 'user',
  conversation_id: 'bot:host', request_id: 'req', task_id: 'task', parent_task_id: null,
  root_task_id: 'task', delegation_id: null, reply_to: null, seq: 1, created_at: Date.now(),
  payload: { text: 'Reviewed', objective: '', deliverables: [] },
};
