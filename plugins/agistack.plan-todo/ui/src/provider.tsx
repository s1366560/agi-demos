import { createContext, useContext, useEffect, useMemo, useRef, useState, type ReactNode } from 'react';
import type { PluginUiSdk } from '@agistack/plugin-ui-sdk';
import { createSessionContext, usePluginScope } from '@agistack/plugin-ui-sdk';
import type { ApprovePlanRequest } from '@agistack/plan-todo-contracts/generated/ApprovePlanRequest';
import type { ApprovePlanResponse } from '@agistack/plan-todo-contracts/generated/ApprovePlanResponse';
import type { PlanDocumentDto } from '@agistack/plan-todo-contracts/generated/PlanDocumentDto';
import type { ExecutionModeDto } from '@agistack/plan-todo-contracts/generated/ExecutionModeDto';
import type { TodoItemDto } from '@agistack/plan-todo-contracts/generated/TodoItemDto';

import { en, zhCN } from './locale';

export type Snapshot = { mode: string; plan: PlanDocumentDto | null; todos: TodoItemDto[]; failed?: boolean; deciding?: boolean };
const initial: Snapshot = { mode: 'unknown', plan: null, todos: [] };
const noRefresh = async () => {};
const inactive = {
  refreshPlanAndMode: noRefresh, refreshTodos: noRefresh,
  changeMode: noRefresh, verifyMode: noRefresh, approve: noRefresh,
  applyDraftMode: async () => { throw new Error('Session mode unavailable'); },
  onResume: () => () => {},
};
type Actions = {
  refreshPlanAndMode: (id: string) => Promise<void>;
  refreshTodos: (id: string) => Promise<void>;
  changeMode: (mode: 'execute' | 'plan') => Promise<void>;
  verifyMode: () => Promise<void>;
  applyDraftMode: (sessionId: string, mode: 'execute' | 'plan') => Promise<void>;
  approve: (approved: boolean, version: number, feedback?: string) => Promise<void>;
  onResume: (fn: (id: string) => void) => () => void;
};
type Value = Snapshot & Actions & { sdk?: PluginUiSdk; modeUnconfirmed?: boolean };
export const PlanContext = createContext<Value | null>(null);
const session = createSessionContext<Value>();
const empty: Value = { ...initial, ...inactive };
export function needsApproval(plan:PlanDocumentDto|null) {
  return plan?.status === 'pending_approval';
}
export function usePlan() {
  const local = useContext(PlanContext);
  const published = session.useValue();
  const state = local ?? published ?? empty;
  return { ...state, pendingApproval: needsApproval(state.plan) };
}

