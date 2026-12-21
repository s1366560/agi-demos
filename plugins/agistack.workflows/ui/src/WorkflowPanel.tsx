import React, { useCallback, useEffect, useRef, useState } from 'react';
import { History, Play, Plus, Square, Workflow } from 'lucide-react';
import { useI18n, usePluginScope } from '@agistack/plugin-ui-sdk';
import type { PluginUiSdk } from '@agistack/plugin-ui-sdk';
import type { RegisterWorkflowRequest } from '@agistack/workflows-contracts/generated/RegisterWorkflowRequest';
import type { RunWorkflowRequest } from '@agistack/workflows-contracts/generated/RunWorkflowRequest';
import type { WorkflowRunDto } from '@agistack/workflows-contracts/generated/WorkflowRunDto';
import type { WorkflowSummaryDto } from '@agistack/workflows-contracts/generated/WorkflowSummaryDto';
import { AgentStep, boundStep } from './AgentStep';
import { useWorkflowReport, useWorkflowSdk } from './WorkflowProvider';
import { translateWorkflows } from './locale';
import type { WorkflowsI18nKey } from './locale';

const CANCELLABLE_RUN_STATUSES = new Set(['running', 'awaiting_approval', 'resumable']);

export function WorkflowPanel() {
  const sdk = useWorkflowSdk();
  const report = useWorkflowReport();
  if (!sdk) return null;
  if (report?.snapshot?.revoked) {
    const zh = sdk.scope.getSnapshot().locale.startsWith('zh');
    return (
      <div className="card-title">
        <span role="status">
          {zh
            ? '当前会话的工作流记录不可用。'
            : 'Workflow records are unavailable for this session.'}
        </span>
        <button type="button" className="btn sm" onClick={report.refresh}>
          {zh ? '重新检查' : 'Check again'}
        </button>
      </div>
    );
  }
  return <WorkflowEditor sdk={sdk} />;
}

function statusLabel(status: string, zh: boolean) {
  const states: Record<string, string> = {
    completed: '已完成',
    failed: '失败',
    interrupted: '已中断',
    resumable: '可恢复',
    cancelled: '已取消',
    rejected: '已拒绝',
    approved: '已批准',
    awaiting_approval: '等待批准',
    running: '运行中',
  };
  return Object.hasOwn(states, status) ? (zh ? states[status] : status) : zh ? '状态未知' : 'Unknown';
}

function GateOutput({
  step,
  busy,
  decide,
  zh,
  tr,
}: {
  step: WorkflowRunDto['steps'][number];
  busy: boolean;
  decide?: (call: string, approve: boolean) => void;
  zh: boolean;
  tr: (key: WorkflowsI18nKey) => string;
}) {
  if (!['completed', 'approved', 'awaiting_approval', 'rejected'].includes(step.status)) {
    return <>{zh ? '请检查此步骤的执行记录。' : 'Check the execution record for this step.'}</>;
  }
  if (step.kind !== 'approval_gate') return <>{step.output}</>;
  try {
    const data = JSON.parse(step.output);
    const id = data?.approval_call_id;
    if (typeof id !== 'string' || !id || typeof data.prompt !== 'string') {
      return <>{tr('workflows.invalidGate')}</>;
    }
    return (
      <>
        {data.prompt}
        {decide && step.status === 'awaiting_approval' && (
          <>
            <button
              className="btn sm primary"
              type="button"
              disabled={busy}
              onClick={() => decide(id, true)}
            >
              {tr('workflows.approve')}
            </button>
            <button
              className="btn sm"
              type="button"
              disabled={busy}
              onClick={() => decide(id, false)}
            >
              {tr('workflows.reject')}
            </button>
          </>
        )}
      </>
    );
  } catch {
    return <>{tr('workflows.invalidGate')}</>;
  }
}

function readInput(raw: string, invalidMessage: string): RunWorkflowRequest['input'] {
  if (!raw.trim()) return undefined;
  try {
    const parsed: unknown = JSON.parse(raw);
    if (parsed && typeof parsed === 'object' && !Array.isArray(parsed)) {
      return parsed as Record<string, unknown>;
    }
  } catch {
    /* invalid JSON is handled like a non-object input */
  }
  throw new Error(invalidMessage);
}

