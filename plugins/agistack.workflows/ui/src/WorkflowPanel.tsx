import React, { useCallback, useEffect, useRef, useState } from 'react';
import { History, Play, Plus, Square, Workflow } from 'lucide-react';
import { useI18n, usePluginScope } from '@agistack/plugin-ui-sdk';
import { useWorkflowSdk } from './WorkflowProvider';
import { translateWorkflows, type WorkflowsI18nKey } from './locale';
import type { RegisterWorkflowRequest } from '@agistack/workflows-contracts/generated/RegisterWorkflowRequest';
import type { RunWorkflowRequest } from '@agistack/workflows-contracts/generated/RunWorkflowRequest';
import type { WorkflowRunDto } from '@agistack/workflows-contracts/generated/WorkflowRunDto';
import type { WorkflowSummaryDto } from '@agistack/workflows-contracts/generated/WorkflowSummaryDto';
import type { PluginUiSdk } from '@agistack/plugin-ui-sdk';

const CANCELLABLE_RUN_STATUSES = new Set(['running', 'awaiting_approval', 'resumable']);

export function WorkflowPanel() {
  const sdk = useWorkflowSdk();
  return sdk ? <WorkflowEditor sdk={sdk} /> : null;
}

function GateOutput({ step, busy, decide, tr }: {
  step: WorkflowRunDto['steps'][number];
  busy: boolean;
  decide?: (call: string, approve: boolean) => void;
  tr: (key: WorkflowsI18nKey) => string;
}) {
  if (step.kind !== 'approval_gate') return <>{step.output}</>;
  try {
    const data = JSON.parse(step.output);
    const id = data?.approval_call_id;
    if (typeof id !== 'string' || !id || typeof data.prompt !== 'string') return <>{tr('workflows.invalidGate')}</>;
    return <>
      {data.prompt}
      {decide && step.status === 'awaiting_approval' && <>
        <button className="btn sm primary" type="button" disabled={busy} onClick={() => decide(id, true)}>
          {tr('workflows.approve')}
        </button>
        <button className="btn sm" type="button" disabled={busy} onClick={() => decide(id, false)}>
          {tr('workflows.reject')}
        </button>
      </>}
    </>;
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
  } catch { /* invalid JSON is handled like a non-object input */ }
  throw new Error(invalidMessage);
}

