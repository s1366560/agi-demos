import type { BotTask } from '@agistack/bot-contracts/generated/BotTask';
import { isActive } from './client';

// This priority orders controls only. A message is never bound to a request
// because it is first in this list.
const priority = ['waiting_approval', 'unknown', 'waiting_input', 'failed'];
export interface RequestGroup {
  root: BotTask;
  primary: BotTask;
  members: BotTask[];
  attention: boolean;
  active: boolean;
}

export function groupRequests(tasks: BotTask[]): RequestGroup[] {
  const groups = new Map<string, BotTask[]>();
  for (const task of tasks) {
    if (task.control) continue;
    const id = task.root_task_id || task.task_id;
    const group = groups.get(id);
    if (group) group.push(task);
    else groups.set(id, [task]);
  }
  const result: RequestGroup[] = [];
  for (const members of groups.values()) {
    const root = members.find(t => !t.parent_task_id) ?? members[0];
    const candidates = members.filter(t => !t.tracking_stopped && !t.successor_id && !root.successor_id &&
      (t === root || isActive(root) || isActive(t)));
    const need = priority.map(state => candidates.find(t => t.state === state)).find(Boolean);
    result.push({
      root, members, primary: need ?? root, attention: !!need,
      active: candidates.some(isActive),
    });
  }
  return result.sort((a,b) => {
    const rank = (item: RequestGroup) => item.attention ? priority.indexOf(item.primary.state) : priority.length;
    return rank(a) - rank(b) || b.root.updated_at - a.root.updated_at;
  });
}
