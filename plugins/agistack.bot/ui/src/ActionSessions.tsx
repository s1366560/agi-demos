import { createContext, useContext, useEffect, useRef, useState } from 'react';

import type { BotOutcome } from '@agistack/bot-contracts/generated/BotOutcome';
import type { BotTask } from '@agistack/bot-contracts/generated/BotTask';
import type { BotClient } from './client';

interface Decision {
  text: string;
  outcome?: BotOutcome;
  working?: boolean;
  pendingAction?: string;
  acceptedAction?: string;
}
type Drafts = Map<string, Decision>;

function identity(task: BotTask) {
  return JSON.stringify([task.task_id,task.approval_id,task.revision]);
}

function useSessions() {
  const [drafts, update] = useState<Drafts>(() => new Map());
  const locks = useRef(new Set<string>());
  return { drafts, update, locks };
}
const Sessions = createContext<ReturnType<typeof useSessions> | null>(null);

// Both the chat and inspector can display the same decision. Keep transient
// evidence in this account's mounted workspace only, fenced by task revision.
export function ActionSessions({ tasks, children }: { tasks?: BotTask[]; children: React.ReactNode }) {
  const sessions = useSessions();
  const { update, locks } = sessions;
  useEffect(() => {
    const active = new Set(tasks?.map(identity));
    for (const key of locks.current) if (!active.has(key)) locks.current.delete(key);
    update(last => {
      if ([...last.keys()].every(k => active.has(k))) return last;
      return new Map([...last].filter(([key]) => active.has(key)));
    });
  }, [tasks, update, locks]);
  return <Sessions.Provider value={sessions}>{children}</Sessions.Provider>;
}

export function useDecision(task: BotTask, control: BotClient['control']) {
  const shared = useContext(Sessions);
  const fallback = useSessions();
  const { drafts, update, locks } = shared ?? fallback;
  const id = identity(task);
  const value: Decision = drafts.get(id) ?? {text:task.state === 'unknown' ? task.evidence ?? '' : ''};
  const patch = (fields: Partial<Decision>) => update(current =>
    new Map(current).set(id, {...(current.get(id) ?? value), ...fields}));
  async function submit(action: string, review?: string) {
    if (locks.current.has(id)) return;
    locks.current.add(id);
    patch({working:true, pendingAction:action, acceptedAction:undefined});
    let accepted = false;
    try {
      accepted = await control({
        task_id:task.task_id, expected_revision:task.revision, action,
        approval_id:['approve','deny'].includes(action) ? task.approval_id ?? undefined : undefined,
        text:action === 'select_workspace' ? review :
          ['resolve','approve'].includes(action) ? value.text.trim() || undefined : undefined,
        outcome:action === 'resolve' ? value.outcome : undefined,
        review_id: action === 'retry_review' ? review : undefined,
        related_task_id: action === 'select_target' ? review : undefined,
      });
      if (accepted && locks.current.has(id)) {
        patch({working:true, pendingAction:undefined, acceptedAction:action});
      }
    } finally {
      // Acknowledgement may precede the refreshed snapshot. Never submit the
      // same visible decision again while waiting for its successor revision.
      if (!accepted && locks.current.delete(id)) {
        patch({working:false, pendingAction:undefined, acceptedAction:undefined});
      }
    }
  }
  return { ...value, patch, submit };
}