function WorkflowEditor({ sdk }: { sdk: PluginUiSdk }) {
  const {
    sessionId: activeSessionId,
    workspaceRevision: revision,
    workspaceGeneration,
    locale: scopeLocale,
  } = usePluginScope(sdk);
  const { t, locale: i18nLocale } = useI18n();
  const activeLocale = scopeLocale || i18nLocale;
  const zh = activeLocale.startsWith('zh');
  const tr = useCallback(
    (key: WorkflowsI18nKey, params?: Record<string, string | number>) =>
      translateWorkflows(key, activeLocale, t, params),
    [activeLocale, t],
  );
  const report = useWorkflowReport();
  const target = report?.snapshot?.target;
  const trace = useRef<HTMLDivElement>(null);
  const workflowRoutes = sdk.routes;
  const generation = useRef(0);

  const [registered, setRegistered] = useState(false);
  const [registering, setRegistering] = useState(false);
  const [workflows, setWorkflows] = useState<WorkflowSummaryDto[]>([]);
  const [wfId, setWfId] = useState('');
  const [wfName, setWfName] = useState('');
  const [wfPrompt, setWfPrompt] = useState('');
  const [wfGate, setWfGate] = useState(false);
  const [input, setInput] = useState('');
  const [runId, setRunId] = useState('');
  const [restoring, setRestoring] = useState(false);
  const [loadingRuns, setLoadingRuns] = useState(false);
  const [cancellingRunId, setCancellingRunId] = useState<string | null>(null);
  const [lastRun, setLastRun] = useState<WorkflowRunDto | null>(null);
  const [recentRuns, setRecentRuns] = useState<WorkflowRunDto[]>([]);
  const [runningWfId, setRunningWfId] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  const busy = runningWfId !== null || restoring || registering || cancellingRunId !== null;

  const load = useCallback(async () => {
    const ticket = ++generation.current;
    const query = activeSessionId
      ? '?' + new URLSearchParams({ session_id: activeSessionId })
      : '';
    try {
      setError(null);
      const wfs = await workflowRoutes.fetch<WorkflowSummaryDto[]>('/workflows' + query);
      if (ticket !== generation.current) return;
      setWorkflows(wfs);
    } catch {
      if (ticket === generation.current) {
        const chinese = sdk.scope.getSnapshot().locale.startsWith('zh');
        setError(chinese ? '无法读取工作流列表。' : 'Could not load workflows.');
      }
    }
  }, [workflowRoutes, activeSessionId, sdk]);

  useEffect(() => {
    setWorkflows([]);
    setRegistered(false);
    setRegistering(false);
    setInput('');
    setRunId('');
    setRestoring(false);
    setLoadingRuns(false);
    setCancellingRunId(null);
    setWfId('');
    setWfName('');
    setWfPrompt('');
    setWfGate(false);
    setLastRun(null);
    setRecentRuns([]);
    setRunningWfId(null);
    void load();
    return () => {
      generation.current++;
    };
  }, [load, revision, workspaceGeneration]);

  const handleRegisterWorkflow = async (e: React.FormEvent): Promise<void> => {
    e.preventDefault();
    const ticket = generation.current;
    if (busy || !workflowRoutes || !wfId.trim() || !wfName.trim() || !wfPrompt.trim()) return;
    try {
      setError(null);
      setRegistering(true);
      setRegistered(false);
      const steps: Array<Record<string, unknown>> = [
        {
          kind: 'agent_prompt',
          id: 'step-1',
          prompt: wfPrompt.trim(),
        },
      ];
      if (wfGate) {
        steps.push({
          kind: 'approval_gate',
          id: 'gate-1',
          prompt: zh
            ? `是否批准工作流“${wfName.trim()}”继续执行？`
            : `Approve workflow "${wfName.trim()}" continuation?`,
        });
      }
      const req: RegisterWorkflowRequest = {
        id: wfId.trim(),
        name: wfName.trim(),
        description: wfPrompt.trim().slice(0, 120),
        steps,
      };
      await workflowRoutes.fetch<WorkflowSummaryDto>('/workflows', {
        method: 'POST',
        body: JSON.stringify(req),
      });
      if (ticket !== generation.current) return;
      setWfId('');
      setWfName('');
      setWfPrompt('');
      setWfGate(false);
      setRegistered(true);
      setRegistering(false);
      await load();
    } catch {
      if (ticket === generation.current) {
        setRegistering(false);
        setError(
          zh
            ? '注册结果待核实，请先检查工作流列表。'
            : 'Registration was not confirmed. Check the workflow list before trying again.',
        );
      }
    }
  };

  const showRun = (result: WorkflowRunDto) => {
    setRegistered(false);
    setRunId(result.run_id);
    setLastRun(result);
    setRecentRuns((prev) =>
      [result, ...prev.filter((r) => r.run_id !== result.run_id)].slice(0, 20),
    );
  };

  const loadRunsHistory = async (): Promise<void> => {
    if (loadingRuns) return;
    const ticket = generation.current;
    const params = new URLSearchParams({ limit: '20' });
    if (activeSessionId) params.set('session_id', activeSessionId);
    setLoadingRuns(true);
    setError(null);
    try {
      const runs = await workflowRoutes.fetch<WorkflowRunDto[]>(`/runs?${params.toString()}`);
      if (ticket !== generation.current) return;
      setRecentRuns(Array.isArray(runs) ? runs : []);
    } catch {
      if (ticket === generation.current) {
        setError(zh ? '无法加载工作流运行历史。' : 'Could not load workflow run history.');
      }
    } finally {
      if (ticket === generation.current) setLoadingRuns(false);
    }
  };

  const cancelRun = async (targetRunId: string): Promise<void> => {
    if (busy || !targetRunId.trim()) return;
    const ticket = generation.current;
    setCancellingRunId(targetRunId);
    setError(null);
    try {
      const updated = await workflowRoutes.fetch<WorkflowRunDto>(
        `/runs/${encodeURIComponent(targetRunId)}/cancel`,
        { method: 'POST' },
      );
      if (ticket !== generation.current) return;
      if (updated && updated.run_id) {
        report?.observe(updated);
        setLastRun((prev) => (prev?.run_id === updated.run_id ? { ...prev, ...updated } : prev));
        setRecentRuns((prev) =>
          prev.map((r) => (r.run_id === updated.run_id ? { ...r, ...updated } : r)),
        );
      }
    } catch {
      if (ticket === generation.current) setError(tr('workflows.cancelFailed'));
    } finally {
      if (ticket === generation.current) setCancellingRunId(null);
    }
  };

  // Persist no inputs or approvals in browser storage. The authorized
  // session and run ID suffice even when the old definition no longer exists.
  const restore = async (id: string) => {
    if (busy || !activeSessionId || !id.trim()) return;
    const ticket = generation.current;
    const expected = id.trim();
    const query = new URLSearchParams({ session_id: activeSessionId, run_id: expected });
    setRestoring(true);
    setLastRun(null);
    setError(null);
    try {
      const result = await workflowRoutes.fetch<WorkflowRunDto>('/workflows?' + query);
      if (ticket !== generation.current) return;
      if (result.session_id !== activeSessionId || result.run_id !== expected) {
        throw new Error(tr('workflows.runUnavailable'));
      }
      report?.observe(result);
      showRun(result);
    } catch {
      if (ticket === generation.current) {
        void report?.refresh();
        setError(tr('workflows.loadRunFailed'));
      }
    } finally {
      if (ticket === generation.current) setRestoring(false);
    }
  };

  useEffect(() => {
    if (!target || busy) return;
    report?.clearTarget();
    void restore(target);
  }, [target, busy]);

  useEffect(() => {
    if (lastRun) trace.current?.focus();
  }, [lastRun]);

  const handleRunWorkflow = async (id: string, request?: RunWorkflowRequest): Promise<void> => {
    if (!workflowRoutes || busy) return;
    const ticket = generation.current;
    const sid = activeSessionId ?? undefined;
    let payload: RunWorkflowRequest;
    try {
      payload = request ?? { session_id: sid, input: readInput(input, tr('workflows.inputInvalid')) };
    } catch {
      setError(tr('workflows.inputInvalid'));
      return;
    }
    setRunningWfId(id);
    setRegistered(false);
    try {
      setError(null);
      const res = await workflowRoutes.fetch<WorkflowRunDto>(
        `/workflows/${encodeURIComponent(id)}/run`,
        {
          method: 'POST',
          body: JSON.stringify(payload),
        },
      );
      if (
        (sid && res.session_id !== sid) ||
        res.workflow_id !== id ||
        (request?.resume_run_id && res.run_id !== request.resume_run_id) ||
        (request?.decision && res.run_id !== request.decision.run_id)
      ) {
        throw new Error(tr('workflows.runUnavailable'));
      }
      report?.observe(res);
      if (ticket === generation.current) showRun(res);
    } catch {
      void report?.refresh();
      if (ticket === generation.current) {
        if (request?.decision || request?.resume_run_id) {
          setLastRun(null);
          setError(
            request.resume_run_id
              ? tr('workflows.resumeUnconfirmed')
              : tr('workflows.decisionUnconfirmed'),
          );
        } else {
          setError(
            zh
              ? '运行结果待核实，重新执行前请检查运行记录。'
              : 'The run was not confirmed. Check its execution record before starting another run.',
          );
        }
      }
    } finally {
      if (ticket === generation.current) setRunningWfId(null);
    }
  };

  const steps =
    lastRun?.steps.map((s) =>
      s.kind === 'agent_prompt' && s.status === 'resumable' ? boundStep(s.output) : undefined,
    ) ?? [];
  const bound = steps.some(Boolean);
  const retry = steps.some((s) => s?.status === 'failed' && s.actions.includes('resume'));
  const remaining = report?.snapshot?.rows.filter((row) => row.run_id !== lastRun?.run_id) ?? [];
  const history = recentRuns.filter(
    (row) => row.run_id !== lastRun?.run_id && !remaining.some((r) => r.run_id === row.run_id),
  );

  return (
    <section className="card">
      {error ? (
        <div className="card-title">
          <span role="status">{error}</span>
          <button type="button" className="btn sm" disabled={busy} onClick={() => void load()}>
            {zh ? '检查工作流列表' : 'Check workflows'}
          </button>
        </div>
      ) : (
        registered && <span role="status">{zh ? '工作流已注册。' : 'Workflow registered.'}</span>
      )}
      {report?.snapshot && (report.snapshot.unavailable || remaining.length > 0) && (
        <div className="workflow-issues">
          <div className="card-title">
            <span role="status">
              {report.snapshot.unavailable
                ? zh
                  ? '暂时无法检查运行记录。'
                  : 'Could not check workflow runs.'
                : zh
                  ? '近期失败或中断的运行'
                  : 'Recent failed or interrupted runs'}
            </span>
            <button className="btn sm" type="button" disabled={busy} onClick={report.refresh}>
              {zh ? '重新检查' : 'Check again'}
            </button>
          </div>
          {remaining.map((row) => (
            <div className="worktree-row" key={row.run_id}>
              <span className="mono">
                {row.run_id} · {statusLabel(row.status, zh)}
              </span>
              <button
                type="button"
                className="btn sm"
                disabled={busy}
                onClick={() => void restore(row.run_id)}
              >
                {zh ? '查看详情' : 'View details'}
              </button>
            </div>
          ))}
        </div>
      )}
      <div className="card-title">
        <span className="card-title-left">
          <Workflow size={15} />
          {tr('workflows.title')}
        </span>
        <div style={{ display: 'inline-flex', alignItems: 'center', gap: 8 }}>
          <button
            type="button"
            className="btn sm"
            disabled={loadingRuns}
            onClick={() => void loadRunsHistory()}
          >
            <History size={12} />
            {loadingRuns ? tr('workflows.loading') : tr('workflows.loadHistory')}
          </button>
          <span className="count-badge">{workflows.length}</span>
        </div>
      </div>

      <form onSubmit={(e) => void handleRegisterWorkflow(e)} className="plugin-form-grid">
        <input
          aria-label={tr('workflows.idLabel')}
          className="text-input mono"
          placeholder={tr('workflows.idPlaceholder')}
          value={wfId}
          onChange={(e) => setWfId(e.target.value)}
          required
        />
        <input
          aria-label={tr('workflows.nameLabel')}
          className="text-input"
          placeholder={tr('workflows.namePlaceholder')}
          value={wfName}
          onChange={(e) => setWfName(e.target.value)}
          required
        />
        <input
          aria-label={tr('workflows.promptLabel')}
          className="text-input"
          placeholder={tr('workflows.promptPlaceholder')}
          value={wfPrompt}
          onChange={(e) => setWfPrompt(e.target.value)}
          required
        />
        <small className="card-subtitle">
          {zh ? '引用嵌套输入字段，例如' : 'Reference nested input values with'}{' '}
          <code>{'{{input.project.name}}'}</code>.
        </small>
        <label
          className="toggle-switch toggle-switch-labeled"
          style={{ height: 32, justifyContent: 'flex-start' }}
        >
          <input
            type="checkbox"
            checked={wfGate}
            onChange={(e) => setWfGate(e.target.checked)}
          />
          <span className="toggle-track" aria-hidden="true">
            <span className="toggle-thumb" />
          </span>
          <span>{tr('workflows.addGate')}</span>
        </label>
        <button type="submit" className="btn primary" disabled={busy}>
          <Plus size={14} />
          {tr('workflows.register')}
        </button>
      </form>

      {activeSessionId && (
        <form
          className="plugin-form-grid"
          onSubmit={(event) => {
            event.preventDefault();
            void restore(runId);
          }}
        >
          <input
            className="text-input mono"
            aria-label={tr('workflows.runIdLabel')}
            placeholder={tr('workflows.runIdPlaceholder')}
            disabled={busy}
            value={runId}
            onChange={(event) => setRunId(event.target.value)}
          />
          <button type="submit" className="btn sm" disabled={busy || !runId.trim()}>
            {restoring ? tr('workflows.loading') : tr('workflows.loadRun')}
          </button>
        </form>
      )}
      {workflows.length > 0 && (
        <label className="form-label">
          {tr('workflows.inputLabel')}
          <input
            className="text-input mono"
            aria-label={tr('workflows.inputLabel')}
            placeholder={tr('workflows.inputPlaceholder')}
            value={input}
            disabled={busy}
            onChange={(event) => setInput(event.target.value)}
          />
        </label>
      )}

      {workflows.length === 0 ? (
        <div className="empty-state">{tr('workflows.empty')}</div>
      ) : (
        <div className="panel-grid-3">
          {workflows.map((wf) => (
            <article key={wf.id} className="sub-card">
              <div
                style={{
                  display: 'flex',
                  justifyContent: 'space-between',
                  alignItems: 'center',
                  gap: 8,
                }}
              >
                <strong>{wf.name}</strong>
                <span className="pill">{tr('workflows.stepsCount', { count: wf.step_count })}</span>
              </div>
              <div className="card-subtitle">{wf.description}</div>
              <div
                style={{
                  display: 'flex',
                  justifyContent: 'space-between',
                  alignItems: 'center',
                  gap: 8,
                  marginTop: 'auto',
                  paddingTop: 6,
                  borderTop: '1px solid var(--border-hairline)',
                }}
              >
                <span className="mono" style={{ fontSize: 11, color: 'var(--text-muted)' }}>
                  {wf.id}
                </span>
                <button
                  type="button"
                  className="btn sm primary"
                  disabled={busy}
                  onClick={() => void handleRunWorkflow(wf.id)}
                >
                  <Play size={11} />
                  {runningWfId === wf.id ? tr('workflows.running') : tr('workflows.run')}
                </button>
              </div>
            </article>
          ))}
        </div>
      )}

      {lastRun && (
        <div className="workflow-trace" tabIndex={-1} ref={trace}>
          <div
            style={{
              display: 'flex',
              justifyContent: 'space-between',
              alignItems: 'center',
              gap: 8,
              paddingBottom: 6,
              borderBottom: '1px solid var(--border-hairline)',
            }}
          >
            <span className="mono" style={{ color: 'var(--text-primary)' }}>
              {tr('workflows.lastRun', {
                runId: lastRun.run_id,
                workflowId: lastRun.workflow_id,
              })}
            </span>
            <div style={{ display: 'inline-flex', alignItems: 'center', gap: 6 }}>
              {CANCELLABLE_RUN_STATUSES.has(lastRun.status) && (
                <button
                  type="button"
                  className="btn sm danger"
                  disabled={busy}
                  onClick={() => void cancelRun(lastRun.run_id)}
                >
                  <Square size={11} />
                  {cancellingRunId === lastRun.run_id
                    ? tr('workflows.cancelling')
                    : tr('workflows.cancelRun')}
                </button>
              )}
              <span className={lastRun.status === 'completed' ? 'pill ok' : 'pill warn'}>
                {statusLabel(lastRun.status, zh)}
              </span>
            </div>
          </div>
          {lastRun.status === 'resumable' && !bound && (
            <p role="status">
              {zh
                ? '旧步骤没有可核对的操作编号，请先检查原会话的执行结果。'
                : 'This step has no verified operation ID. Check the original session before proceeding.'}
            </p>
          )}
          {bound && ['running', 'resumable'].includes(lastRun.status) && (
            <button
              type="button"
              className="btn sm"
              disabled={busy}
              onClick={() =>
                void handleRunWorkflow(lastRun.workflow_id, {
                  session_id: lastRun.session_id,
                  resume_run_id: lastRun.run_id,
                })
              }
            >
              {retry ? (zh ? '继续' : 'Resume') : zh ? '核对原步骤' : 'Check original step'}
            </button>
          )}
          {lastRun.status === 'interrupted' && (
            <p role="status">{tr('workflows.interruptedHint')}</p>
          )}
          {lastRun.steps.map((st, idx) => (
            <div key={`${st.step_id}-${idx}`} className="mono" style={{ fontSize: 12 }}>
              <span
                style={{
                  color:
                    st.status === 'completed' || st.status === 'approved'
                      ? 'var(--success-text)'
                      : 'var(--warning-text)',
                }}
              >
                [{statusLabel(st.status, zh)}]
              </span>{' '}
              <span style={{ color: 'var(--text-primary)' }}>{st.step_id}</span>{' '}
              <span style={{ color: 'var(--text-muted)' }}>({st.kind}):</span>{' '}
              <span style={{ color: 'var(--text-secondary)' }}>
                {steps[idx] && ['running', 'resumable'].includes(lastRun.status) ? (
                  <AgentStep
                    key={JSON.stringify([lastRun.run_id, steps[idx]])}
                    data={steps[idx]}
                    session={lastRun.session_id}
                    busy={busy}
                    submit={(intervention) =>
                      void handleRunWorkflow(lastRun.workflow_id, {
                        session_id: lastRun.session_id,
                        resume_run_id: lastRun.run_id,
                        intervention,
                      })
                    }
                  />
                ) : (
                  <GateOutput
                    step={st}
                    busy={busy}
                    zh={zh}
                    tr={tr}
                    decide={
                      lastRun.status === 'awaiting_approval'
                        ? (call, approve) => {
                            void handleRunWorkflow(lastRun.workflow_id, {
                              session_id: lastRun.session_id,
                              decision: {
                                run_id: lastRun.run_id,
                                approval_call_id: call,
                                approve,
                              },
                            });
                          }
                        : undefined
                    }
                  />
                )}
              </span>
            </div>
          ))}
        </div>
      )}

      {history.length > 0 && (
        <div style={{ display: 'flex', flexDirection: 'column', gap: 6 }}>
          <div className="form-label">{tr('workflows.recentRuns', { count: history.length })}</div>
          {history.slice(0, 8).map((run) => (
            <div key={run.run_id} className="worktree-row">
              <span className="mono">
                {run.workflow_id} · {run.run_id} · {run.session_id} ·{' '}
                {tr('workflows.stepsCount', { count: run.steps.length })}
              </span>
              {(run.status === 'awaiting_approval' ||
                run.status === 'resumable' ||
                (run.status === 'running' &&
                  run.steps.some(
                    (s) =>
                      s.kind === 'agent_prompt' &&
                      s.status === 'resumable' &&
                      boundStep(s.output),
                  ))) &&
                run.run_id !== lastRun?.run_id && (
                  <button
                    type="button"
                    className="btn sm"
                    disabled={busy}
                    onClick={() => (activeSessionId ? void restore(run.run_id) : showRun(run))}
                  >
                    {tr('workflows.review')}
                  </button>
                )}
              {CANCELLABLE_RUN_STATUSES.has(run.status) && (
                <button
                  type="button"
                  className="btn sm danger"
                  disabled={busy}
                  onClick={() => void cancelRun(run.run_id)}
                >
                  {cancellingRunId === run.run_id
                    ? tr('workflows.cancelling')
                    : tr('workflows.cancelRun')}
                </button>
              )}
              <span className={run.status === 'completed' ? 'pill ok' : 'pill warn'}>
                {statusLabel(run.status, zh)}
              </span>
            </div>
          ))}
        </div>
      )}
    </section>
  );
}
