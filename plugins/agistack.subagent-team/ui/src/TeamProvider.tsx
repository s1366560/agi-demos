import { createContext, useContext, useEffect, useMemo, useState } from 'react';
import { createSessionContext, usePluginScope, type ClientPluginProviderProps } from '@agistack/plugin-ui-sdk';

const viewId = 'agistack.subagent-team:team';
const blockedId = 'team-blocked';
const failedId = 'subagent-failed';

interface BoardState {
  sessionId: string;
  blocked: boolean;
  failures: number;
  unavailable: boolean;
  refresh: () => void;
}
const Board = createContext<BoardState | null>(null);
const session = createSessionContext<BoardState | null>();
export function useTeamStatus(sid: string | null) {
  const local = useContext(Board);
  const published = session.useValue();
  const state = local ?? published;
  return sid && state?.sessionId === sid ? state : null;
}

export function TeamProvider({ sdk, children, hostRuntime }: ClientPluginProviderProps) {
  const { sessionId, projections, locale } = usePluginScope(sdk);
  const [target, setTarget] = useState<string | null>(null);
  const [result, setResult] = useState<Pick<BoardState, 'sessionId' | 'failures' | 'unavailable'> | null>(null);
  const tasks = projections.team_tasks;
  const count = Array.isArray(tasks) ? tasks.filter(task => task?.status === 'blocked').length : null;
  const zh = locale.startsWith('zh');
  const { onReconnect } = hostRuntime;
  const check = useMemo(() => {
    let pending: AbortController | undefined;
    let denied = false;
    const current = () => sdk.scope.getSnapshot().sessionId === sessionId;
    async function refresh() {
      if (!sessionId || !current() || !sdk.ui.publishNotice) return;
      const principal = sdk.auth.getPrincipal();
      if (principal && !principal.permissions.some(p => p === '*' || p === 'agistack.agent-runtime:*' || p === 'agistack.agent-runtime:read')) {
        denied = true;
        pending?.abort();
        setResult(null);
        return;
      }
      pending?.abort();
      pending = new AbortController();
      const { signal } = pending;
      try {
        const query = new URLSearchParams({ view: 'failures', session_id: sessionId });
        const failures = await sdk.routes.fetch<number>('/status?' + query, { signal });
        if (signal.aborted || !current()) return;
        // Older installed modules return plugin status instead of a number.
        if (!Number.isSafeInteger(failures) || failures < 0) return;
        denied = false;
        setResult({ sessionId, failures, unavailable: false });
        return failures;
      } catch (error) {
        if (signal.aborted || !current()) return;
        if ([401, 403, 404, 409].includes((error as { status?: number })?.status ?? 0)) {
          denied = true;
          setResult(null);
          return;
        }
        setResult(prev => ({ sessionId, failures: prev?.sessionId === sessionId ? prev.failures : 0, unavailable: true }));
      } finally {
        if (!signal.aborted) pending = undefined;
      }
    }
    return { refresh, poll: () => { if (!denied && !pending) void refresh(); }, cancel: () => pending?.abort() };
  }, [sdk, sessionId]);

  useEffect(() => {
    setResult(null);
    setTarget(null);
    void check.refresh();
    const off = onReconnect?.(check.refresh);
    const timer = sessionId ? setInterval(check.poll, 30000) : undefined;
    return () => {
      clearInterval(timer);
      off?.();
      check.cancel();
      sdk.ui.withdrawNotice?.(blockedId, 'removed');
      sdk.ui.withdrawNotice?.(failedId, 'removed');
    };
  }, [sdk, check, onReconnect, sessionId]);

  const current = result?.sessionId === sessionId ? result : null;
  const failures = current?.failures;
  const unavailable = !!current?.unavailable;
  useEffect(() => {
    if (!sessionId || !failures) {
      sdk.ui.withdrawNotice?.(failedId, failures === 0 && !unavailable ? 'resolved' : 'removed');
      return;
    }
    let active = true;
    sdk.ui.publishNotice?.({
      id: failedId, sessionId, viewId, suppressWhenVisible: true,
      title: zh ? '子代理执行失败' : 'Subagent failure',
      detail: failureMessage(failures, zh),
      action: { id: 'open_record',
        label: zh ? '查看团队' : 'View team',
        run: async () => {
          if (!active || !await check.refresh() || !active) return;
          setTarget(null);
          sdk.ui.navigate(viewId);
        },
      },
    });
    return () => { active = false; };
  }, [sdk, sessionId, check, failures, unavailable, zh]);

  useEffect(() => {
    if (!sessionId || !count) {
      sdk.ui.withdrawNotice?.(blockedId, count === 0 && sessionId ? 'resolved' : 'removed');
      setTarget(null);
      return;
    }
    let active = true;
    sdk.ui.publishNotice?.({
      id: blockedId, sessionId, viewId, suppressWhenVisible: true,
      title: zh ? '团队任务受阻' : 'Team tasks blocked',
      detail: zh ? `${count} 项任务需要检查依赖关系` : `Check dependencies for ${count} blocked ${count === 1 ? 'task' : 'tasks'}`,
      action: { id: 'open_record',
        label: zh ? '查看受阻任务' : 'View blocked tasks',
        run: () => {
          if (!active || sdk.scope.getSnapshot().sessionId !== sessionId) return;
          setTarget(sessionId);
          sdk.ui.navigate(viewId);
        },
      },
    });
    return () => { active = false; };
  }, [sdk, sessionId, count, zh]);

  const value = useMemo(() => sessionId ? {
    sessionId, blocked: target === sessionId, failures: failures ?? 0, unavailable, refresh: check.refresh,
  } : null, [sessionId, target, failures, unavailable, check]);
  return <Board.Provider value={value}><session.Publish value={value} />{children}</Board.Provider>;
}

export function failureMessage(failures: number, zh: boolean) {
  return zh ? `${failures} 个子代理执行失败，请在当前会话中检查执行记录。`
    : `${failures} ${failures === 1 ? 'subagent' : 'subagents'} failed. Check the execution record in this session.`;
}
