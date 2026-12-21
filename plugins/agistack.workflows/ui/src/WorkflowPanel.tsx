import React, { useCallback, useEffect, useRef, useState } from 'react';
import { Play, Plus, Workflow } from 'lucide-react';
import { AgentStep, boundStep } from './AgentStep';
import { useI18n, usePluginScope } from '@agistack/plugin-ui-sdk';
import { useWorkflowSdk } from './WorkflowProvider';
import type { RegisterWorkflowRequest } from '@agistack/workflows-contracts/generated/RegisterWorkflowRequest';
import type { RunWorkflowRequest } from '@agistack/workflows-contracts/generated/RunWorkflowRequest';
import type { WorkflowRunDto } from '@agistack/workflows-contracts/generated/WorkflowRunDto';
import type { WorkflowSummaryDto } from '@agistack/workflows-contracts/generated/WorkflowSummaryDto';
import type { PluginUiSdk } from '@agistack/plugin-ui-sdk';

export function WorkflowPanel() {
  const sdk = useWorkflowSdk();
  return sdk ? <WorkflowEditor sdk={sdk} /> : null;
}

function GateOutput({ step, busy, decide }: {
  step: WorkflowRunDto['steps'][number];
  busy: boolean;
  decide?: (call: string, approve: boolean) => void;
}) {
  if (step.kind !== 'approval_gate') return <>{step.output}</>;
  try {
    const data = JSON.parse(step.output);
    const id = data?.approval_call_id;
    if (typeof id !== 'string' || !id || typeof data.prompt !== 'string') return <>Invalid gate</>;
    return <>
      {data.prompt}
      {decide && step.status === 'awaiting_approval' && <>
        <button className="btn sm primary" type="button" disabled={busy} onClick={() => decide(id, true)}>Approve</button>
        <button className="btn sm" type="button" disabled={busy} onClick={() => decide(id, false)}>Reject</button>
      </>}
    </>;
  } catch {
    return <>Invalid gate</>;
  }
}

function readInput(raw: string): RunWorkflowRequest['input'] {
  if (!raw.trim()) return undefined;
  try {
    const parsed: unknown = JSON.parse(raw);
    if (parsed && typeof parsed === 'object' && !Array.isArray(parsed)) {
      return parsed as Record<string, unknown>;
    }
  } catch { /* invalid JSON is handled like a non-object input */ }
  throw new Error('Enter a JSON object for the workflow input.');
}

