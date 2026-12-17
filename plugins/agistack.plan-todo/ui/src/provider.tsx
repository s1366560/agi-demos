import { createContext, useContext, useEffect, useMemo, useRef, useState, type ReactNode } from 'react';
import type { PluginUiSdk } from '@agistack/plugin-ui-sdk';
import { usePluginScope } from '@agistack/plugin-ui-sdk';
import type { ApprovePlanRequest } from '@agistack/plan-todo-contracts/generated/ApprovePlanRequest';
import type { PlanDocumentDto } from '@agistack/plan-todo-contracts/generated/PlanDocumentDto';
import type { ExecutionModeDto } from '@agistack/plan-todo-contracts/generated/ExecutionModeDto';
import type { TodoItemDto } from '@agistack/plan-todo-contracts/generated/TodoItemDto';

type Snapshot = { mode: string; plan: PlanDocumentDto | null; todos: TodoItemDto[] };
const initial: Snapshot = { mode: 'unknown', plan: null, todos: [] };
const noRefresh = async () => {};
const inactive = {
  refreshPlanAndMode: noRefresh, refreshTodos: noRefresh,
  changeMode: noRefresh, approve: noRefresh,
  onResume: () => () => {},
};
type Actions = {
  refreshPlanAndMode: (id: string) => Promise<void>;
  refreshTodos: (id: string) => Promise<void>;
  changeMode: (mode: 'execute' | 'plan') => Promise<void>;
  approve: (approved: boolean, version: number, feedback?: string) => Promise<void>;
  onResume: (fn: (id: string) => void) => () => void;
};
const Context = createContext<Snapshot & Actions & { sdk?: PluginUiSdk }>({ ...initial, ...inactive });
export const usePlan = () => useContext(Context);

export function PlanProvider({ sdk, children }: { sdk: PluginUiSdk; children: ReactNode }) {
  const { sessionId } = usePluginScope(sdk);
  const [state, setState] = useState({ id: sessionId, ...initial });
  const resume = useRef<((id: string) => void) | undefined>(undefined);

  const actions = useMemo<Actions>(() => {
    const active = () => sdk.scope.getSnapshot().sessionId;
    const path = (id: string) => '/sessions/' + encodeURIComponent(id);
    let planGeneration = 0;
    let modeGeneration = 0;
    const writes = new Map<string, symbol>();
    let todoGeneration = 0;
    function update(id: string, patch: Partial<Snapshot>) {
      if (id !== active()) return;
      setState(prev => ({ ...(prev.id === id ? prev : initial), ...patch, id }));
    }
    return {
      async refreshPlanAndMode(id) {
        const generation = ++planGeneration;
        // A plan event can arrive before the mode PUT commits. Refresh the
        // plan, but do not read or supersede that session's pending write.
        const reading = modeGeneration;
        const pending = writes.has(id);
        const [mode, plan] = await Promise.all([
          pending ? null : sdk.routes.fetch<ExecutionModeDto>(path(id) + '/mode').catch(() => null),
          sdk.routes.fetch<PlanDocumentDto | null>(path(id) + '/plan').catch(() => undefined),
        ]);
        if (generation === planGeneration) {
          update(id, {
            ...(!pending && reading === modeGeneration && {
              mode: mode?.mode === 'plan' || mode?.mode === 'execute' ? mode.mode : 'unknown',
            }),
            ...(plan !== undefined && { plan }),
          });
        }
      },
      async refreshTodos(id) {
        const generation = ++todoGeneration;
        const todos = await sdk.routes.fetch<TodoItemDto[]>(path(id) + '/todos').catch(() => []);
        if (generation === todoGeneration) update(id, { todos });
      },
      async changeMode(mode) {
        const id = active();
        if (!id || writes.has(id)) return;
        ++modeGeneration;
        const writing = Symbol();
        writes.set(id, writing);
        try {
          const result = await sdk.routes.fetch<ExecutionModeDto>(path(id) + '/mode', {
            method: 'PUT', body: JSON.stringify({ mode } satisfies ExecutionModeDto),
          });
          if (writing === writes.get(id)) update(id, { mode: result.mode });
        } catch (err) {
          if (writing !== writes.get(id) || id !== active()) return;
          update(id, { mode: 'unknown' });
          sdk.ui.notify(`Mode change failed: ${String(err)}`);
        } finally {
          if (writing === writes.get(id)) writes.delete(id);
        }
      },
      async approve(approve, version, feedback) {
        const id = active();
        if (!id) return;
        try {
          const result = await sdk.routes.fetch<{ plan: PlanDocumentDto }>(path(id) + '/plan/approve', {
            method: 'POST', body: JSON.stringify({ approve, version, feedback: feedback ?? null } satisfies ApprovePlanRequest),
          });
          if (active() !== id) return;
          ++planGeneration;
          if (approve) {
            ++modeGeneration;
            writes.delete(id);
          }
          update(id, { plan: result.plan, ...(approve && { mode: 'execute' }) });
          resume.current?.(id);
        } catch (err) {
          sdk.ui.notify(`Plan approval failed: ${String(err)}`);
        }
      },
      onResume(fn) {
        resume.current = fn;
        return () => { if (resume.current === fn) resume.current = undefined; };
      },
    };
  }, [sdk]);

  useEffect(() => {
    const dispose = ['plan.updated', 'plan.approved'].map(topic =>
      sdk.events.subscribe(topic, ({ payload }) => {
        const id = sdk.scope.getSnapshot().sessionId;
        if (id && payload.session_id === id) void actions.refreshPlanAndMode(id);
      }),
    );
    return () => dispose.forEach(unsubscribe => unsubscribe());
  }, [sdk, actions]);

  return <Context.Provider value={{ ...(state.id === sessionId ? state : initial), ...actions, sdk }}>
    {children}
  </Context.Provider>;
}

export function usePlanHydration() {
  const { sdk, refreshPlanAndMode, refreshTodos, onResume } = usePlan();
  return useMemo(() => ({
    onResume,
    refresh: sdk ? new Map([['submit_plan', refreshPlanAndMode], ['todo_write', refreshTodos]]) : new Map<string, (id: string) => Promise<void>>(),
  }), [sdk, refreshPlanAndMode, refreshTodos, onResume]);
}
