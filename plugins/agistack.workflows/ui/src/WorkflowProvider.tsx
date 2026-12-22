import { createContext, useCallback, useContext, useEffect, useMemo, useState } from 'react';
import { usePluginScope, type ClientPluginProviderProps, type PluginUiSdk } from '@agistack/plugin-ui-sdk';
import type { WorkflowSummaryDto } from '@agistack/workflows-contracts/generated/WorkflowSummaryDto';
import type { WorkflowIssueDto } from '@agistack/workflows-contracts/generated/WorkflowIssueDto';
import type { WorkflowRunDto } from '@agistack/workflows-contracts/generated/WorkflowRunDto';

const Context = createContext<PluginUiSdk | null>(null);
export const useWorkflowSdk = () => useContext(Context);

export function useWorkflowCount() {
  const sdk = useWorkflowSdk();
  return useCallback(async () => {
    if (!sdk) return 0;
    const workflows = await sdk.routes.fetch<WorkflowSummaryDto[]>('/workflows');
    return workflows.length;
  }, [sdk]);
}

const noticeId = 'workflow-attention';
const viewId = 'agistack.orchestration:schedules';
const needsAttention = (run: WorkflowIssueDto) => !!run.run_id &&
  ['failed', 'interrupted', 'resumable'].includes(run.status);
interface Status {
  scope: string;
  rows: WorkflowIssueDto[];
  unavailable: boolean;
  target?: string;
  revoked?: boolean;
}
interface Report {
  snapshot?: Status;
  refresh: () => void;
  observe: (run: WorkflowRunDto) => void;
  clearTarget: () => void;
}
const Issues = createContext<Report | null>(null);
export const useWorkflowReport = () => useContext(Issues);

export function WorkflowProvider({ sdk, hostRuntime, children }: ClientPluginProviderProps) {
  const { sessionId, locale, workspaceGeneration, workspaceRevision } = usePluginScope(sdk);
  const scope = JSON.stringify([sessionId, workspaceGeneration, workspaceRevision]);
  const zh = locale.startsWith('zh');
  const [state, setState] = useState<Status>();
  const onReconnect = hostRuntime.onReconnect;
  const available = hostRuntime.isViewAvailable?.(viewId) ?? true;
  const check = useMemo(() => {
    let pending: AbortController | undefined;
    let denied = false;
    const current = () => {
      const now = sdk.scope.getSnapshot();
      return JSON.stringify([now.sessionId, now.workspaceGeneration, now.workspaceRevision]) === scope;
    };
    async function refresh() {
      if (!sessionId || !current() || !sdk.ui.publishNotice) return;
      const principal = sdk.auth.getPrincipal();
      if (principal && !principal.permissions.some(p => p === '*' || p === 'agistack.workflows:*' || p === 'agistack.workflows:read')) {
        denied = true;
        pending?.abort();
        setState({ scope, rows: [], unavailable: false, revoked: true });
        return;
      }
      pending?.abort();
      pending = new AbortController();
      const { signal } = pending;
      const query = new URLSearchParams({ session_id: sessionId, view: 'attention' });
      try {
        const response = await sdk.routes.fetch<WorkflowIssueDto[]>('/workflows?' + query, { signal });
        if (signal.aborted || !current()) return;
        // A legacy module ignores the view and returns workflow definitions.
        const rows = response.filter(needsAttention).map(({ run_id, status }) => ({ run_id, status }));
        denied = false;
        setState(prev => ({ scope, rows, unavailable: false, target: prev?.scope === scope ? prev.target : undefined }));
        return rows;
      } catch (error) {
        if (signal.aborted || !current()) return;
        if ([401, 403, 404, 409].includes((error as { status?: number })?.status ?? 0)) {
          denied = true;
          setState({ scope, rows: [], unavailable: false, revoked: true });
        } else {
          setState(prev => ({ scope, rows: prev?.scope === scope ? prev.rows : [], unavailable: true, revoked: denied }));
        }
      } finally {
        if (!signal.aborted) pending = undefined;
      }
    }
    function observe(run: WorkflowRunDto) {
      if (!sessionId || !current() || !sdk.ui.publishNotice || denied || run.session_id !== sessionId) return;
      pending?.abort();
      pending = undefined;
      setState(prev => {
        const rows = prev?.scope === scope ? prev.rows.filter(r => r.run_id !== run.run_id) : [];
        if (needsAttention(run)) rows.unshift({ run_id: run.run_id, status: run.status });
        return { scope, rows, unavailable: false };
      });
    }
    return { refresh, observe, poll: () => { if (!pending && !denied) void refresh(); }, cancel: () => pending?.abort() };
  }, [sdk, scope, sessionId]);

  useEffect(() => {
    setState(undefined);
    void check.refresh();
    const off = onReconnect?.(check.refresh);
    const timer = sessionId ? setInterval(check.poll, 30000) : undefined;
    return () => {
      clearInterval(timer);
      off?.();
      check.cancel();
      sdk.ui.withdrawNotice?.(noticeId, 'removed');
    };
  }, [check, sdk, sessionId, onReconnect]);

  const snapshot = state?.scope === scope ? state : undefined;
  const count = snapshot?.revoked ? undefined : snapshot?.rows.length;
  const first = snapshot?.rows[0]?.run_id;
  const unavailable = !!snapshot?.unavailable;
  useEffect(() => {
    if (!count || !sessionId || !first) {
      sdk.ui.withdrawNotice?.(noticeId, count === 0 && !unavailable ? 'resolved' : 'removed');
      return;
    }
    let active = true;
    sdk.ui.publishNotice?.({
      id: noticeId, sessionId, viewId: available ? viewId : undefined, suppressWhenVisible: available,
      title: zh ? '工作流需要检查' : 'Workflow needs attention',
      detail: !available
        ? zh ? '工作流面板不可用，请在当前会话中检查执行记录。' : 'The workflow panel is unavailable. Check the execution record in this session.'
        : zh ? `${count} 次运行失败或中断，请检查执行记录。` :
          `${count} failed or interrupted ${count === 1 ? 'run' : 'runs'}. Check the execution record.`,
      action: available ? { id: 'open_record',
        label: zh ? '查看运行记录' : 'View run',
        run: async () => {
          if (!active) return;
          const rows = await check.refresh();
          if (!active || !rows?.some(row => row.run_id === first)) return;
          setState(prev => prev && { ...prev, target: first });
          sdk.ui.navigate(viewId);
        },
      } : undefined,
    });
    return () => { active = false; };
  }, [sdk, sessionId, check, count, first, zh, unavailable, available]);
  const report = useMemo(() => ({
    snapshot, refresh: check.refresh, observe: check.observe,
    clearTarget: () => setState(prev => prev && { ...prev, target: undefined }),
  }), [check, snapshot]);
  return <Context.Provider value={sdk}><Issues.Provider value={report}>{children}</Issues.Provider></Context.Provider>;
}