function WorkflowEditor({ sdk }: { sdk: PluginUiSdk }) {
  const { sessionId: activeSessionId, workspaceRevision: revision, workspaceGeneration } = usePluginScope(sdk);
  const workflowRoutes = sdk.routes;
  const zh = useI18n().locale==='zh-CN';
  const generation = useRef(0);
  const [workflows, setWorkflows] = useState<WorkflowSummaryDto[]>([]);
  const [wfId, setWfId] = useState('');
  const [wfName, setWfName] = useState('');
  const [wfPrompt, setWfPrompt] = useState('');
  const [wfGate, setWfGate] = useState(false);
  const [input, setInput] = useState('');
  const [runId, setRunId] = useState('');
  const [restoring, setRestoring] = useState(false);
  const [lastRun, setLastRun] = useState<WorkflowRunDto | null>(null);
  const [recentRuns, setRecentRuns] = useState<WorkflowRunDto[]>([]);
  const [runningWfId, setRunningWfId] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  const busy = runningWfId !== null || restoring;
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
        throw new Error('Workflow run unavailable.');
      }
      showRun(result);
    } catch {
      if (ticket === generation.current) setError('Could not load this run in the selected session.');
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
          body: JSON.stringify(request ?? { session_id: sid, input: readInput(input) } satisfies RunWorkflowRequest),
        },
      );
      if (ticket !== generation.current) return;
      if ((sid && res.session_id !== sid) || res.workflow_id !== id ||
          (request?.resume_run_id && res.run_id !== request.resume_run_id) ||
          (request?.decision && res.run_id !== request.decision.run_id)) {
        throw new Error('Workflow run unavailable.');
      }
      showRun(res);
    } catch (err) {
      if (ticket === generation.current) {
        if (request?.decision || request?.resume_run_id) {
          setLastRun(null);
          setError(request.resume_run_id ? 'Resume was not confirmed. Load the run to check its status.' : 'The decision was not confirmed. Load the run to check its status.');
        } else {
          setError(err instanceof Error ? err.message : String(err));
        }
      }
    } finally {
      if (ticket === generation.current) setRunningWfId(null);
    }
  };

  const steps = lastRun?.steps.map(s=>s.kind==='agent_prompt' && s.status==='resumable' ? boundStep(s.output) : undefined) ?? [];
  const bound = steps.some(Boolean);
  const retry = steps.some(s=>s?.status==='failed' && s.actions.includes('resume'));
  return (
    <>
      {error && (
        <div>
          <span className="pill err">{error}</span>
        </div>
      )}

      <section className="card">
        <div className="card-title">
          <span className="card-title-left">
            <Workflow size={15} />
            Declarative Workflows (.agents/workflows/*.yaml)
          </span>
          <span className="count-badge">{workflows.length}</span>
        </div>

        <form onSubmit={(e) => void handleRegisterWorkflow(e)} className="plugin-form-grid">
          <input
            aria-label="Workflow id"
            className="text-input mono"
            placeholder="Workflow ID (e.g. code-review)"
            value={wfId}
            onChange={(e) => setWfId(e.target.value)}
            required
          />
          <input
            aria-label="Workflow name"
            className="text-input"
            placeholder="Display name"
            value={wfName}
            onChange={(e) => setWfName(e.target.value)}
            required
          />
          <input
            aria-label="Workflow prompt"
            className="text-input"
            placeholder="Primary agent step prompt"
            value={wfPrompt}
            onChange={(e) => setWfPrompt(e.target.value)}
            required
          />
          <small className="card-subtitle">
            Reference nested input values with <code>{'{{input.project.name}}'}</code>.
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
            <span>Add HITL Approval Gate</span>
          </label>
          <button type="submit" className="btn primary" disabled={busy}>
            <Plus size={14} />
            Register Workflow
          </button>
        </form>

        {activeSessionId && (
          <form className="plugin-form-grid" onSubmit={event => {
            event.preventDefault();
            void restore(runId);
          }}>
            <input className="text-input mono" aria-label="Workflow run ID" placeholder="Run ID"
              disabled={busy} value={runId} onChange={event => setRunId(event.target.value)} />
            <button type="submit" className="btn sm" disabled={busy || !runId.trim()}>
              {restoring ? 'Loading…' : 'Load run'}
            </button>
          </form>
        )}
        {workflows.length > 0 && (
          <label className="form-label">
            Workflow input (JSON)
            <input className="text-input mono" aria-label="Workflow input (JSON)"
              placeholder='Optional, e.g. {"code":"A"}' value={input} disabled={busy}
              onChange={event => setInput(event.target.value)} />
          </label>
        )}

        {workflows.length === 0 ? (
          <div className="empty-state">
            No declarative workflows registered yet. Add YAML definitions under `.agents/workflows/`
            or register one above.
          </div>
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
                  <span className="pill">{wf.step_count} steps</span>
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
                    {runningWfId === wf.id ? 'Running...' : 'Run'}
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
                Last run: {lastRun.run_id} ({lastRun.workflow_id})
              </span>
              <span className={lastRun.status === 'completed' ? 'pill ok' : 'pill warn'}>
                {lastRun.status}
              </span>
            </div>
            {lastRun.status === 'resumable' && !bound && (
              <p role="status">{zh ? '旧步骤没有可核对的操作编号，请先检查原会话的执行结果。' :
                'This step has no verified operation ID. Check the original session before proceeding.'}</p>
            )}
            {bound && ['running','resumable'].includes(lastRun.status) && (
              <button type="button" className="btn sm" disabled={busy} onClick={() => void handleRunWorkflow(lastRun.workflow_id, {
                session_id: lastRun.session_id, resume_run_id: lastRun.run_id,
              })}>{retry ? (zh?'继续':'Resume') : (zh?'核对原步骤':'Check original step')}</button>
            )}
            {lastRun.status === 'interrupted' && (
              <p role="status">The run stopped before the last step was confirmed. Check its effects before starting another run.</p>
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
                  {steps[idx] && ['running','resumable'].includes(lastRun.status) ?
                    <AgentStep key={JSON.stringify([lastRun.run_id,steps[idx]])} data={steps[idx]} session={lastRun.session_id}
                      busy={busy} submit={intervention=>void handleRunWorkflow(lastRun.workflow_id,{
                        session_id:lastRun.session_id,resume_run_id:lastRun.run_id,intervention,
                      })}/> :
                  <GateOutput step={st} busy={busy}
                    decide={lastRun.status === 'awaiting_approval' ? (call, approve) => {
                      void handleRunWorkflow(lastRun.workflow_id, {
                        session_id: lastRun.session_id,
                        decision: { run_id: lastRun.run_id, approval_call_id: call, approve },
                      });
                    } : undefined}
                  />}
                </span>
              </div>
            ))}
          </div>
        )}

        {recentRuns.length > 0 && (
          <div style={{ display: 'flex', flexDirection: 'column', gap: 6 }}>
            <div className="form-label">Recent runs ({recentRuns.length})</div>
            {recentRuns.slice(0, 8).map((run) => (
              <div key={run.run_id} className="worktree-row">
                <span className="mono">
                  {run.workflow_id} · {run.run_id} · {run.session_id} · {run.steps.length} steps
                </span>
                {(run.status === 'awaiting_approval' || run.status === 'resumable' ||
                  (run.status === 'running' && run.steps.some(s=>s.kind==='agent_prompt' && s.status==='resumable' && boundStep(s.output)))) &&
                  run.run_id !== lastRun?.run_id && (
                  <button type="button" className="btn sm" disabled={busy} onClick={() => activeSessionId ? void restore(run.run_id) : showRun(run)}>Review</button>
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