export function PlanProvider({ sdk, children }: { sdk: PluginUiSdk; children: ReactNode }) {
  const { sessionId, locale } = usePluginScope(sdk);
  const unconfirmed = useMemo(() => new Set<string>(), [sdk]);
  const [state, setState] = useState({ id: sessionId, ...initial });
  const resume = useRef<((id: string) => void) | undefined>(undefined);

  const actions = useMemo<Actions>(() => {
    const active = () => sdk.scope.getSnapshot().sessionId;
    const path = (id: string) => '/sessions/' + encodeURIComponent(id);
    let planGeneration = 0;
    let modeGeneration = 0;
    const writes = new Map<string, symbol>();
    let todoGeneration = 0;
    const deciding = new Set<string>();
    function update(id: string, patch: Partial<Snapshot>) {
      if (id !== active()) return;
      setState(prev => ({ ...(prev.id === id ? prev : initial), ...patch, id }));
    }
    function clearDenied(id:string, error:unknown) {
      const status = (error as {status?:number} | null)?.status;
      if (id !== active() || !status || ![401,403,404,409].includes(status)) return;
      ++planGeneration;
      ++modeGeneration;
      ++todoGeneration;
      writes.delete(id);
      unconfirmed.delete(id);
      update(id, { ...initial, failed:false });
    }
    async function writeMode(id: string, mode: 'execute' | 'plan', interactive = false) {
      if (!id || writes.has(id)) throw new Error('Session mode unavailable');
      if (id === active()) ++modeGeneration;
      const writing = Symbol();
      writes.set(id, writing);
      try {
        const result = await sdk.routes.fetch<ExecutionModeDto>(path(id) + '/mode', {
          method: 'PUT', body: JSON.stringify({ mode } satisfies ExecutionModeDto),
        });
        if (writes.get(id) !== writing || result.mode !== mode) throw new Error('Session mode unconfirmed');
        update(id, { mode });
      } catch (err) {
        if (writes.get(id) === writing) {
          if (interactive) unconfirmed.add(id);
          update(id, { mode: 'unknown' });
        }
        if (!interactive) throw err;
      } finally {
        if (writes.get(id) === writing) writes.delete(id);
      }
    }
    const handlers: Actions = {
      async refreshPlanAndMode(id) {
        if (id !== active()) return;
        const generation = ++planGeneration;
        // A plan event can arrive before the mode PUT commits. Refresh the
        // plan, but do not read or supersede that session's pending write.
        const reading = modeGeneration;
        const pending = writes.has(id);
        const unavailable = (error:unknown) => {
          if (generation === planGeneration) clearDenied(id,error);
          return undefined;
        };
        const [mode, plan] = await Promise.all([
          pending ? null : sdk.routes.fetch<ExecutionModeDto>(path(id) + '/mode').catch(unavailable),
          sdk.routes.fetch<PlanDocumentDto | null>(path(id) + '/plan').catch(unavailable),
        ]);
        if (generation === planGeneration && id === active()) {
          const known = mode?.mode === 'plan' || mode?.mode === 'execute';
          if (!pending && reading === modeGeneration && known) unconfirmed.delete(id);
          update(id, {
            ...(!pending && reading === modeGeneration && {
              mode: known ? mode.mode : 'unknown',
            }),
            ...(plan !== undefined && { plan }),
            ...(plan?.receipt && {failed:false}),
          });
        }
      },
      async refreshTodos(id) {
        if (id !== active()) return;
        const generation = ++todoGeneration;
        const todos = await sdk.routes.fetch<TodoItemDto[]>(path(id) + '/todos').catch(error => {
          if (generation === todoGeneration) clearDenied(id,error);
          return [];
        });
        if (generation === todoGeneration) update(id, { todos });
      },
      async applyDraftMode(id, mode) {
        await writeMode(id, mode);
        // The controller focuses a draft only after its mode is confirmed.
        // This snapshot stays hidden until the scope matches the new session.
        if (!active()) setState({ ...initial, id, mode });
      },
      async changeMode(mode) {
        const id = active();
        if (!id || writes.has(id) || unconfirmed.has(id)) return;
        await writeMode(id, mode, true);
      },
      async verifyMode() {
        const id = active();
        if (!id || writes.has(id) || !unconfirmed.has(id)) return;
        const reading = ++modeGeneration;
        try {
          const { mode } = await sdk.routes.fetch<ExecutionModeDto>(path(id) + '/mode');
          if (id !== active() || reading !== modeGeneration || (mode !== 'plan' && mode !== 'execute')) return;
          unconfirmed.delete(id);
          update(id, { mode });
        } catch (error) {
          if (reading === modeGeneration) clearDenied(id, error);
        }
      },
      async approve(approve, version, feedback) {
        const id = active();
        if (!id || deciding.has(id)) return;
        deciding.add(id);
        update(id, { deciding:true, failed:false });
        try {
          const result = await sdk.routes.fetch<ApprovePlanResponse>(path(id) + '/plan/approve', {
            method: 'POST', body: JSON.stringify({ approve, version, feedback: feedback ?? null } satisfies ApprovePlanRequest),
          });
          if (active() !== id) return;
          ++planGeneration;
          const next = needsApproval(result.plan);
          if (approve || next) {
            ++modeGeneration;
            writes.delete(id);
            unconfirmed.delete(id);
          }
          update(id, { plan: result.plan, ...((approve || next) && { mode: next ? 'plan' : 'execute' }) });
          if (!result.receipt || result.receipt.status === 'dispatched') resume.current?.(id);
        } catch {
          if (active() === id) {
            update(id, {failed:true});
            // A lost response does not imply the write failed. Read first.
            await handlers.refreshPlanAndMode(id);
          }
        } finally {
          deciding.delete(id);
          update(id, { deciding:false });
        }
      },
      onResume(fn) {
        resume.current = fn;
        return () => { if (resume.current === fn) resume.current = undefined; };
      },
    };
    return handlers;
  }, [sdk, unconfirmed]);

  useEffect(() => {
    const dispose = ['plan.updated', 'plan.approved'].map(topic =>
      sdk.events.subscribe(topic, ({ payload }) => {
        const id = sdk.scope.getSnapshot().sessionId;
        if (id && payload.session_id === id) void actions.refreshPlanAndMode(id);
      }),
    );
    return () => dispose.forEach(unsubscribe => unsubscribe());
  }, [sdk, actions]);

  useEffect(() => {
    if (!sdk.execution || !sessionId) return;
    void actions.refreshPlanAndMode(sessionId);
    void actions.refreshTodos(sessionId);
  }, [actions, sdk, sessionId]);

  const retried = useRef(new Set<string>());
  const current = state.id === sessionId ? state : initial;
  const { plan, deciding } = current;
  useEffect(() => {
    const receipt = plan?.receipt;
    if (!sessionId || deciding || !plan || plan.session_id !== sessionId || !receipt?.retryable ||
        receipt.status !== 'pending' || retried.current.has(receipt.operation_id)) return;
    retried.current.add(receipt.operation_id);
    void actions.approve(receipt.approve, plan.version, receipt.feedback);
  }, [sessionId, plan, deciding, actions]);

  const modeUnconfirmed = !!sessionId && unconfirmed.has(sessionId);
  useEffect(() => () => sdk.ui.withdrawNotice?.('mode', 'removed'), [sdk, sessionId]);
  useEffect(() => {
    if (!sessionId || !modeUnconfirmed) {
      sdk.ui.withdrawNotice?.('mode', 'resolved');
      return;
    }
    const text = locale.startsWith('zh') ? zhCN : en;
    let live = true;
    sdk.ui.publishNotice?.({
      id: 'mode', sessionId, title: text['plan.modeUnconfirmed'],
      viewId: 'agistack.agent-runtime:chat', suppressWhenVisible: true,
      action: { id: 'open_record',  label: text['plan.checkMode'], run: () => {
        if (live && sdk.scope.getSnapshot().sessionId === sessionId) return actions.verifyMode();
      } },
    });
    return () => { live = false; };
  }, [sdk, sessionId, locale, modeUnconfirmed, actions]);
  const value = useMemo(() => ({ ...current, ...actions, sdk, modeUnconfirmed }), [current, actions, sdk, modeUnconfirmed]);
  return <PlanContext.Provider value={value}>
    <session.Publish value={value} />
    {children}
  </PlanContext.Provider>;
}

export function usePlanHydration() {
  const { sdk, refreshPlanAndMode, refreshTodos, onResume } = usePlan();
  return useMemo(() => ({
    onResume,
    refresh: sdk ? new Map([['submit_plan', refreshPlanAndMode], ['todo_write', refreshTodos]]) : new Map<string, (id: string) => Promise<void>>(),
  }), [sdk, refreshPlanAndMode, refreshTodos, onResume]);
}