function WorkflowEditor({ sdk }: { sdk: PluginUiSdk }) {
  const { sessionId: activeSessionId, workspaceRevision: revision, workspaceGeneration } = usePluginScope(sdk);
  const { t, locale } = useI18n();
  const tr = useCallback(
    (key: WorkflowsI18nKey, params?: Record<string, string | number>) =>
      translateWorkflows(key, locale, t, params),
    [locale, t],
  );
  const workflowRoutes = sdk.routes;
  const generation = useRef(0);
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

  const busy = runningWfId !== null || restoring || cancellingRunId !== null;
  const load = useCallback(async () => {
    const ticket = ++generation.current;
    const query = activeSessionId ? '?' + new URLSearchParams({ session_id: activeSessionId }) : '';
    try {
      setError(null);
      const wfs = await workflowRoutes.fetch<WorkflowSummaryDto[]>('/workflows' + query);
      if (ticket !== generation.current) return;
      setWorkflows(wfs);
    } catch (err) {
      if (ticket === generation.current) setError(String(err));
    }
  }, [workflowRoutes, activeSessionId]);

  useEffect(() => {
    setWorkflows([]);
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
    return () => { generation.current++; };
  }, [load, revision, workspaceGeneration]);

  const handleRegisterWorkflow = async (e: React.FormEvent): Promise<void> => {
    e.preventDefault();
    const ticket = generation.current;
    if (busy || !workflowRoutes || !wfId.trim() || !wfName.trim() || !wfPrompt.trim()) return;
    try {
      setError(null);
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
          prompt: `Approve workflow "${wfName.trim()}" continuation?`,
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
      await load();
    } catch (err) {
      if (ticket === generation.current) setError(String(err));
    }
  };

  const showRun = (result: WorkflowRunDto) => {
    setRunId(result.run_id);
    setLastRun(result);
    setRecentRuns(prev => [result, ...prev.filter(r => r.run_id !== result.run_id)].slice(0, 20));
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
    } catch (err) {
      if (ticket === generation.current) setError(err instanceof Error ? err.message : String(err));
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
      showRun(result);
    } catch {
      if (ticket === generation.current) setError(tr('workflows.loadRunFailed'));
    } finally {
      if (ticket === generation.current) setRestoring(false);
    }
  };

  const handleRunWorkflow = async (id: string, request?: RunWorkflowRequest): Promise<void> => {
    if (!workflowRoutes || busy) return;
    const ticket = generation.current;
    const sid = activeSessionId ?? undefined;
    setRunningWfId(id);
    try {
      setError(null);
      const res = await workflowRoutes.fetch<WorkflowRunDto>(
        `/workflows/${encodeURIComponent(id)}/run`,
        {
          method: 'POST',
          body: JSON.stringify(
            request ?? { session_id: sid, input: readInput(input, tr('workflows.inputInvalid')) } satisfies RunWorkflowRequest,
          ),
        },
      );
      if (ticket !== generation.current) return;
      if ((sid && res.session_id !== sid) || res.workflow_id !== id ||
          (request?.resume_run_id && res.run_id !== request.resume_run_id) ||
          (request?.decision && res.run_id !== request.decision.run_id)) {
        throw new Error(tr('workflows.runUnavailable'));
      }
      showRun(res);
    } catch (err) {
      if (ticket === generation.current) {
        if (request?.decision || request?.resume_run_id) {
          setLastRun(null);
          setError(
            request.resume_run_id
              ? tr('workflows.resumeUnconfirmed')
              : tr('workflows.decisionUnconfirmed'),
          );
        } else {
          setError(err instanceof Error ? err.message : String(err));
        }
      }
    } finally {
      if (ticket === generation.current) setRunningWfId(null);
    }
  };

  return (
    <>
      {error && (
        <div role="alert">
          <span className="pill err">{error}</span>
        </div>
      )}

      <section className="card">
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
          <form className="plugin-form-grid" onSubmit={event => {
            event.preventDefault();
            void restore(runId);
          }}>
            <input className="text-input mono" aria-label={tr('workflows.runIdLabel')} placeholder={tr('workflows.runIdPlaceholder')}
              disabled={busy} value={runId} onChange={event => setRunId(event.target.value)} />
            <button type="submit" className="btn sm" disabled={busy || !runId.trim()}>
              {restoring ? tr('workflows.loading') : tr('workflows.loadRun')}
            </button>
          </form>
        )}
        {workflows.length > 0 && (
          <label className="form-label">
            {tr('workflows.inputLabel')}
            <input className="text-input mono" aria-label={tr('workflows.inputLabel')}
              placeholder={tr('workflows.inputPlaceholder')} value={input} disabled={busy}
              onChange={event => setInput(event.target.value)} />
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
          <div className="workflow-trace">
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
                {tr('workflows.lastRun', { runId: lastRun.run_id, workflowId: lastRun.workflow_id })}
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
                    {cancellingRunId === lastRun.run_id ? tr('workflows.cancelling') : tr('workflows.cancelRun')}
                  </button>
                )}
                <span className={lastRun.status === 'completed' ? 'pill ok' : 'pill warn'}>
                  {lastRun.status}
                </span>
              </div>
            </div>
            {lastRun.status === 'resumable' && (
              <button type="button" className="btn sm" disabled={busy} onClick={() => void handleRunWorkflow(lastRun.workflow_id, {
                session_id: lastRun.session_id, resume_run_id: lastRun.run_id,
              })}>{tr('workflows.resume')}</button>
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
                  [{st.status}]
                </span>{' '}
                <span style={{ color: 'var(--text-primary)' }}>{st.step_id}</span>{' '}
                <span style={{ color: 'var(--text-muted)' }}>({st.kind}):</span>{' '}
                <span style={{ color: 'var(--text-secondary)' }}>
                  <GateOutput step={st} busy={busy} tr={tr}
                    decide={lastRun.status === 'awaiting_approval' ? (call, approve) => {
                      void handleRunWorkflow(lastRun.workflow_id, {
                        session_id: lastRun.session_id,
                        decision: { run_id: lastRun.run_id, approval_call_id: call, approve },
                      });
                    } : undefined}
                  />
                </span>
              </div>
            ))}
          </div>
        )}

        {recentRuns.length > 0 && (
          <div style={{ display: 'flex', flexDirection: 'column', gap: 6 }}>
            <div className="form-label">{tr('workflows.recentRuns', { count: recentRuns.length })}</div>
            {recentRuns.slice(0, 8).map((run) => (
              <div key={run.run_id} className="worktree-row">
                <span className="mono">
                  {run.workflow_id} · {run.run_id} · {run.session_id} · {tr('workflows.stepsCount', { count: run.steps.length })}
                </span>
                {(run.status === 'awaiting_approval' || run.status === 'resumable') && run.run_id !== lastRun?.run_id && (
                  <button type="button" className="btn sm" disabled={busy} onClick={() => activeSessionId ? void restore(run.run_id) : showRun(run)}>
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
                    {cancellingRunId === run.run_id ? tr('workflows.cancelling') : tr('workflows.cancelRun')}
                  </button>
                )}
                <span className={run.status === 'completed' ? 'pill ok' : 'pill warn'}>
                  {run.status}
                </span>
              </div>
            ))}
          </div>
        )}
      </section>
    </>
  );
}
